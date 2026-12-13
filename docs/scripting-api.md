# Spark engine API reference

This is the API Ember exposes to Spark scripts (`.spk`). The language itself
(syntax, types, builtins such as `math`, `vec3`, `quat`, arrays and strings)
is specified in [spark/spec.md](spark/spec.md).

All calls are statically type-checked at compile time. Runtime failures
(for example using a destroyed entity or an unknown key name) stop the
current hook with an error in the log that names the script, line and
column; the game keeps running.

Timed gameplay (a warning before an attack, a cooldown after it) is a
coroutine with `wait`: see [Coroutines: waiting](#coroutines-waiting) and
its [attack-and-cooldown example](#a-gameplay-example-attack-and-cooldown).
Finished behaviours to start from (player, enemies, pickups, a timed
attack, …) are listed under [Script templates](#script-templates).

## Lifecycle hooks

Define any of these functions in a script; the engine calls them for each
entity the script is attached to (in ascending entity-id order).

| Hook | When |
|------|------|
| `fn on_start()` | Once, before the entity's first update (also for entities spawned at runtime). |
| `fn on_update(dt: float)` | Every rendered frame. `dt` is the scaled frame time in seconds. |
| `fn on_fixed_update(dt: float)` | Before every fixed physics step (default 60 Hz). Forces, kinematic moves and `move_and_slide` here are simulated in that step, and the bodies are then drawn smoothly between steps. Collision hooks of the step follow it. |
| `fn on_collision(other: entity)` | A collider of this entity started touching `other` (also sensors). A character with a Character Controller (and what it touches) gets it for what it walks into, bumps or stands on, although the controller keeps a small gap; such a touch ends 0.1 s after the character was last seen touching. |
| `fn on_collision_end(other: entity)` | Contact with `other` ended. |
| `fn on_contact(other: entity, point: vec3, normal: vec3, impulse: float)` | An impact: the contact force between a collider of this entity and `other` rose above the pair's `contact_force_threshold` (default 0: every new impact). `point` is the world-space contact point, `normal` the unit contact normal pointing from `other` towards this entity (the direction this entity is pushed), `impulse` the total impulse of the contact during that step (N·s, ≥ 0) — use it to scale impact sounds or damage. A steady resting contact does not repeat it, but a contact whose force drops to zero and rises again (a jittering stack) reports again — raise the collider's `contact_force_threshold` (`set_contact_threshold`) to hear only real impacts. Sensors never produce it. |
| `fn on_joint_break(other: entity)` | This entity's joint exceeded its break force or torque and was removed (`other` is the body it was attached to, invalid for a world anchor). |
| `fn on_destroy()` | Before the entity is destroyed (or the script is removed), and once for every script that goes away when the scene changes (not for persistent entities). |
| `fn on_animation_event(name: str)` | Playback of this entity's animator crossed an event marker (see [Animation](#animation)). Runs after `on_update`, once per crossing. |
| `fn on_sequence_event(name: str)` | The sequence played by this entity's Sequence Player passed an event key named `name` (see [Sequences](#sequences)). Runs after `on_update`, before `on_late_update`. |
| `fn on_montage_ended(clip: str, slot: str, interrupted: bool)` | A montage of this entity's animator ended: blended out at its clip's end, or (`interrupted`) stopped with `stop_montage` or replaced by another montage on its slot (see [Montages](#montages)). Runs in the animation step, after the montage's last `on_animation_event`. |
| `fn on_sequence_finished(sequence: str)` | This entity's sequence reached its end (not when it loops or is stopped); `sequence` is its path. |
| `fn on_message(msg: T)` / `fn on_message(msg: T, from: entity)` | A message of type `T` arrived (see [Messages](#messages-between-entities)). |
| `fn on_late_update(dt: float)` | Every rendered frame after the animators posed their models (look-at, aiming, IK, reading this frame's bones, applying manual root motion). |
| `fn on_destination_reached()` | This entity's nav agent reached the end of its path (once per `set_destination`; see [Navigation](#navigation)). Runs in the fixed step, after `on_fixed_update`. |
| `fn on_path_end()` | This entity's path follower reached the end of a `Once` route (see [Splines and paths](#splines-and-paths)). Runs in the fixed step, after `on_fixed_update`. |
| `fn on_ui_click(e: entity)` | UI button or toggle `e` was clicked (or submitted with Enter/Space while focused). See [Retained UI](#retained-ui). |
| `fn on_ui_hover(e: entity, entered: bool)` | The pointer entered or left interactive UI element `e`. |
| `fn on_ui_value_changed(e: entity, value: float)` | The player moved slider `e` (its new value) or flipped toggle `e` (1 or 0). |
| `fn on_ui_text_changed(e: entity, text: str)` | The player edited text field `e`. |
| `fn on_ui_submit(e: entity, text: str)` | Enter was pressed in text field `e` (editing ends). |
| `fn on_ui_focus(e: entity, focused: bool)` | UI element `e` gained or lost keyboard focus. |
| `fn on_ui_cancel(e: entity)` | Escape was pressed while `e` had focus (a text field also stops editing). |
| `fn on_ui_selection_changed(e: entity, index: int, text: str)` | The player picked option `index` (its text `text`) in dropdown `e`. |
| `fn on_peer_joined(id: int)` | A player joined the online game (on the host and every client). See [`net`](#net-online-multiplayer). |
| `fn on_peer_left(id: int)` | A player left, timed out or was kicked. |
| `fn on_connected()` | This client joined the game (`net.id()` is its player id now). |
| `fn on_disconnected(reason: str)` | This client could not join, was kicked or timed out, or the host ended the game. |
| `fn on_net_message(from: int, msg: T)` | A network message of type `T` arrived from player `from` (`net.send`, `net.broadcast`). One handler per type; several kinds of message share an enum. |
| `fn on_data_changed(path: str)` | A data asset the game loaded changed on disk while it runs (edited in the inspector or another program; never in an exported game): load it again. See [Data assets](#data-assets). |

Network hooks run at the start of the frame too, after the UI hooks.

UI hooks run at the start of the frame, before `on_fixed_update` and
`on_update`, on the script of the element itself or, if it has none that
defines the hook, of its nearest ancestor that does — so one script on a
menu's canvas can handle every widget of the menu (compare `e` with the
widgets it found in `on_start`).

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

The inspector picks the right control from the type: a checkbox, number,
vector or entity picker, and three kinds that need a declaration:

* **Choices.** An enum whose variants carry no values is a dropdown of its
  variants. The scene stores the variant's name, so reordering or adding
  variants keeps every entity's choice; a variant renamed away is flagged
  under the field (the default runs until you pick another).
* **Asset references.** The asset types `prefab`, `scene`, `material`,
  `sound`, `texture`, `model` and `data` ([data assets](#data-assets)) are paths (`str`) in code, but an
  exported one is a file picker offering only that kind of file, with
  search, Enter to pick, drag and drop from **Assets**, and a warning when
  the file has been moved or deleted. A default of the wrong kind
  (`export var enemy: prefab = "art/grunt.png"`) is a compile warning.
* **Colours.** `color` is a `vec3` of red, green and blue (0 to 1) in code;
  an exported one is a colour swatch with a picker and a `#RRGGBB` field
  instead of three numbers.

```spark
enum Mode { Idle, Patrol, Chase }
export var mode = Mode.Patrol                         // dropdown
export var enemy: prefab = "prefabs/grunt.prefab.ron"  // prefab picker
export var alarm: sound                               // "" until chosen
export var glow: color = vec3(1.0, 0.6, 0.1)          // colour picker

fn on_start() {
    if mode == Mode.Chase and alarm != "" { audio.play(alarm) }
    world.instantiate(enemy, self.position)           // a prefab path is a str
}
```

| Asset type | Files offered |
|------------|---------------|
| `prefab` | `.prefab.ron` |
| `scene` | `.scene.ron` |
| `material` | `.material.ron` |
| `sound` | `.wav`, `.ogg`, `.mp3`, `.flac` |
| `texture` | `.png`, `.jpg`, `.jpeg` |
| `model` | `.glb`, `.gltf` |

`self` is the entity the script runs on.

Entities that are not active in the hierarchy (see `active` below) get no
hooks: their script is not instantiated and `on_start` does not run until
the entity is first active; a running script pauses (keeping its
variables) while the entity is inactive and resumes where it stopped.
`on_destroy` still runs when an inactive entity is destroyed. An entity
deactivated by another script's `on_start` in the same frame does not start
until it is active again. Inactive entities receive no messages either.

Module names (`input`, `time`, `save`, `display`, ...) cannot be used as
variable names.

## Function values and lambdas

Functions are values of a function type such as `fn(entity) -> bool`:
store them in variables and struct fields, pass them to functions, and
write anonymous ones as lambdas. A lambda copies the local variables it
uses when it is created; script variables it reads and writes directly.

```spark
struct Ability { name: str, cooldown: float, use: fn(entity) }

var abilities: [Ability] = []

fn on_start() {
    let force = 12.0
    abilities.push(Ability { name: "Push", cooldown: 1.0, use: fn(target) {
        target.apply_impulse(vec3(0, 0, -force))
    } })
    abilities.push(Ability { name: "Mark", cooldown: 5.0, use: mark })
}

fn mark(target: entity) { target.add_tag("marked") }

fn use_all(target: entity) {
    for a in abilities { a.use(target) }
}
```

Function values stay inside the script that made them (not in `export`
or `pub` variables, `pub fn` signatures, signals or messages), cannot be
compared or printed, and cannot wait — `start(fn() { ... })` runs a lambda
over several frames instead. See "Function values and lambdas" in
`docs/spark/spec.md`.

## Generic functions and structs

Type parameters in `<...>` make one function or struct work for many
types; the compiler makes a copy per type used, so generic code is as
fast as code written for one type.

```spark
struct Pool<T> {
    free: [T]
    mut fn take(fallback: T) -> T {
        if this.free.len() == 0 { return fallback }
        return this.free.pop()
    }
}

fn pick_best<T>(items: [T], score: fn(T) -> float) -> T {
    var best = items[0]
    for x in items { if score(x) > score(best) { best = x } }
    return best
}

var bullets = Pool<entity> { free: [] }

fn on_update(dt: float) {
    let enemies = world.find_all("enemy")
    if enemies.len() == 0 { return }
    let nearest = pick_best(enemies, fn(e) => -e.position.distance(self.position))
    let shot = bullets.take(world.spawn("Bullet"))
    shot.position = self.position
    shot.look_at(nearest.position)
}
```

Type arguments are inferred from the arguments (write them when nothing
says what they are: `pick_best<entity>(...)`, `Pool<entity> { ... }`). A
type that cannot do what the body does (`>` on a struct) is an error in
the generic's body naming the use. See "Generics" in
`docs/spark/spec.md`.

## Coroutines: waiting

A function that calls `wait` runs over several frames as a *coroutine*.
Start one with `start(f, args...)`; `on_start`, `on_message` and the event
hooks (collisions, contacts, joints, animation and sequence events,
navigation, UI) may wait themselves and then run as one. Scripts that
need a per-frame hook (`on_update`, `on_fixed_update`, `on_late_update`)
or `on_destroy` to wait get a compile error pointing at the wait: start a
coroutine there instead.

```spark
signal alarm(by: entity)
var patrol: coroutine

fn on_start() {
    patrol = start(walk_between, vec3(0, 0, 0), vec3(8, 0, 0))
    start(wait_for_alarm)
}

fn walk_between(a: vec3, b: vec3) {
    while true {
        self.position = a
        wait(2.0)                 // game seconds (paused by time.set_scale(0.0))
        self.position = b
        wait(2.0)
    }
}

fn wait_for_alarm() {
    wait_signal(alarm)            // or another script's: wait_signal(h.opened)
    patrol.stop()
    self.emissive = vec3(1, 0, 0)
}

fn on_collision(other: entity) {  // an event hook that waits
    if other.has_tag("player") {
        alarm.emit(other)
    }
    self.emissive = vec3(1, 0.2, 0.2)
    wait_frames(6)
    self.emissive = vec3(0, 0, 0)
}
```

| Builtin | What it does |
|---------|--------------|
| `wait(seconds: float)` | Suspends for game time (scaled by `time.set_scale`). |
| `wait_realtime(seconds: float)` | Suspends for real time (pause menus). |
| `wait_frames(n: int)` | Suspends for `n` frames (`1`: until the next frame). |
| `wait_until(cond: bool)` | Checks `cond` now, then once a frame, until it is true. |
| `wait_signal(sig)` | Until the signal (`opened`, or `h.opened` of a script handle) is emitted. |
| `start(f, args...) -> coroutine` | Starts function `f` of this file (or a function value) as a coroutine. |
| `start(fn() { ... }) -> coroutine` | Starts a lambda as a coroutine; it sees copies of the variables around it. |
| `h.running() -> bool` / `h.stop()` | Query or stop a coroutine this script started. |
| `time.after(seconds: float, f: fn()) -> coroutine` | Calls `f` once, `seconds` of game time from now (next frame for `0`). |
| `time.every(seconds: float, f: fn()) -> coroutine` | Calls `f` every `seconds` of game time until stopped (`h.stop()`). |
| `tween.run(seconds, curve: str, step: fn(float)) -> coroutine` | Calls `step` once a frame with the eased progress (`tween.ease(curve, t)`), the last time with the curve's end value. |
| `tween.run(seconds, curve, step, done: fn()) -> coroutine` | The same, then calls `done`. |
| `stop_coroutines()` | Stops every coroutine of this script. |

`time.after`, `time.every` and `tween.run` are coroutines too (written in Spark with
`start`): they keep this script's order and determinism, freeze while the
entity is inactive, pause with the time scale and end with the script.
The handle they return stops them early.

```spark
var blink: coroutine

fn on_start() {
    time.after(3.0, fn() { print("three seconds in") })
    blink = time.every(0.5, fn() { self.visible = not self.visible })
    let from = self.position
    tween.run(0.8, "back_out", fn(k) {
        self.position = from + vec3(0, 3, 0) * k
    }, fn() { blink.stop() })
}
```

### A gameplay example: attack and cooldown

Timed gameplay — a warning before an attack, a cooldown after it, a
combo — reads best as a coroutine: the steps come in the order they
happen, and each `wait` holds only that function while the game runs on.
Without coroutines the same attack needs a state variable and a timer
counted down in `on_update`. This is the heart of the **Timed attack**
script template (**New Script → Timed attack**):

```spark
export var reach: float = 2.5
export var wind_up: float = 0.6
export var cooldown: float = 1.5
var attacking = false
var target: entity

fn on_update(dt: float) {
    if attacking { return }
    if not target.valid() { target = world.find_tagged("player") }
    if target.valid() and target.world_position.distance(self.world_position) <= reach {
        attacking = true          // set here, so the next frame starts no second attack
        start(attack)
    }
}

fn attack() {
    self.emissive = vec3(3, 0.6, 0.1)   // 1. wind up: the warning
    wait(wind_up)
    self.emissive = vec3(0, 0, 0)       // 2. strike, if the player stayed close
    if target.valid() and target.world_position.distance(self.world_position) <= reach {
        target.send(1.0)                // damage, as the Hazard template sends it
    }
    wait(cooldown)                      // 3. rest
    attacking = false
}
```

A player-side version works the same way: start the attack coroutine
from `on_update` when the attack key is pressed and `attacking` is false,
`wait` through the swing, and the cooldown is the last `wait` before
`attacking = false`.

**When they run.** Every frame, right after all `on_update`s, the engine
resumes the coroutines that are due: entities in ascending id, then
scripts in list order, then coroutines in the order they were started, so
runs are deterministic. A coroutine started this frame runs in this
frame's pass; a hook that waits runs at once up to its first wait. Waits
count from the frame they begin in.

**Cancellation and activity.** Destroying the entity, removing the
script, changing scene or stopping play ends its coroutines; nothing else
needs cleaning up. An inactive entity's coroutines are frozen and resume
when it is active again. A runtime error ends only that coroutine.

**Hot reload** stops the coroutines of the reloaded script (the console
says how many); re-run what starts them. **Save games** never contain
coroutines: restart them after loading.

**Debugging.** Breakpoints and stepping work inside coroutines; the Debug
panel's Coroutines list (RPC `debug.coroutines`) shows each suspended
coroutine, what it waits for and the line it waits at (click to open it).
The profiler times each resumption as `<script>::coroutine`.

Coroutines cost nothing for scripts that do not use them. Functions that
wait run in the interpreter; whatever they call runs on the JIT as usual.
See [the language reference](spark/spec.md#81-coroutines) for the exact
rules.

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

### The Ember library: state machines and behaviour trees

Ember ships small Spark modules that any script imports by an `ember/`
path. They are ordinary modules (read them in
`crates/ember-runtime/src/library/`); a project file at the same path
replaces one, so a project can copy a module and change it.

**`ember/state_machine.spk`**: a code-first finite state machine over
any comparable state type, usually an enum of the script.

* `fsm.start(first) -> Machine<S>`: a machine in state `first`.
* `m.state` / `m.previous`: the current state and the one before the last
  change; `m.elapsed` / `m.frames` / `m.changes`: seconds and `update`
  calls in the current state, changes so far.
* `m.go(to) -> bool` changes state (`on_exit(old, new)`, the change,
  `on_enter(new, old)`); going to the current state does nothing. It
  returns whether the state changed. `m.restart()` leaves and re-enters
  the current state.
* `m.update(dt)` advances the state's clock; call it once a frame.
* `m.in_state(s)`, `m.after(seconds)`, `m.just_entered()` are queries;
  `m.on_enter` and `m.on_exit` are `fn(S, S)` callbacks (none by
  default).

While the game runs in the editor, every machine a script holds (in a
script variable) is shown live: the inspector's script card and the Debug
panel's **State Machines** list give its state, its time in that state
and its latest transitions, and `debug.state_machines` returns the same
over RPC.

```spark
import "ember/state_machine.spk" as fsm

enum Mode { Patrol, Chase, Stunned }
var brain = fsm.start(Mode.Patrol)

fn on_start() {
    brain.on_enter = fn(now, before) { print(f"{before} -> {now}") }
}

fn on_update(dt: float) {
    brain.update(dt)
    let player = world.find("Player")
    let near = self.position.distance(player.position) < 8.0
    match brain.state {
        Patrol => if near { brain.go(Mode.Chase) }
        Chase => if not near and brain.after(2.0) { brain.go(Mode.Patrol) }
        Stunned => if brain.after(1.5) { brain.go(brain.previous) }
    }
}

fn on_message(hit: int) { brain.go(Mode.Stunned) }
```

**`ember/behavior_tree.spk`**: a behaviour tree evaluated each frame. A
node is a function returning `bt.Status` (`Success`, `Failure`,
`Running`); `bt.sequence(nodes)` runs nodes until one does not succeed,
`bt.selector(nodes)` until one does not fail, `bt.parallel(needed,
nodes)` runs all of them, and `bt.check(cond)`, `bt.invert(s)` and
`bt.succeed(s)` are small leaves and decorators. Because the tree is
code evaluated every frame, a higher-priority branch interrupts a running
one; what an action needs across frames lives in script variables.

```spark
import "ember/behavior_tree.spk" as bt

var target: entity

fn sees_player() -> bool {
    target = world.find("Player")
    return self.position.distance(target.position) < 10.0
}
fn chase(dt: float) -> bt.Status {
    self.position += (target.position - self.position).normalized() * 4.0 * dt
    return bt.Status.Running
}
fn idle() -> bt.Status { return bt.Status.Success }

fn on_update(dt: float) {
    bt.selector([
        fn() => bt.sequence([fn() => bt.check(sees_player()), fn() => chase(dt)]),
        fn() => idle(),
    ])
}
```

## Strings, arrays and maps

The full list of builtin methods is in the
[language reference](spark/spec.md#94-methods). Text and collection helpers
that game code uses most:

| Call | Result |
|------|--------|
| `s.find(sub)` | Character index of the first `sub` in `s`, or `-1`. |
| `s.substring(start, end)` | Characters `start..end` (end excluded); error unless `0 <= start <= end <= s.len()`. |
| `s.replace(from, to)` | `s` with every `from` replaced by `to`. |
| `s.split(sep)` | `[str]` of the parts between the separators. |
| `parts.join(sep)` | The `[str]` elements joined with `sep`. |
| `a.sort()` | Sorts an `[int]`, `[float]` or `[str]` in place, ascending (strings by code point). Stable and deterministic; a `NaN` is an error. |
| `keys.sorted_indices()` | `[int]`: the indices of `keys` in sorted order, leaving `keys` as it is. Orders anything by a key: `for i in times.sorted_indices() { ranking.push(racers[i]) }`. |
| `a.reverse()` | Reverses any array in place (`a.sort()` then `a.reverse()` sorts descending). |
| `a.sort_by(less)` | Sorts any array in place with `less(x, y) -> bool` ("`x` goes before `y`"): `enemies.sort_by(fn(a, b) => a.hp < b.hp)`. Stable (equal elements keep their order) and deterministic; `less` is called about `n log n` times. |
| `a.map(f)` | A new array of `f(x)` for every element: `names = players.map(fn(p) => p.name)`. |
| `a.filter(keep)` | A new array of the elements for which `keep(x)` is true. |
| `a.find(pred)` | Index of the first element for which `pred(x)` is true, or `-1` (like `s.find`). |
| `a.any(pred)`, `a.all(pred)` | Whether some / every element passes (`all` is true for an empty array). |
| `a.count(pred)` | How many elements pass. |
| `a.reduce(init, f)` | Folds the elements: `total = scores.reduce(0, fn(sum, s) => sum + s)`. |
| `a.copy()`, `m.copy()` | A deep copy of an array or map: changing it never changes the original (assignment shares arrays and maps). |
| `a & b`, `a \| b`, `a ^ b`, `a << n`, `a >> n` | Bitwise operators on `int`s (layer masks, packed flags); `n` must be in `0..=63`. |

Arrays of `bool`, `int`, `float`, `vec2`, `vec3`, `quat` and `entity` store
their elements unboxed (1 to 16 bytes each instead of 24), so a large
`[bool]` or `[vec3]` grid is cheap in memory and fast to index; arrays of
other types hold 24-byte values. Scripts see no difference, and the memory
limit counts the real sizes.

```spark
let fields = "name=Ada;level=3".split(";")
var values: {str: str} = {}
for f in fields {
    let eq = f.find("=")
    values[f.substring(0, eq)] = f.substring(eq + 1, f.len())
}
var inventory = ["sword", "rope"]
let snapshot = inventory.copy()      // later pushes to `inventory` do not show up here
```

The methods taking a function (`sort_by`, `map`, `filter`, `find`, `any`,
`all`, `count`, `reduce`) take a lambda or a function name; a lambda's
parameter types come from the array, so they can be left out. They call it
in element order, from the same frame, so they are deterministic and work
the same in every execution tier; breakpoints and stepping go into the
lambda. The function must not change the array it is given.

```spark
struct Racer { name: str, time: float, finished: bool }
var racers: [Racer] = []

fn podium() -> [str] {
    let done = racers.filter(fn(r) => r.finished)
    done.sort_by(fn(a, b) => a.time < b.time)
    return done.map(fn(r) => r.name)
}

fn everyone_finished() -> bool { return racers.all(fn(r) => r.finished) }
```

## Messages between entities

Scripts talk to each other with typed messages instead of reading and
writing each other's fields:

| Call | Description |
|------|-------------|
| `target.send(value)` | Queue `value` for `target`'s `on_message`. Any value type except `unit`. A `target` that is not set (an `export var` with no entity assigned, a variable never assigned) reaches no one: the console warns once per call and sending entity. |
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

* A script declares the types it receives with its `on_message` handlers:
  one handler per type (`fn on_message(h: combat.Hit)` and
  `fn on_message(h: combat.Heal)` side by side), usually enums or structs
  shared through an imported module. A message is delivered only to the
  handler of exactly its type (an `int` reaches a `float` handler when there
  is no `int` one), in **every** script of the receiving entity that has
  one, in list order; unicast messages that no handler accepts are dropped
  with a warning in the log.
* **When:** messages are delivered once per frame, after every `on_update`
  and the end-of-frame lifecycle pass (entities spawned this frame have run
  `on_start`; entities destroyed this frame are gone), in the order they
  were sent. Broadcasts reach scripts in ascending entity order. Messages
  sent by `on_message` handlers are delivered in the same frame.
* Messages to destroyed entities and to entities that are not active in the
  hierarchy are dropped silently (broadcasts skip inactive entities); they
  are not kept for later, so reactivate a pooled entity before messaging
  it. The value is copied
  when it is sent, so later changes by the sender are not seen, and every
  receiver of a broadcast gets its own copy (one receiver changing an array
  in the message never affects another).
* **Budgets:** every `on_message` call has the normal per-hook instruction
  budget; a script can send at most 1024 messages per hook call, and a frame
  processes at most 4096 messages and 16384 deliveries (the rest are dropped
  with a warning, so message loops cannot hang the game); at most 65536
  messages wait for delivery at a time.

## Several scripts, handles and signals

An entity runs a **list of scripts** (Add Script in the inspector, or
`e.add_script(path)`), like a Unity GameObject's components or Godot's
child nodes: a `health` script, a `loot` script and a `patrol` script can
sit on the same enemy, each with its own exported fields. Every hook runs
on each script that defines it, in list order (entities in ascending id
order); messages reach every script with a handler for their type.

**Handles.** Importing a script that declares variables, signals or
`pub fn`s gives its name as a type; `e.script(name)` is a typed handle to
the entity's instance of it:

```text
import "scripts/health.spk"

fn on_collision(other: entity) {
    let h = other.script(health)
    if h.valid() and h.hp > 0.0 {
        h.damage(5.0, self)      // a `pub fn` of health.spk
    }
}
```

| On a handle `h` | |
|---|---|
| `h.valid()` | `true` while `h.entity` exists and runs the script. |
| `h.entity` | The entity. |
| Public variable: `h.x` / `h.x = v` | Read or assign a public variable (`export var`, `pub var`; `pub let` is read-only). |
| Public function: `h.f(args)` | Call a `pub fn`; it runs at once in that instance (its `self`) and returns its result. |
| Signal: `h.sig.connect(f)` / `h.sig.disconnect(f)` | Connect a function (yours, or `other_handle.g`) to a signal of that script. |

The compiler checks every use against the other script (unknown members,
wrong types, assigning a `pub let`, calling a function that is not `pub`
are errors naming the member). At run time, using a handle whose entity does
not run the script is an error naming the entity and the script (check
`valid()`); calls nest at most 32 deep, and a call that would re-enter an
instance that is running (a calls b which calls a) is an error: use a
signal or a message for the way back. The debugger goes into a function
called through a handle: its breakpoints stop the game, Step Into enters
it, the call stack shows it above its caller, and Step Out returns to the
calling line. A handle can be an `export var`: the
inspector shows an entity picker and warns when the picked entity does not
run the script.

**Interfaces.** When several scripts share a role (barrels, crates and
enemies can all be hurt), declare an `interface` and let each script
promise it with `implements`; callers then take a handle to whichever
script an entity runs:

```text
// shared.spk
interface Damageable { fn hurt(amount: float) }

// barrel.spk (crate.spk alike)
import "scripts/shared.spk"
implements shared.Damageable
pub fn hurt(amount: float) { hp -= amount }

// sword.spk
import "scripts/shared.spk"
fn on_collision(other: entity) {
    let d = other.script(shared.Damageable)   // first script implementing it
    if d.valid() { d.hurt(5.0) }
}
```

A script missing one of the interface's functions, or with a different
signature, does not compile. Interfaces list `pub fn`s only; see §5.11 of
the [language reference](spark/spec.md).

**Signals.** A script declares the events it announces and emits them;
others listen without the emitter knowing them:

```text
// door.spk
signal opened(by: entity)
fn on_collision(other: entity) { opened.emit(other) }

// alarm.spk: connected in code
import "scripts/door.spk"
export var door: entity
fn on_start() { door.script(door).opened.connect(on_open) }
fn on_open(by: entity) { print(by.name + " opened the door") }
```

Most connections are made **in the inspector** instead: the Events section
of a script lists its signals; each connection picks a target entity and
one of the `pub fn`s of its scripts that fits the signal, plus optional
constant arguments (a function may take the signal's values followed by the
constants, or only the constants). They are saved in the scene, follow the
entities into prefab instances and duplicates, and a connection that cannot
work (unknown signal or function, wrong parameters, missing target) is a
warning in the inspector and once in the console when the game starts.

Connected functions run **right after the call that emitted** returns, in
connection order (inspector connections first, then code connections in
the order they were made), each as an ordinary call of its instance (the
debugger stops in them; the debugger panel lists the recent signal calls).
A frame makes at most 16384 signal calls (the rest are dropped with a
warning, so a signal loop cannot hang the game); at most 4096 signals wait
for delivery. Connections made in code end when either entity is destroyed.

A script that emits and then destroys its entity (`died.emit()` followed
by `world.destroy(self)`, as the Health template does) still reaches every
connected function: `world.destroy` only schedules the destruction for the
end of the frame, so handlers on other entities **and on the dying entity
itself** (a sibling script that connected `self.script(health).died`) run
first, in the same frame. Their handles to the dying entity already report
`valid() == false`.

## Entities

`entity` values are handles. `world.find` returns an invalid entity when
nothing matches; check with `e.valid()`.

### Properties (read/write unless noted)

**Objects built of parts.** A blockout platform draws and collides through
its generated "Deck" child, a coin through its "Disc", a checkpoint through
its pad, pole and flag. On such an object the look properties (`color`,
`alpha`, `transparent`, `alpha_mode`, `metallic`, `roughness`, `emissive`,
`visible`, `cast_shadows`, ...) and the collision ones (`solid`,
`collision_layers`, `collision_mask`, `set_sensor`, ...) act on its parts:
reading gives the first part's value, setting changes every part. For a
blockout piece the parts are its generated children; for other objects,
the children (and theirs) down to the next object with its own rigid body
or script. An object with neither the component nor such parts is an error
that names it.

```spark
// On a blockout platform: walk-through and see-through for two seconds.
fn on_collision(other: entity) {
    start(vanish)
}

fn vanish() {
    self.solid = false
    self.alpha = 0.3
    self.transparent = true
    wait(2.0)
    self.solid = true
    self.transparent = false
}
```

| Property | Type | Notes |
|----------|------|-------|
| `name` | `str` | |
| `position` | `vec3` | Local position (world position for root entities). `self.position.y += 1.0` works. |
| `rotation` | `quat` | Local rotation. |
| `scale` | `vec3` | Local scale. |
| `world_position` | `vec3` | Read-only. Computed from the current hierarchy (cheap: O(depth)). |
| `forward`, `right`, `up` | `vec3` | Read-only world-space axes (-Z, +X, +Y). |
| `parent` | `entity` | Assigning keeps the world transform; assign an invalid entity to unparent. |
| `velocity` | `vec3` | Linear velocity of the rigid body (m/s). On an entity with a **Character Controller** it is the character's velocity (`character_velocity`): `other.velocity = vec3(0, 14, 0)` launches a walking player like a jump pad. |
| `angular_velocity` | `vec3` | Angular velocity (rad/s). |
| `mass` | `float` | Read-only body mass (0 without a body). |
| `color` | `vec3` | Base color of the mesh material (linear RGB). |
| `alpha` | `float` | Base color alpha. Only has an effect when the material is transparent (`blend`) or alpha-tested (`mask`); setting it never changes the mode. |
| `transparent` | `bool` | Alpha blending on/off (`alpha_mode` `"blend"` / `"opaque"`). Transparent surfaces are sorted back to front, lit normally, cast no shadow and still bloom when emissive — use it for smoke, ghosts, glass and fading particles. |
| `alpha_mode` | `str` | `"opaque"`, `"mask"` (alpha test with cutoff 0.5, casts cut-out shadows) or `"blend"`. Unknown names are an error. |
| `metallic`, `roughness` | `float` | PBR parameters in [0, 1]. |
| `emissive` | `vec3` | Emissive color (HDR, values > 1 bloom). |
| `visible` | `bool` | Mesh visibility. |
| `fade` | `float` | Dithered cross-fade (run time only, not saved): `0` draws the whole mesh; `t` in (0, 1) draws only the pixels whose screen-space dither value is below `t`, and `-t` the other pixels, so a mesh fading in at `t` and one fading out at `-t` cover every pixel exactly once. Swaps script-built levels of detail without a pop: step `t` from 0 to 1 over a few tenths of a second, setting the new mesh to `t` and the old one to `-t`, then hide the old one and set the new one back to 0. Clamped to [-1, 1]; ignored on entities with a level-of-detail component. |
| `light_color` | `vec3` | Point, spot, directional or area light color. |
| `light_intensity` | `float` | Point, spot, directional or area light intensity in Ember units (point/spot: luminous intensity, illuminance `I / d²`; directional: illuminance; area: luminous intensity straight in front of the panel, spread over its surface). 1 unit = 39,321.6 cd or lux (`docs/renderer.md`, light units). |
| `light_temperature` | `float` | Black-body color temperature in Kelvin multiplied into the light color (clamped to 1000–40000); `0` turns it off (reads `0` when off). Any light type, area lights included. |
| `light_shadows` | `bool` | Whether the light casts shadows. Point, spot and area light shadows are budgeted per frame (`shadows.max_local_shadows`, the most important lights win); only the first shadow-casting directional light casts shadows. |
| `spot_inner_angle` / `spot_outer_angle` | `float` | Spot cone angles in degrees from the axis (outer clamped to 0.1–89). Widening the inner angle past the outer widens the cone; narrowing the outer below the inner narrows the core. Errors without a `spot_light`. |
| `material_asset` | `str` | `.material.ron` asset the mesh renders with (`""` = none, use the inline material). Must be an existing material asset path. The inline material's color tints it and its emissive adds. |
| `camera_orthographic` | `bool` | Orthographic projection of the entity's camera. |
| `camera_ortho_size` | `float` | Half of the visible height in world units for orthographic cameras (clamped to 0.001–100000). |
| `camera_exposure` | `float` | Per-camera exposure offset in stops (−16..16). |
| `camera_dof` | `bool` | Depth of field of the entity's camera (blur outside the focus distance). |
| `camera_focus_distance` | `float` | Depth-of-field focus distance in world units, taken as metres by the thin-lens model (clamped to 0.01–1000000); animate it for focus pulls. |
| `camera_f_stop` | `float` | Depth-of-field aperture as an f-number (clamped to 0.7–64; smaller blurs more). |
| `fov` | `float` | Vertical field of view of the entity's camera in degrees, clamped to 1..170 (e.g. widen it with speed). Errors if the entity has no camera. |
| `cast_shadows` | `bool` | Whether the mesh casts shadows (turn it off for flat ground pieces built at run time). |
| `double_sided_shadows` | `bool` | Whether both faces of the mesh cast shadows (default). Off: faces turned away from the light let it through, as Godot's default shadow mode does (an open roof tile lit from above). Ignored for double-sided and blended materials. |
| `decal_layers` | `int` | Decal layers the mesh receives (bit `i` = layer `i + 1`, 0–255, default 1): a decal only paints meshes sharing a layer with its cull mask. |
| `light_range` | `float` | Point, spot or area light range (distance at which it fades to zero). |
| `area_light_size` | `vec2` | Width and height of an area light's surface in world units (a disc uses them as its two diameters); negative values are made positive, clamped to 0.001–100000. The entity's scale multiplies them. Errors without an `area_light`. |
| `area_light_shape` | `str` | `"rectangle"` or `"disc"`. Unknown names are an error. |
| `area_light_two_sided` | `bool` | Whether the area light also emits from its back (it faces the entity's −Z axis). |
| `irradiance_intensity` | `float` | Brightness of an irradiance volume's baked bounce light (clamped to 0–64; 0 turns it off without rebaking, e.g. when the room's lights go out). Errors without an `irradiance_volume`. |
| `irradiance_update` | `str` | When an irradiance volume is lit again at run time: `"static"` (the bake only, default), `"on_light_change"` (baked again over frames after a light reaching its box or the sky changes) or `"realtime"` (all the time). Unknown names are an error. Errors without an `irradiance_volume`. |
| `active` | `bool` | The entity's own activation flag (the `inactive` component). `false` switches the entity *and its whole subtree* off: not drawn, no physics body or collider (no contacts, no ray hits), no script hooks. Setting it back to `true` resumes everything: bodies are rebuilt at the current transform with the stored `velocity`, scripts continue without a second `on_start`; animators pause. Sounds already playing are not stopped. Inactive entities can still be found with `world.find`. |
| `active_in_hierarchy` | `bool` | Read-only: the entity and all its ancestors are active. |
| `collision_layers` | `int` | Layer bits of the entity's collider (bit `i` is the project's layer `i`, see `physics.layer`). Errors without a collider; must fit 32 bits. |
| `collision_mask` | `int` | Layers the collider interacts with. Two colliders touch (and a sensor reports an overlap) only if each one's layers intersect the other's mask. |
| `solid` | `bool` | Whether the collider blocks (Roblox's CanCollide). `false` makes it a trigger: things pass through it and it still reports touches (`on_trigger_enter`). The opposite of `set_sensor`. |
| `center_of_mass` | `vec3` | Read-only world-space centre of mass of the body (the world position without one). |
| `is_grounded` | `bool` | Read-only: the character stood on walkable ground after its last `walk` / `move_and_slide`. |
| `just_landed` / `just_jumped` | `bool` | Read-only: the character's last move landed it (airborne before, grounded after) / its last `walk` started a jump. Use them for landing dust and jump sounds. |
| `character_velocity` | `vec3` | The walking character's velocity after its last `walk` (its own horizontal speed, momentum kept from a platform it jumped off, and its vertical speed). Setting it replaces that velocity: `vec3(0, 0, 0)` stops it dead (after a respawn), an upward value launches it like a jump pad. At most 10000 m/s. Errors without a character controller. |
| `touching_wall` / `touching_ceiling` | `bool` | Read-only: the last `move_and_slide` touched a wall (steeper than the climbable slope) / a ceiling. |
| `persistent` | `bool` | The entity (with its children) survives scene changes: it keeps its id, components, script state and playing sounds, and neither `on_destroy` nor `on_start` runs for it. Stored as the `persistent` component, so it can also be set in the scene file. |
| `render_position` / `render_rotation` | `vec3` / `quat` | Read-only pose the entity is *drawn* at this frame: physics bodies (and their children) are drawn interpolated between the last two physics steps. Follow cameras that track a body should aim at `render_position` to stay perfectly smooth. Equals the world transform for everything else. |
| `network_owner` | `int` | The player that owns this networked entity (1 the host, 2 and up clients; 0 offline or not networked). Only the host sets it, handing the entity to a player (whose game then sends its state). See [`net`](#net-online-multiplayer). |
| `is_network_owner` | `bool` | Read-only: this game is the entity's authority: it owns the networked entity (scene entities belong to the host unless given away). True offline and for entities without Network Sync (each game has its own). Ask it before moving an entity or reading input for it. |
| `network_id` | `int` | Read-only: the id that names this entity on every peer (0 when not networked); `net.entity(id)` finds it. |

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
| `apply_force(f: vec3)` | | Continuous force for the next physics step. Forces, torques and impulses all act at the next step (reading `velocity` right after an impulse still shows the old value). |
| `apply_impulse(i: vec3)` | | Instant velocity change × mass. |
| `apply_torque(t: vec3)` / `apply_torque_impulse(t: vec3)` | | Rotational equivalents. |
| `set_mesh(shape: str)` | | Primitive mesh: `cube`, `sphere`, `plane`, `cylinder`, `capsule`, `cone`, `wedge` (a solid ramp rising along +Z; `ramp` works too). |
| `set_mesh_data(positions: [vec3], normals: [vec3], uvs: [vec2], colors: [vec3], indices: [int])` | | Mesh built by the script (see [Generated meshes](#generated-meshes)): vertex positions in the entity's space, three `indices` per triangle (counter-clockwise from the front). `normals`, `uvs` and `colors` (linear RGB, multiplied with the material colour) are each empty or one per vertex; empty normals are computed from the triangles. Adds a mesh renderer when the entity has none. At most 1,048,576 vertices and triangles; bad data (NaN, an index out of range, an attribute of the wrong length) is an error. |
| `add_rigid_body(kind: str)` | | `dynamic`, `fixed`, `kinematic`, `kinematic_velocity`. |
| `add_box_collider(half_extents: vec3)` | | |
| `add_sphere_collider(radius: float)` | | |
| `add_capsule_collider(half_height: float, radius: float)` | | |
| `set_sensor(sensor: bool)` | | Sensors report collisions without blocking. |
| `add_script(path: str)` | | Add a script to the end of the entity's script list (it starts at the end of the frame). |
| `has_component(name: str)` | `bool` | Component names as in scene files (`rigid_body`, `mesh_renderer`, ...). |
| `remove_component(name: str)` | | |
| `get_float(field)` / `set_float(field, v)` | | Read/write another entity's script `export` field (the first of its scripts that has it). Also `get_int`, `get_bool`, `get_str`, `get_vec2`, `get_vec3`, `get_quat`, `get_entity` and matching setters. Reading a field the entity does not have is an error: check with `has_field` first, or use a [script handle](#several-scripts-handles-and-signals). The script checker warns when a literal field name is exported by no script of the project (with the closest exported name as a fix) or is declared with a type the accessor cannot read. |
| `has_field(field: str)` | `bool` | Does one of the entity's scripts export `field`? `false` for entities without scripts, destroyed or unset entities. |
| `script(name)` | script handle | The entity's instance of the imported script `name` (see [Several scripts, handles and signals](#several-scripts-handles-and-signals)). |
| `play_sound()` | `int` | Play the entity's `audio_source` and return its voice. Restarts the source's clip if the entity is already playing it (calling it every frame never stacks voices). |
| `stop_sound()` / `is_playing_sound()` | / `bool` | Stop every sound the entity started, or check whether any still plays. |
| `play_clip(path: str)` | `int` | Play another clip from the entity as a one-shot with its `audio_source` settings (bus, attenuation, priority; defaults without one); overlaps freely, follows the entity. |
| `play_clip_looped(path: str, volume: float)` | `int` | Same, looping (an entity's own engine or hum, controllable through the returned voice). |
| `stop_sound_fade(seconds: float)` | | Fade out every sound the entity started. |
| `sound_count()` | `int` | Sounds the entity started that are still playing. When an entity is destroyed its loops fade out and its one-shots finish where they are. |
| `apply_force_at_point(force: vec3, point: vec3)` | | Force at a world point (adds torque), e.g. wheel suspension. |
| `apply_impulse_at_point(impulse: vec3, point: vec3)` | | Instant version. |
| `velocity_at_point(point: vec3)` | `vec3` | Velocity of the body at a world point. |
| `lock_translation(x: bool, y: bool, z: bool)` | | Prevent the body from moving along world axes (e.g. a 2.5D game locks Z). |
| `lock_rotation(x: bool, y: bool, z: bool)` | | Prevent rotation about individual axes (replaces `lock_rotations`). |
| `set_mass(kg: float)` | | Explicit total mass (0 = from collider densities); the inertia keeps the colliders' shape. |
| `set_center_of_mass(local: vec3)` / `reset_center_of_mass()` | | Override the centre of mass (body-local), e.g. low for a stable car. |
| `set_collider_rotation(q: quat)` | | Rotate the collider shape relative to the entity (a capsule lying on its side). |
| `set_contact_threshold(force: float)` | | Minimum contact force (N) for `on_contact` (0 = every impact). |
| `add_mesh_collider(kind: str)` | | Collider from the entity's own mesh: `"convex"` (convex hull, any body) or `"trimesh"` (exact triangles; fixed, kinematic or static only). Problems with the mesh are logged and leave the entity without a collider. Mesh shapes follow the entity's scale in 1% steps (a negative scale does not mirror them). |
| `add_convex_collider(points: [vec3])` | | Collider from the convex hull of entity-local `points` (at least four, not all on one plane; at most 65536), stored with the entity (no mesh asset). Works on any body. Bad points are an error. |
| `add_trimesh_collider(vertices: [vec3], indices: [int])` | | Triangle-mesh collider from entity-local `vertices` and `indices` (three per triangle, counter-clockwise), stored with the entity. Fixed, kinematic or static only. Out-of-range indices, NaN vertices or only zero-area triangles are an error. |
| `add_heightfield_collider(rows: int, cols: int, heights: [float], size: vec3)` | | Terrain: `rows` × `cols` heights (row-major, rows along Z), `size` = (X extent, height scale, Z extent), centred on the entity. Fixed, kinematic or static (no body) only. 2..4096 samples per side. |
| `add_fixed_joint(target: entity, anchor: vec3)` | | Weld this entity's body to `target`'s at the world point `anchor` (pass `physics.world_anchor()` to pin it to the world). |
| `add_hinge_joint(target: entity, anchor: vec3, axis: vec3)` | | Hinge about a world-space `axis` through `anchor` (doors, wheels, pendulums). |
| `add_slider_joint(target: entity, anchor: vec3, axis: vec3)` | | Slide along a world-space `axis` only (pistons, elevators). |
| `add_ball_joint(target: entity, anchor: vec3)` | | Ball-and-socket at `anchor` (ragdoll shoulders, chains). |
| `add_limited_ball_joint(target: entity, anchor: vec3, min: vec3, max: vec3)` | | Ball-and-socket whose rotation about each of this entity's local axes stays within `[min, max]` radians (x = pitch, y = yaw, z = roll; within ±π; a zero range locks the axis), measured from the pose at creation: trailer hitches, ragdoll joints. Godot's `Generic6DOFJoint3D` with locked linear axes. |
| `add_distance_joint(target: entity, anchor: vec3, target_anchor: vec3, max: float)` | | A rope: keep the two world anchor points at most `max` apart. (There is no minimum distance — use a spring or a limited slider to keep bodies apart.) |
| `add_spring_joint(target: entity, anchor: vec3, target_anchor: vec3, rest_length: float, stiffness: float, damping: float)` | | Damped spring between two world anchor points. |
| `set_joint_limits(min: float, max: float)` / `clear_joint_limits()` | | Hinge angle (radians) or slider travel (m) limits relative to the pose at creation; distance joints take `(0, max)`. |
| `set_joint_motor(target_velocity: float, damping: float, max_force: float)` | | Velocity motor on a hinge or slider (`max_force` 0 = unlimited). |
| `set_joint_motor_position(target: float, stiffness: float, damping: float, max_force: float)` | | Spring motor towards a hinge angle or slider position (servo). |
| `disable_joint_motor()` | | |
| `set_joint_break_force(force: float, torque: float)` | | Break the joint above this force (N) or torque (N·m); 0 = unbreakable. |
| `joint_position()` | `float` | Hinge angle (rad), slider offset (m) or anchor distance; errors until the joint is active (the next physics step). |
| `has_joint()` | `bool` | The joint is active in the simulation (both bodies exist, not broken). |
| `joint_force()` | `float` | Force (N) the joint transmitted during the last step — use it to choose a break force. |
| `add_character_controller()` | | Make the entity a kinematic character: adds a character controller, and a `KinematicPosition` body if it has none (a `Dynamic` body becomes `KinematicPosition`: a character is moved by its script, not by forces). Give it a collider (a capsule works best). |
| `walk(velocity: vec3, dt: float)` | `vec3` | The character motor, for players and NPCs: call it every `on_fixed_update` with the horizontal velocity you want (the up component is ignored). It accelerates towards it (`acceleration` on the ground, `air_acceleration` in the air), applies gravity (`gravity_scale` × the scene gravity, capped at `max_fall_speed`), starts jumps requested with `jump()`, climbs steps (`step_height`, default 0.3 m) and slopes (`max_slope_degrees`, default 45°), snaps to the ground going down stairs and ramps, rides moving platforms and keeps their momentum when jumping off. Returns the motion made. Tune it in the inspector's **Character Controller**. Same errors as `move_and_slide`. |
| `jump()` | | Ask a walking character to jump `jump_height` metres (default 1.2) at its next `walk`. It jumps if it is grounded or ran off a ledge less than `coyote_time` ago (0.12 s); pressed in the air, the request waits `jump_buffer` seconds (0.12 s) for the landing. No double jumps. |
| `set_jump_height(h: float)` / `set_gravity_scale(s: float)` | | Motor tuning from scripts (power-ups, low gravity zones): 0..1000 m, -100..100. |
| `move_and_slide(velocity: vec3, dt: float)` | `vec3` | Move the character by `velocity * dt`, sliding along walls, climbing steps and slopes, snapping to the ground and riding the platform it stands on (moving and turning platforms carry its position; its facing is left to the script), and pressing dynamic bodies it stands on with its weight. Returns the motion actually made; the transform is updated immediately. Add gravity to `velocity` yourself. NaN, a `dt` outside (0, 1], more than 1000 m in one call or a zero scale is an error. |
| `set_step_height(h: float)` / `set_max_slope(degrees: float)` / `set_snap_to_ground(distance: float)` | | Character tuning (defaults 0.3 m, 45°, 0.2 m). |

### Generated meshes

`set_mesh_data` gives an entity a mesh the script built: a block world
meshes each chunk from its voxels, a terrain brush rebuilds the tiles it
touched, a rope rebuilds its strip. The arrays are copied once per call,
so call it when the geometry changes, not every frame for a mesh that
stays the same. Each call makes a new mesh version: the old version's GPU
mesh is freed at the next frame, and a mesh collider built from the
entity's previous generated mesh (`add_mesh_collider("trimesh")` or
`"convex"`) is rebuilt from the new one. A mesh with no triangles draws
nothing (remove its collider: a triangle mesh collider needs triangles).

```spark
// One upward-facing quad with a texture-atlas tile and baked shading.
let p = [vec3(0, 1, 0), vec3(0, 1, 1), vec3(1, 1, 1), vec3(1, 1, 0)]
let uv = [vec2(0, 0), vec2(0, 0.25), vec2(0.25, 0.25), vec2(0.25, 0)]
let shade = [vec3(1, 1, 1), vec3(0.6, 0.6, 0.6), vec3(1, 1, 1), vec3(1, 1, 1)]
let no_normals: [vec3] = []
self.set_mesh_data(p, no_normals, uv, shade, [0, 1, 2, 0, 2, 3])
self.add_mesh_collider("trimesh")
```

Vertices are not shared between faces unless the script shares them, so
flat-shaded geometry (blocks) lists each face's corners separately and
smooth geometry (terrain) shares them.

Many meshes, rebuilt often (a streamed world): `[vec3]`, `[vec2]` and
`[int]` arrays cross into the engine as whole blocks, so a chunk of a few
thousand vertices costs tens of microseconds to hand over; the time goes
into the script that fills the arrays. Keep that script compiled by the
JIT ([spark/jit.md](spark/jit.md)): in its loops, read arrays through
local variables or parameters rather than globals (`let pos = m_pos`, then
`pos.push(...)`), since a global read in a loop keeps the function in the
interpreter. Pushing is the slow way to grow an array in compiled code:
a mesher that runs often can keep its arrays between meshes, write in
place (`pos[n] = p`) while `n < pos.len()`, push only past the end and
`pop()` the surplus. Give colliders only to the meshes something can touch, and
reuse entities instead of spawning new ones. `projects/voxel` streams an
endless block world this way, with far-land tiles out to 2048 blocks that
replace each other with cross-fades (`fade`) instead of popping. The mesh draws with the entity's
material (`material_asset`, `color`, ...); a pixel-art texture atlas
wants a material asset with `filter: Nearest` for crisp texels. A material with an `atlas`
(`atlas: (columns: 4, rows: 4, inset: 0.25)`) lets one quad repeat an atlas cell across it,
so a greedy mesher can merge a 5 x 3 patch of equal block faces into one quad that still
shows fifteen block textures: give the corners `vec2(column * 1024 + x, row * 1024 + y)`
with `x` and `y` running over the quad in blocks (0 to 1023; `inset` is the padding around
each cell's texture, as a fraction of the cell; `projects/voxel` meshes its chunks and
far land this way, see its README for the T-junction overlap that goes with merged
quads). The scene keeps the mesh if it
is saved while one exists (Godot's `ArrayMesh`, Unity's `Mesh.SetVertices`).

## `world`

| Function | Returns | Description |
|----------|---------|-------------|
| `world.spawn(name: str)` | `entity` | Empty entity with a transform. |
| `world.spawn_primitive(shape: str, position: vec3)` | `entity` | Entity with a primitive mesh. |
| `world.instantiate(prefab: str, position: vec3)` | `entity` | Instantiate a prefab asset (e.g. `"prefabs/crate.prefab.ron"`) with prefabs nested in it expanded, its root at `position` (the prefab's rotation and scale are kept). Runtime copies are plain entities, not linked to the prefab. References from the prefab to entities outside it are invalid. Prefabs a script names in a string literal (`"prefabs/crate.prefab.ron"`, also inside an array) or an entity's script field holds are loaded when the scene starts, and loaded again as soon as their file changes, so spawning one costs only the copy (a Truck Town vehicle 0.1 ms instead of 0.5–0.6 ms); a path built at run time is loaded by its first spawn. |
| `world.spawn_model(path: str, position: vec3)` | `entity` | Spawn a glTF/GLB model as an entity hierarchy (one entity per node). Skinned meshes get a `skin`; an animated model's root gets an `animator` (see [Animation](#animation)). Collision exported in the file (`OMI_physics_body` / `OMI_physics_shape`, e.g. from Godot) becomes rigid bodies, colliders and triggers on the matching entities. |
| `world.destroy(e: entity)` | | Destroy at the end of the frame (`on_destroy` runs; children too). `e.valid()` is false immediately, and its physics bodies and colliders leave the simulation at the next physics step (no more contacts in the frame's remaining fixed steps). |
| `world.find(name: str)` | `entity` | First entity with that name (invalid if none). The editor's script checker warns when the name is a literal that no entity has: not in the open scene, the project's scenes and prefabs, nor given by a script (`world.spawn("…")`, `.name = "…"`, `world.spawn_primitive`, the nodes of a model spawned with `world.spawn_model("literal path", …)`). |
| `world.find_tagged(tag: str)` | `entity` | First entity (lowest id) with a tag, invalid if none. Prefer it to `find` for "the player": tags keep working when the entity is renamed. The script checker warns when a literal tag here, in `find_all`, `has_tag` or an `export var target_tag: str` default is carried by no entity of the open scene, the project's scenes and prefabs, nor added by a script's `add_tag("…")`. |
| `world.find_all(tag: str)` | `[entity]` | All entities with a tag, in id order. |
| `world.count()` | `int` | Number of live entities. |

## `input`

Key names: `A`–`Z`, `0`–`9`, `F1`–`F12`, `Space`, `Enter`, `Escape`, `Tab`,
`Backspace`, `Delete`, `Insert`, `Home`, `End`, `PageUp`, `PageDown`, `Up`,
`Down`, `Left`, `Right`, `Shift`, `Control`, `Alt`, `Super`, `Minus`,
`Equals`, `Comma`, `Period`, `Slash`, `Backslash`, `Semicolon`, `Quote`,
`LeftBracket`, `RightBracket`, `Grave` (case-insensitive).

**Escape in exported games.** The player opens a small built-in pause menu
(Resume / Quit; the game is paused while it shows) when Escape is pressed,
unless the game uses Escape itself: a script passes the key's name to an
`input.*` function (`input.key_pressed("escape")`), uses a binding string
with Escape (`"key:Escape"`, e.g. for `input.add_binding`) or defines
`on_ui_cancel`, or an action in `input.ron` is bound to Escape. Then Escape
reaches the game as usual. Only literal strings count: a key name kept in a
variable or built at run time is not seen. The export report names the
script line that decided it. Choose explicitly in **File → Project
Settings** (the **Escape opens the pause menu** checkboxes), which writes
`player: (escape_menu: Off)` (never the built-in menu) or `Always` (always
the built-in menu; scripts see Escape only while a UI text field is being
edited, where it cancels the edit). `ember-player --project` re-checks
after hot reload changes a script or `input.ron`. Editor play mode is
unaffected.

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
| `input.edit_text(current: str, max_chars: int)` | `str` — `current` with this frame's typing applied (Backspace deletes a whole character: an emoji sequence, a flag or a letter with its accents), at most `max_chars` characters (0-4096). One line makes a name-entry field: `name = input.edit_text(name, 16)`. |
| `input.begin_text_input(x: float, y: float, w: float, h: float)` | Start typing into a field drawn by the script at this rectangle (logical pixels): turns on the platform input method (IME) for Chinese, Japanese and Korean and places its candidate window next to the field. Retained-UI text fields do this by themselves. Text input ends with `input.end_text_input()`, when the calling script's entity is destroyed or deactivated, and on a scene change. |
| `input.end_text_input()` | Stop typing (the input method goes off, so letter keys reach gameplay unfiltered again). |
| `input.text_input_active()` | `bool` — an input method is enabled (a script asked for it or a UI text field is edited). |
| `input.composition()` | `str` — the text the input method is composing (shown underlined at the caret, not yet committed; `""` when none). Committed text arrives through `input.text()`. |

**Edges in fixed steps.** `*_pressed` and `*_released` (keys, mouse
buttons, gamepad buttons, actions) are tracked separately for rendered
frames and for fixed steps: in `on_update` they report what happened since
the previous frame, in `on_fixed_update` (and collision hooks) what happened
since the previous fixed step. Every press is therefore seen by exactly one
`on_update` *and* exactly one `on_fixed_update`, even when a frame runs no
fixed step (fast displays) or several (slow ones), and even for a tap shorter
than one step. While gameplay time is stopped (`time.set_scale(0.0)`), edges
are only delivered to `on_update`: presses made in a pause menu do not reach
gameplay when it resumes, and neither does a key pressed during the pause
and still held when time resumes (the key that closes the pause menu does
not also jump). A frame that merely took no time keeps its edges for the
next fixed step. `mouse_delta`, `scroll` and `text` are per frame:
`input.text()`, `input.edit_text` and `input.composition()` see no typing in
`on_fixed_update`, which would otherwise receive the same text once per
step.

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
the game from starting with the file, line and column of the problem. In
the editor, **File > Input Actions…** lists and edits them (bindings typed
in their text form or recorded from a key press, kind, context,
interaction, threshold and the contexts themselves). Every
binding of an action is live at once, so keyboard, mouse and every connected
gamepad all work without a settings menu.

An action name that the project does not define is an error only when the
call runs, so the script checker looks for them first: in the editor, the
language server and `ember-editor check`, `input.action_pressed("quiksave")`
is underlined with "no input action is named \"quiksave\"" and the closest
action as a quick fix. The same check covers every other name the engine
looks up at run time: input contexts, audio buses (`audio.set_bus_volume`,
`audio.play_on`), animation graph parameters and states
(`set_anim_float`, `play_anim_state`), collision layers (`physics.layer`)
and the paths of scenes (`scene.load`), prefabs (`world.instantiate`),
sounds (`audio.play`, `play_clip`), models, textures and sequences (a file
that does not exist, or one of the wrong kind).

```ron
(
    version: 1,
    contexts: {
        "menu": (priority: 10, enabled: false),
    },
    actions: {
        "jump": (bindings: [Key(Space), Button(South)]),
        "fire": (bindings: [Mouse(Left), Axis(axis: RightTrigger, half: Positive, deadzone: 0.1)], threshold: 0.5),
        "steer": (kind: Axis, bindings: [KeyAxis(negative: A, positive: D), Axis(axis: LeftX, deadzone: 0.2)]),
        "move": (kind: Vector, bindings: [Keys(up: W, down: S, left: A, right: D), Stick(stick: Left, deadzone: 0.15, mode: Radial)]),
        "look": (kind: Vector, bindings: [Stick(stick: Right, modifiers: (invert_y: true, sensitivity: 1.5, curve: 2.0))]),
        "reload": (bindings: [Key(R), Button(West)], interaction: Hold(time: 0.5)),
        "save": (bindings: [Chord(modifier: Control, key: S)]),
        "confirm": (bindings: [Key(Enter), Button(South)], context: "menu"),
    },
)
```

Action and context names must be unique (a name defined twice is an error
with its location). Edits to `input.ron` apply while the game runs (the
player's runtime rebinding is kept on top of the new file; a malformed edit
is logged and the previous actions stay).

| Binding | Meaning |
|---------|---------|
| `Key(Space)` | A key (names as in [`input`](#input), e.g. `W`, `Digit1`, `LeftBracket`). |
| `Mouse(Left)` | `Left`, `Right`, `Middle`, `Back`, `Forward`. |
| `Button(South)` | A gamepad button on any pad (see [`gamepad`](#gamepad)). |
| `Axis(axis: LeftX, half: Full, deadzone: 0.15)` | A gamepad axis on any pad; `half: Positive`/`Negative` reads one direction as 0..1. |
| `KeyAxis(negative: A, positive: D)` | Two keys as a -1..1 axis. |
| `Keys(up: W, down: S, left: A, right: D)` | Four keys as a 2D vector (diagonals normalized). |
| `Stick(stick: Left, deadzone: 0.15, mode: Radial)` | `Left`, `Right` or `DPad`; `mode: Axial` snaps small diagonals to the axes. |
| `Chord(modifier: Control, key: S)` | A key while a modifier key is held (Ctrl+S); pressing the modifier after the key does not fire it. Actions bound to the plain key still see the key. |

**Modifiers** shape `Axis` and `Stick` bindings after the deadzone:
`modifiers: (invert_x: true, invert_y: true, sensitivity: 1.5, curve: 2.0)`
(every field optional). `curve` is a response-curve exponent (0.2-5, 1 is
linear; above 1 gives finer aim near the centre, keeping a stick's
direction), `sensitivity` scales the result (0-10; the value is clamped to
the action's range again, so above 1 reaches full deflection sooner), then
`invert_x` negates an axis or a stick's X and `invert_y` a stick's Y.
Options menus change them at run time with `input.set_invert`,
`input.set_sensitivity` and `input.set_response_curve`; the change is part
of the player's rebinding (`input.export_bindings`, `prefs.save_settings`).

Kinds: `Button` (default; value 0..1, the strongest binding), `Axis`
(-1..1, the binding with the largest magnitude) and `Vector` (2D bindings
summed, length clamped to 1). An action is *down* while its value's
magnitude is at least `threshold` (default 0.5); *pressed*/*released* are
crossings of that threshold, so an analog trigger presses exactly once when
pulled past half-way. Deadzones ignore small deflections and rescale the
rest to start at 0; a radial deadzone works on the stick vector's length
and keeps its direction. A press is never lost: releasing and pressing a
binding again within one frame, or pressing the keyboard binding while a
pad still holds the same action, counts as a new press.

**Interactions** decide when `input.action_triggered` fires:
`Press` (default; the same as `action_pressed`), `Hold(time: 0.5)` (once,
after the action has been down that long), `Tap(max_time: 0.2)` (on
release, if it was down at most that long) and `DoubleTap(max_gap: 0.3)`
(on the second press within the gap). Times are 0-10 s. `action_down`,
`action_pressed` and `action_released` keep reporting the raw state, so a
tap-or-hold button can drive both.

**Contexts** group actions that only apply in some situations (a menu, a
vehicle). An action without `context` is always enabled. Actions of a
disabled context read as up. When several enabled contexts use the same
physical input, the highest priority context takes it (with
`consume: false` it shares it instead), so the menu's `confirm` on South
does not also jump. When enabling, disabling or re-prioritising a context
(or rebinding) changes which inputs an action may use, that action is
re-baselined: a control already held before the change does not fire a
press (closing the menu with the Escape that also pauses does not pause
again), and a release the change causes is not a `Tap`. Controls pressed
after the change work normally — also a held control that is released and
pressed again within the frame of the change — and actions the change does
not touch keep their edges. Contexts are switched from scripts:

| Function | Returns |
|----------|---------|
| `input.action_down(name: str)` / `action_pressed` / `action_released` | `bool` |
| `input.action_value(name: str)` | `float` — Button 0..1, Axis -1..1, Vector length |
| `input.action_vector(name: str)` | `vec2` — Vector actions (+Y up); other kinds `(value, 0)` |
| `input.vector(neg_x: str, pos_x: str, neg_y: str, pos_y: str)` | `vec2` — four actions as one vector, like Godot's `Input.get_vector`: `x = pos_x - neg_x`, `y = pos_y - neg_y` from each action's value clamped to 0..1 (an Axis action counts its positive half), length clamped to 1 (two keys give a unit diagonal, a half-tilted stick stays at 0.5). The bindings' own deadzones apply. `input.vector("left", "right", "forward", "back")` gives x right and y back. |
| `input.vector_deadzone(neg_x, pos_x, neg_y, pos_y, deadzone: float)` | `vec2` — the same with a circular deadzone (0–0.95) on the combined vector: shorter vectors give zero, longer ones are rescaled to start at 0 (Godot's `deadzone` argument). |
| `input.has_action(name: str)` | `bool` |
| `input.action_bindings(name: str)` | `[str]` — bindings in text form |
| `input.add_binding(name: str, binding: str)` | Add a binding at run time (duplicates are ignored). |
| `input.remove_binding(name: str, index: int)` | Remove the binding at `index`. |
| `input.clear_bindings(name: str)` | Remove all bindings of an action. |
| `input.reset_bindings()` | Restore every action from `input.ron`. |
| `input.pressed_binding()` | `str` — the key, mouse button or gamepad button pressed this frame (`""` if none), for "press a key" rebinding screens. |
| `input.actions()` | `[str]` — action names, sorted. |
| `input.action_triggered(name: str)` | `bool` — the action's interaction fired (see above). |
| `input.action_hold_time(name: str)` | `float` — seconds the action has been down (0 while up); for charge meters. |
| `input.contexts()` | `[str]` — declared context names. |
| `input.action_context(name: str)` | `str` — the action's context (`""` for an always-enabled action). |
| `input.set_context_enabled(name: str, on: bool)` / `input.context_enabled(name: str)` | Enable or disable a context / `bool`. |
| `input.set_context_priority(name: str, priority: int)` / `input.context_priority(name: str)` | Change a context's priority (-1000..1000) / `int`. |
| `input.binding_conflicts(binding: str)` | `[str]` — actions that already use any physical input of `binding` (keys inside composites and chords count), to warn or swap in a rebinding screen. Every context is searched, including ones that can never be enabled together with the rebound action (a menu's `confirm` on South is listed for gameplay `jump`); compare `input.action_context` to keep only the conflicts that matter. |
| `input.pressed_binding_except(exclude: [str])` | `str` — like `pressed_binding`, ignoring the listed bindings (at most 64), e.g. `["key:Escape"]` when Escape cancels the capture. |
| `input.export_bindings()` | `str` — the player's rebinding (only the actions that differ from `input.ron`) as a compact document; `"{}"` without changes. |
| `input.import_bindings(doc: str)` | `bool` — restore an exported document. Actions that no longer exist or bindings that no longer fit are skipped with a warning (old preferences never break a new version); a malformed document logs an error, returns `false` and changes nothing. |
| `input.binding_label(binding: str, family: str)` | `str` — a label for a controls menu: `"Space"`, `"Ctrl+S"`, `"W/A/S/D"`, `"Left Stick Up"`, and `button:South` as `"A"` (`xbox`), `"Cross"` (`playstation`), `"B"` (`nintendo`) or `"South"` (`generic`). |

Binding text form: `key:Space`, `mouse:Left` (or `mouse:0`),
`button:South`, `axis:LeftX`, `axis:RightTrigger+` / `axis:LeftY-` (one
half), `axis:LeftX@0.2` (deadzone), `keyaxis:A,D`, `keys:W,S,A,D` (up, down,
left, right), `stick:Left`, `stick:Right@0.2`, `stick:Left@0.1:axial`,
`stick:DPad`, `chord:Control+S`. Axis and stick bindings take modifiers as
`~` suffixes: `~invert` (an axis, or both stick axes), `~invert_x`,
`~invert_y`, `~sens=1.5`, `~curve=2`, e.g.
`stick:Right@0.1~invert_y~sens=2`. Unknown action names, unknown contexts and
malformed bindings are script errors. Binding the key that is being held
(the Enter that confirmed "rebind") does not fire a press until it is
released and pressed again.

```spark
// A rebinding screen: wait for a key or button (Escape cancels), take it
// away from any action that used it, and persist the result.
var waiting = true
fn on_update(dt: float) {
    if not waiting { return }
    if input.key_pressed("Escape") {
        waiting = false
        return
    }
    let pressed = input.pressed_binding_except(["key:Escape"])
    if pressed == "" { return }
    let taken = input.binding_conflicts(pressed)
    for i in 0..taken.len() {
        // The menu may keep using the same button.
        if input.action_context(taken[i]) != input.action_context("jump") { continue }
        let list = input.action_bindings(taken[i])
        for j in 0..list.len() {
            if list[list.len() - 1 - j] == pressed { input.remove_binding(taken[i], list.len() - 1 - j) }
        }
    }
    input.clear_bindings("jump")
    input.add_binding("jump", pressed)
    prefs.save_settings()   // stores input.export_bindings() with the other settings
    waiting = false
}
```

### Input buffer and modifiers

| Function | Returns |
|----------|---------|
| `input.buffered(name: str, seconds: float)` | `bool` — was the action pressed at most `seconds` (0-10) ago in this layer and not consumed since? Check it when the press can take effect (landing, an attack ending) so a press a few frames early still counts. A rebinding or context change of the action and a pause drop the buffered press. |
| `input.consume(name: str)` | `bool` — forget the buffered press (returns whether there was one), so it acts once. Each layer (`on_update`, `on_fixed_update`) has its own buffer. |
| `input.set_invert(name: str, invert_x: bool, invert_y: bool)` | `int` — set the invert modifiers of every axis and stick binding of the action (`invert_x` inverts an axis binding; `invert_y` applies to sticks); returns how many bindings changed. |
| `input.set_sensitivity(name: str, sensitivity: float)` | `int` — the same for sensitivity (0-10]. |
| `input.set_response_curve(name: str, exponent: float)` | `int` — the same for the response-curve exponent (0.2-5). |

```spark
// Jump buffering: a jump pressed up to 0.15 s before touching the
// ground still happens.
var grounded = false
var vertical_speed = 0.0
fn on_fixed_update(dt: float) {
    if grounded and input.buffered("jump", 0.15) {
        input.consume("jump")
        vertical_speed = 6.0
    }
}
```

### Local players

`input.action_*` merge every device, which is right for single-player
games. For local co-op, create *players* (up to 8) and give each its own
devices: `"keyboard"` (keyboard and mouse together) or `"gamepad:N"`. A
player's actions (`input.player_action_*`) read only the devices it owns,
with the same `input.ron`, contexts and interactions as the merged actions,
which keep working as before. With joining on, an unassigned device that
presses a button (or the join action's binding) becomes a new player on its
own; the press that joins is not also a press of the new player's actions
(South joins, it does not also jump). Moving a device between players
re-baselines both, so held buttons do not press anything. A disconnected
gamepad stays assigned and its player continues when it reconnects.
Contexts are shared by all players unless a player overrides one with
`input.set_player_context`: in split-screen, the player who opens their
pause or inventory menu enables the menu context for themselves only, so
the menu's bindings consume their buttons while the others keep playing.
A player keeps its overrides until `input.reset_player_contexts` (shared
`input.set_context_enabled` calls do not change an overridden context for
that player); the merged `input.action_*` always follow the shared state.

| Function | Returns |
|----------|---------|
| `input.set_joining(max_players: int, action: str)` | Turn joining on until `max_players` (1-8) players exist, or off with 0. `action` is the action whose bindings join (`""`: any key, mouse button or gamepad button). |
| `input.player_joined(player: int)` | `bool` — the player joined by pressing a button in this frame (or fixed step). |
| `input.add_player()` | `int` — a new player without devices (the lowest free id 0-7), or -1 if all 8 exist. |
| `input.remove_player(player: int)` | `bool` — remove a player; its devices become unassigned. |
| `input.players()` | `[int]` — player ids, ascending. |
| `input.devices()` | `[str]` — `"keyboard"` and every connected `"gamepad:N"`. |
| `input.assign_device(player: int, device: str)` | Give a device to a player (taking it from its previous owner). |
| `input.unassign_device(device: str)` | `int` — take a device away; returns its player or -1. |
| `input.device_player(device: str)` | `int` — the player owning a device, or -1. |
| `input.player_devices(player: int)` | `[str]` — the player's devices. |
| `input.player_action_down(player: int, name: str)` / `player_action_pressed` / `player_action_released` / `player_action_triggered` | `bool` |
| `input.player_action_value(player: int, name: str)` | `float` |
| `input.player_action_vector(player: int, name: str)` | `vec2` |
| `input.player_buffered(player: int, name: str, seconds: float)` / `input.player_consume(player: int, name: str)` | The input buffer of one player. |
| `input.set_player_context(player: int, context: str, on: bool)` | Enable or disable a context for one player only (re-baselines that player's actions like a shared change, so a held button does not press anything). |
| `input.player_context_enabled(player: int, context: str)` | `bool` — the player's override, else the shared state. |
| `input.reset_player_contexts(player: int)` | Drop the player's overrides: it follows the shared contexts again. |

Unknown players, unknown contexts and malformed device names are script errors.

```spark
// Drop-in co-op: whoever presses Start joins and gets a character.
var heroes: {int: entity} = {}
fn on_start() { input.set_joining(4, "pause") }
fn on_update(dt: float) {
    let ps = input.players()
    for i in 0..ps.len() {
        let p = ps[i]
        if input.player_joined(p) { heroes[p] = world.spawn("Player " + str(p + 1)) }
        if heroes.has(p) {
            let dir = input.player_action_vector(p, "move")
            heroes[p].position = heroes[p].position + vec3(dir.x, 0, -dir.y) * 4.0 * dt
        }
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
released and the sticks return to rest, and when it regains focus held
sticks and triggers read their position again right away. Values arrive
raw from the device (no hidden platform deadzone), so the deadzones of
bindings and `gamepad.stick` are the only ones.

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
| `gamepad.family(pad: int)` | `str` — `"xbox"`, `"playstation"`, `"nintendo"` or `"generic"` from the device name (`"generic"` for an empty slot); pass it to `input.binding_label` for button prompts. |

Pad ids outside 0-7 and unknown button/axis names are script errors;
querying a slot without a pad returns `false` / `0`.

The UI consumes the input it uses: a mouse button pressed over a UI element
that receives hits reads as up through `input.mouse_*` until it is released
(clicking a button never also fires the weapon), the wheel reads as zero
while it scrolls a UI scroll view, and every key reads as up while a UI text
field is being edited (`input.text()` is then empty too). Input actions see
the same filtered input. `ui.pointer_over_ui()` tells whether the pointer is
over UI.

## `time`

`time.delta()`, `time.elapsed()`, `time.frame() -> int`,
`time.fixed_delta()`, `time.scale()`, `time.set_scale(s: float)` (0 pauses
gameplay time; at most 100, larger values are an error).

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

`time.clock() -> float` reads a monotonic, high-resolution clock in seconds
(its zero is arbitrary: subtract two readings). Unlike the frame times it
moves while a hook runs, so it can time script work, like Godot's
`Time.get_ticks_usec()`:

```spark
fn on_start() {
    let t0 = time.clock()
    for i in 0..100 {
        world.spawn_primitive("cube", vec3(float(i), 0, 0))
    }
    print(f"spawning took {(time.clock() - t0) * 1000.0:.2} ms")
}
```

`time.fixed_update_ms() -> float` is the wall-clock time in milliseconds
that every script's `on_fixed_update` together took in the last fixed step
(0 before the first): the script side of a fixed step, next to
`physics.step_ms()` for the physics side. Benchmarks compare it with
Godot's `_physics_process` time.

It is real time, different on every run: use it to measure, never for
gameplay (which must use `time.delta()` to stay deterministic and pause with
the time scale).

`time.fixed_alpha() -> float` is the fraction (0..1) of a fixed step that
has passed since the last physics step. Physics bodies are drawn
interpolated by this fraction between the last two steps (opt out per body
with `rigid_body.interpolate: false`), so entities attached to them as
children move smoothly; a script-driven follow camera should track the
target's `render_position` (not `world_position`, which is the latest
simulated pose) to move in step with what is drawn.

## `physics`

| Function | Returns | Description |
|----------|---------|-------------|
| `physics.raycast(origin: vec3, dir: vec3, max_dist: float)` | `bool` | Closest hit (sensors ignored). Details via `hit_*`. |
| `physics.raycast_from(ignore: entity, origin, dir, max_dist)` | `bool` | Same, ignoring one entity's body/collider. |
| `physics.raycast_masked(origin, dir, max_dist, mask: int)` | `bool` | Closest hit among colliders whose layers intersect `mask`. |
| `physics.raycast_all(origin, dir, max_dist, mask: int)` | `int` | Every hit along the ray, sorted by distance; returns the count. Read them with `hit_*_at(i)`. |
| `physics.sphere_cast(origin: vec3, radius: float, dir: vec3, max_dist: float, mask: int)` | `bool` | Sweep a sphere; `hit_distance()` is how far it travelled before touching (0 if it starts overlapping). |
| `physics.sphere_cast_from(ignore: entity, origin: vec3, radius: float, dir: vec3, max_dist: float)` | `bool` | Same, ignoring one entity's body and colliders (all layers, sensors ignored) — e.g. a follow camera pulling in in front of walls without hitting the player it orbits. |
| `physics.box_cast(origin: vec3, half_extents: vec3, rotation: quat, dir: vec3, max_dist: float, mask: int)` | `bool` | Sweep a box. |
| `physics.capsule_cast(origin: vec3, half_height: float, radius: float, rotation: quat, dir: vec3, max_dist: float, mask: int)` | `bool` | Sweep a capsule (Y-aligned before `rotation`). |
| `physics.hit_entity()` | `entity` | Body entity of the last hit. |
| `physics.hit_point()` / `hit_normal()` | `vec3` | Point on the hit surface and its normal. |
| `physics.hit_distance()` | `float` | -1 when the last query missed. |
| `physics.hit_count()` | `int` | Hits of the last query (0 or 1 for single-hit queries). |
| `physics.hit_entity_at(i: int)` / `hit_collider_at(i)` | `entity` | Body (or collider) entity of hit `i`. |
| `physics.hit_point_at(i)` / `hit_normal_at(i)` | `vec3` | |
| `physics.hit_distance_at(i)` | `float` | An index outside `0..hit_count()` is an error. |
| `physics.overlap_sphere(center: vec3, radius: float)` | `[entity]` | Colliders overlapping a sphere. |
| `physics.overlap_sphere_masked(center, radius, mask: int)` | `[entity]` | Same, filtered by layers. |
| `physics.overlap_box(center: vec3, half_extents: vec3, rotation: quat, mask: int)` | `[entity]` | Colliders overlapping a box (sensors included). |
| `physics.world_anchor()` | `entity` | The "world" joint target: pass it to `add_*_joint` to pin a body to a fixed point. |
| `physics.overlap_capsule(center: vec3, half_height: float, radius: float, rotation: quat, mask: int)` | `[entity]` | Colliders overlapping a capsule. |
| `physics.layer(name: str)` | `int` | Bit of a named collision layer (project setting `simulation.collision_layers`; default `["default"]`). Unknown names are an error. |
| `physics.mask(names: str)` | `int` | Mask of several layers: `"player\|enemy"` (also `,`), `"all"`, `"none"`. Masks are plain ints: `physics.layer("a") + physics.layer("b")` works too. |
| `physics.gravity()` / `physics.set_gravity(g: vec3)` | | |
| `physics.substeps()` | `int` | Solver substeps per physics step (project setting `simulation.physics_substeps`, default 4). A constant force `f` on mass `m` moves a body by `v*dt + (f/m)*dt*dt*(n+1)/(2n)` per step, so trajectory previews can integrate exactly like the engine. With 1 substep the step is symplectic Euler, which keeps orbits under script gravity from gaining energy. |
| `physics.step_ms()` | `float` | Wall-clock milliseconds the last physics step took (syncing the world into the simulation, the solver step and writing poses back; not the `on_collision` hooks it triggers). For benchmarks and debug HUDs, or to spawn less debris when physics gets expensive. 0 before the first step. |
| `physics.body_count()` | `int` | Rigid bodies in the simulation (fixed, kinematic and dynamic). |
| `physics.awake_body_count()` | `int` | Dynamic and kinematic bodies that are awake, i.e. that the last step simulated; resting bodies fall asleep and cost almost nothing. |
| `physics.contact_pair_count()` | `int` | Collider pairs that touched (at least one contact point) in the last step; sensor overlaps are not counted. |

Query masks select colliders by their *layers* only; a collider's own mask
only decides what it touches. Overlaps return *collider* entities (the
`hit_*` functions return the body, `hit_collider_at` the collider).
Editing a collider or body (material, layers, mass, damping...) never
re-creates it: touching colliders stay touching without new
`on_collision` / `on_collision_end` events, a layer change that separates
them reports one end, and switching a collider between solid and sensor
reports one end and one start. Casts and rays ignore sensors, overlaps
include them. Sizes must be positive and finite, directions non-zero and
masks between 0 and 4294967295 — anything else is a script error.

### Collision layers

Name up to 32 layers in the project manifest:

```ron
simulation: (collision_layers: ["default", "player", "enemy", "debris"]),
```

Every collider starts on `default` (bit 0) and interacts with everything.
Give enemies their own layer and let their bullets ignore each other:

```spark
fn on_start() {
    self.collision_layers = physics.layer("enemy")
    self.collision_mask = physics.mask("default|player")
}

fn on_update(dt: float) {
    if physics.raycast_masked(self.world_position, self.forward, 50.0, physics.mask("player")) {
        debug.line(self.world_position, physics.hit_point(), vec3(1, 0, 0))
    }
}
```

### Joints

Joints connect the entity's body to another entity's body (or to the world
with `physics.world_anchor()`). Anchors and axes are given in world space
when the joint is added; limits and positions are measured from that pose
for the joint's whole life — changing motors, limits or break forces later
(even every frame) never moves that zero. If either body is destroyed the
joint simply stops acting.

* **Mass ratios.** The solver cannot hold a heavy body with a chain of very
  light ones: keep connected bodies within about 1:10 of each other (a
  0.1 m sphere at the default density weighs 4 g — give links `set_mass`)
  and raise `simulation.physics_substeps` for long chains.
* **Break forces** compare with the instantaneous force (`joint_force()`),
  which includes dynamic peaks: a load that drops onto a rope pulls up to
  about twice its weight. Leave a margin.

```spark
fn on_start() {
    let frame = world.find("Door Frame")
    self.add_hinge_joint(frame, self.world_position - self.right * 0.5, vec3(0, 1, 0))
    self.set_joint_limits(-1.5, 1.5)
    self.set_joint_break_force(5000.0, 0.0)
}

fn on_joint_break(other: entity) {
    audio.play_at("assets/audio/crack.wav", self.world_position)
}
```

### Character controller

A capsule with a **Character Controller** (Create → Physics → **Player
Character** makes one) is the way to build a player: `walk` handles gravity,
jumps, steps, slopes, ground snapping and moving platforms.

```spark
export var speed: float = 6.0

fn on_start() {
    self.add_character_controller()     // no-op when the components exist
}

fn on_fixed_update(dt: float) {
    let input_dir = vec3(input.axis("A", "D"), 0, input.axis("W", "S"))
    if input.key_pressed("Space") {
        self.jump()
    }
    self.walk(input_dir.normalized() * speed, dt)
    if self.just_landed {
        audio.play_at("assets/audio/land.wav", self.world_position)
    }
}
```

`move_and_slide` is the low-level move underneath: it resolves exactly the
motion you give it (add gravity to `velocity` yourself) and is the tool for
custom movement (wall running, swimming, ladders). Don't mix the two on one
character in the same step.

### Vehicles

A **Vehicle** is a dynamic body driven by raycast **Vehicle Wheels** on its
child entities: each wheel casts a ray down from its mount, and the
suspension, engine, brake and tyre forces push the chassis where it touches
the ground. Wheels are not bodies; the physics poses the wheel entities
(suspension, steering, spin), so a wheel mesh on them turns and bounces.
The vehicle drives along its local +Z with +Y up; positive `steering` turns
left. The model is Godot's `VehicleBody3D` (from Bullet's
`btRaycastVehicle`), with Godot's field names, units and defaults, so a car
tuned there drives the same way here: the same tyre grip, friction circle,
suspension ray and roll influence. The one difference: a braking wheel
stops only its share of the chassis, so braked cars do not jitter as they
can in Godot. Godot gives a `VehicleBody3D` a mass of 40 kg unless set;
give the rigid body the same `mass` when porting a Godot car (the forces
scale with it).

```spark
fn on_fixed_update(dt: float) {
    self.engine_force = input.axis("S", "W") * 40.0
    self.brake = 0.0
    if input.key_pressed("Space") {
        self.brake = 2.0
    }
    // Turn the wheels towards the target at 1.5 rad/s.
    let target = input.axis("D", "A") * 0.4
    let turn = 1.5 * dt
    self.steering = math.clamp(target, self.steering - turn, self.steering + turn)
}
```

| Member | Type | Description |
|--------|------|-------------|
| `add_vehicle()` | | Make the entity a vehicle (its rigid body becomes dynamic; one is added if missing). Give it colliders for the chassis. |
| `add_vehicle_wheel(position: vec3, radius: float, traction: bool, steering: bool)` | `entity` | Add a wheel entity under the vehicle at `position` (local; the ray goes along the wheel's local −Y). `traction` wheels are driven by `engine_force`, `steering` wheels turn with `steering`. Returns the wheel. |
| `engine_force` | `float` | Force (N) each traction wheel pushes with; negative reverses. At most 10⁷ in size. |
| `brake` | `float` | Braking impulse of every wheel (Godot's units: 1–5 for a car), 0 to 10⁷. |
| `steering` | `float` | Steering angle of the steering wheels (radians, −π/2 to π/2). |
| `vehicle_speed` | `float` | Read-only: speed along the vehicle's forward axis (m/s, negative reversing). |
| `set_wheel_suspension(stiffness: float, travel: float, rest_length: float)` | | On a wheel: spring stiffness per kg of chassis (Godot's `suspension_stiffness`), travel each way from rest (m) and rest length (m). |
| `set_wheel_damping(compression: float, relaxation: float)` | | On a wheel: damping while compressing and extending. |
| `set_wheel_friction(friction_slip: float, roll_influence: float)` | | On a wheel: tyre grip (low values slide, 10+ grips) and how much side forces roll the chassis (0 keeps it upright, 1 is physical). |
| `wheel_in_contact` | `bool` | Read-only, on a wheel: its ray touched the ground in the last step. |
| `wheel_skid` | `float` | Read-only, on a wheel: grip, 1 holding to 0 sliding (0 in the air). Use it for skid marks and tyre sounds. |
| `wheel_rpm` | `float` | Read-only, on a wheel: spin in revolutions per minute. |

The controls are fields of the Vehicle component, so the inspector shows
them; the wheel tuning is on each **Vehicle Wheel** (radius, rest length,
travel, stiffness, damping, friction slip, roll influence, max suspension
force). A wheel's mount is where it was when the vehicle was first
simulated, and a wheel must be a direct child of its vehicle. A parked
vehicle falls asleep like any body; any non-zero control wakes it.

### Contacts

```spark
fn on_contact(other: entity, point: vec3, normal: vec3, impulse: float) {
    if impulse > 2.0 {
        audio.play_at("assets/audio/thud.wav", point)
    }
}
```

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

HUD pixels are *logical* pixels: on a HiDPI display (scale factor 2) the
player maps one HUD pixel to two physical pixels, so text and bars keep
their size instead of shrinking. `ui.screen_size()` and
`input.mouse_position()` use the same logical units, so layouts written
against them work at every scale.

| Function | Description |
|----------|-------------|
| `ui.screen_size() -> vec2` | Size of the game view in (logical) pixels (in the editor: the Play → Game View Size the game is shown at). |
| `ui.scale_factor() -> float` | Physical pixels per HUD pixel (1 on standard displays, 2 on typical HiDPI ones). |
| `ui.text(text: str, pos: vec2, size: float, color: vec3)` | Text with its top-left at `pos`; `size` is the font height in pixels. |
| `ui.text_centered(...)` / `ui.text_right(...)` | Same, anchored at the top-centre / top-right. |
| `ui.text_alpha(text: str, pos: vec2, size: float, color: vec3, alpha: float)` | Like `ui.text` with opacity (`alpha` clamped to 0..1) — fading messages and damage numbers. |
| `ui.text_centered_alpha(text: str, pos: vec2, size: float, color: vec3, alpha: float)` | `ui.text_centered` with opacity: a fading message centred on `pos`. |
| `ui.rect(pos: vec2, size: vec2, color: vec3, alpha: float)` | Filled rectangle. |
| `ui.line(a: vec2, b: vec2, width: float, color: vec3)` | Line segment. |
| `ui.circle(center: vec2, radius: float, color: vec3, alpha: float)` | Filled circle. |
| `ui.ring(center: vec2, radius: float, width: float, color: vec3)` | Circle outline. |
| `ui.image(path: str, pos: vec2, size: vec2, tint: vec3, alpha: float)` | A PNG/JPEG image asset stretched over the rect (error if it cannot be loaded). |
| `ui.text_font(text: str, font: str, pos: vec2, size: float, color: vec3)` | Text in a project `.ttf`/`.otf` font (empty `font`: built-in). Right-to-left text (Hebrew, Arabic) is drawn in visual order. Error if the font cannot be loaded. |
| `ui.button(id: str, text: str, pos: vec2, size: vec2) -> bool` | A quick debug button; returns `true` in the frame it is clicked (pressed and released over it). `id` (1–256 bytes) identifies it across frames. It captures the click like retained UI. |

Retained canvases (below) are drawn over this HUD, except canvases with a
negative `sort_order`, which are drawn under it.

### Retained UI

Menus and HUDs are usually built from UI entities in the scene (`ui_canvas`,
`ui_rect`, `ui_image`, `ui_text`, `ui_button`, `ui_toggle`, `ui_slider`,
`ui_text_field`, `ui_dropdown`, `ui_scroll_view`, layout components) — see
[ui.md](ui.md) — and scripts react to their [hooks](#lifecycle-hooks) and
change them with these functions. `e` is any UI entity; every function fails
with a clear error if `e` is destroyed or lacks the component it needs.
Setters never trigger `on_ui_*` hooks (those report what the player did).

| Function | Description |
|----------|-------------|
| `ui.get_text(e: entity) -> str` / `ui.set_text(e: entity, text: str)` | Text of a `ui_text`, or of a `ui_text_field` (truncated to its `max_length`). |
| `ui.get_color(e: entity) -> vec3` / `ui.set_color(e: entity, c: vec3)` | Color of the element's `ui_image` (or of its `ui_text` without an image), display RGB 0..1. |
| `ui.get_alpha(e: entity) -> float` / `ui.set_alpha(e: entity, a: float)` | Its opacity (clamped to 0..1). |
| `ui.get_image(e: entity) -> str` / `ui.set_image(e: entity, path: str)` | Texture of a `ui_image` (validated project path; empty: solid color). |
| `ui.get_fill(e: entity) -> float` / `ui.set_fill(e: entity, amount: float)` | Fill amount of a filled `ui_image` (0..1) — health bars, cooldowns. |
| `ui.get_value(e: entity) -> float` / `ui.set_value(e: entity, v: float)` | Slider value (clamped to its range and snapped to its step). |
| `ui.is_on(e: entity) -> bool` / `ui.set_on(e: entity, on: bool)` | Toggle state (turning a radio-group toggle on turns the others of its group off). |
| `ui.get_selected(e: entity) -> int` / `ui.set_selected(e: entity, i: int)` | Selected option of a `ui_dropdown` (-1: none, the label shows the placeholder; error when out of range). |
| `ui.selected_text(e: entity) -> str` | Text of the selected option (empty when none). |
| `ui.get_options(e: entity) -> [str]` / `ui.set_options(e: entity, options: [str])` | A dropdown's options (at most 1024; the selection is kept while its index still exists, else cleared). |
| `ui.get_option_icons(e: entity) -> [str]` / `ui.set_option_icons(e: entity, icons: [str])` | A dropdown's option icons by option index (project images; `""` for none; at most 1024; error on an invalid path). |
| `ui.is_open(e: entity) -> bool` / `ui.set_open(e: entity, open: bool)` | Whether the dropdown's list is open. Opening focuses it (error if it is not interactable); one list is open at a time. |
| `ui.is_interactable(e: entity) -> bool` / `ui.set_interactable(e: entity, b: bool)` | Whether a button, toggle, slider, text field or dropdown reacts to input. |
| `ui.is_visible(e: entity) -> bool` / `ui.set_visible(e: entity, b: bool)` | `ui_rect.visible`: hidden elements and their children are not drawn, hit, navigated or laid out. |
| `ui.get_position(e: entity) -> vec2` / `ui.set_position(e: entity, p: vec2)` | `ui_rect.position` (canvas units, offset of the pivot from the anchors). |
| `ui.get_size(e: entity) -> vec2` / `ui.set_size(e: entity, s: vec2)` | `ui_rect.size` (canvas units). |
| `ui.rect_position(e: entity) -> vec2` / `ui.rect_size(e: entity) -> vec2` | The element's on-screen bounding rect in pixels as last laid out (zero until it was drawn once). |
| `ui.get_scroll(e: entity) -> vec2` / `ui.set_scroll(e: entity, offset: vec2)` | Scroll offset of a `ui_scroll_view` (canvas units, clamped to the content). |
| `ui.focus(e: entity)` / `ui.clear_focus()` / `ui.focused() -> entity` | Keyboard/gamepad focus. Focus a menu's first button in `on_start` so keyboard players can navigate; arrows do not take the focus by themselves (Tab does). Only buttons, toggles, sliders, text fields and dropdowns can be focused. |
| `ui.clicked(e: entity) -> bool` / `ui.hovered(e: entity) -> bool` / `ui.pressed(e: entity) -> bool` | Polling alternative to the hooks: clicked this frame, under the pointer, held down. |
| `ui.pointer_over_ui() -> bool` | The pointer is over UI that receives hits (or a `ui.button`). |
| `ui.screen_to_canvas(e: entity, p: vec2) -> vec2` / `ui.canvas_to_screen(e: entity, p: vec2) -> vec2` | Convert between screen pixels and canvas units of `e`'s canvas (for world-space canvases, the point on the canvas plane). |
| `ui.canvas_scale(e: entity) -> float` | Pixels per canvas unit of `e`'s canvas. |

```spark
// On the menu canvas: one script for every widget.
var start: entity
var volume: entity
fn on_start() {
    start = world.find("Start Button")
    volume = world.find("Volume Slider")
    ui.focus(start)
}
fn on_ui_click(e: entity) {
    if e == start { scene.load("scenes/level1.scene.ron") }
}
fn on_ui_value_changed(e: entity, value: float) {
    if e == volume { audio.set_master_volume(value) }
}
```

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
| `env.exposure()` / `env.set_exposure(v: float)` | `float` | Exposure as a linear multiplier (`2^exposure_ev`; setting it stores `log2(v)`, values ≤ 0 give the darkest exposure). |
| `env.exposure_ev()` / `env.set_exposure_ev(ev: float)` | `float` | Exposure in stops (−16..16): 0 is a camera at EV100 15 (sunny day), +8 is EV100 7 (interior). See the light units in `docs/renderer.md`. |
| `env.bloom_intensity()` / `env.set_bloom_intensity(v: float)` | `float` | Bloom strength. |
| `env.sky_intensity()` / `env.set_sky_intensity(v: float)` | `float` | Brightness of the visible sky relative to `ibl_intensity`. |
| `env.sky_tint()` / `env.set_sky_tint(c: vec3)` | `vec3` | Tint of the sky and of the ambient light it casts. |
| `env.ibl_tint()` / `env.set_ibl_tint(c: vec3)` | `vec3` | Tint of the ambient (image-based) light only; the visible sky keeps its colour (0–64). |
| `env.ibl_max_radiance()` / `env.set_ibl_max_radiance(v: float)` | `float` | Brightest radiance of the sky that reaches the ambient light. 0 (and any value ≤ 0 when setting) means automatic: an HDRI's sun is clamped to 20 when the scene has a shadow-casting sun. Otherwise clamped to 0.001–65504 (65504 keeps the HDRI's sun, as Godot does). Rebuilds the sky's lighting, so change it on events, not every frame. |
| `env.flat_ambient_color()` / `env.set_flat_ambient_color(c: vec3)` | `vec3` | Colour of the flat ambient light (0–64). |
| `env.flat_ambient_intensity()` / `env.set_flat_ambient_intensity(v: float)` | `float` | Strength of a constant ambient light added to every surface (Bevy's `AmbientLight`; 0 = off, clamped to 0–64, in the radiance units of the sky: Bevy's brightness in cd/m² ÷ 39321.6). |
| `env.hdri_rotation()` / `env.set_hdri_rotation(deg: float)` | `float` | Rotation of the environment around the vertical axis in degrees. |
| `env.set_sky_colors(top: vec3, horizon: vec3, ground_horizon: vec3, ground: vec3)` | — | Colours (linear RGB, 0–64) of the procedural sky used when the scene has no HDRI (Godot's `ProceduralSkyMaterial`); it also lights the scene. Rebuilding the sky's lighting takes a few milliseconds, so change it on events (a mood switch), not every frame. |
| `env.set_sky_curves(sky: float, ground: float)` | — | How fast the horizon colours give way to the top and ground colours (0.001–1; small = thin horizon band). |
| `env.sky_top_color()` | `vec3` | The custom sky's top colour (zero without custom colours). |
| `env.clear_sky_colors()` | — | Back to Ember's default procedural sky. |
| `env.fog_enabled()` / `env.set_fog_enabled(on: bool)` | `bool` | Distance (and height) fog. |
| `env.fog_mode()` / `env.set_fog_mode(m: str)` | `str` | `"linear"`, `"exponential"` or `"exponential_squared"`. |
| `env.fog_density()` / `env.set_fog_density(v: float)` | `float` | Density per world unit (exponential modes, 0–100). |
| `env.fog_color()` / `env.set_fog_color(c: vec3)` | `vec3` | Fog color (linear RGB). |
| `env.fog_start()`, `env.fog_end()` / `env.set_fog_distance(start: float, end: float)` | `float` | Where fog starts (all modes) and where linear fog is opaque; `end` must exceed `start`. |
| `env.set_height_fog(on: bool, height: float, density: float, falloff: float)` | — | Exponential height fog: `density` at `height`, thinning upwards by `falloff` per unit. |
| `env.height_fog_density()` / `env.set_height_fog_density(v: float)` | `float` | Height fog density. |
| `env.exposure_compensation()` / `env.set_exposure_compensation(ev: float)` | `float` | Exposure offset in stops (−16..16). |
| `env.saturation()` / `env.set_saturation(v: float)` | `float` | 0 = greyscale, 1 = neutral (0–4). |
| `env.contrast()` / `env.set_contrast(v: float)` | `float` | Contrast around middle grey, 1 = neutral (0–4). |
| `env.white_balance()` / `env.set_white_balance(v: float)` | `float` | White balance temperature shift, −100 (cool) … 100 (warm). |
| `env.tint()` / `env.set_tint(v: float)` | `float` | White balance tint, −100 (green) … 100 (magenta). |
| `env.lift()`, `env.gamma()`, `env.gain()` / `env.set_lift(c)`, `env.set_gamma(c)`, `env.set_gain(c)` | `vec3` | Lift (shadows, neutral 0), gamma (mid-tones, neutral 1) and gain (highlights, neutral 1) per channel. |
| `env.vignette()` / `env.set_vignette(v: float)` | `float` | Corner darkening (0–1). |
| `env.chromatic_aberration()` / `env.set_chromatic_aberration(v: float)` | `float` | Lens color fringing (0–1). |
| `env.film_grain()` / `env.set_film_grain(v: float)` | `float` | Animated grain (0–1). |
| `env.color_lut()` / `env.set_color_lut(path: str)` | `str` | 3D color LUT asset (`.cube` file or PNG/JPEG strip of `size² × size` pixels); `""` removes it. The file must exist. |
| `env.lut_strength()` / `env.set_lut_strength(v: float)` | `float` | LUT blend (0–1). |
| `env.auto_exposure()` / `env.set_auto_exposure(on: bool)` | `bool` | Eye adaptation (range and speeds are scene settings). |
| `env.shadow_distance()` / `env.set_shadow_distance(m: float)` | `float` | How far from the camera the sun's shadow cascades reach, in metres (1–10000; the scene's shadow "Distance"). Shorter gives sharper shadows; a script can fit it to a level built at run time. |
| `env.msaa_samples()` / `env.set_msaa_samples(n: int)` | `int` | Multisample anti-aliasing: 1, 2, 4 or 8 (other values are an error; counts the GPU lacks fall back). |
| `env.lighting_scenario()` / `env.set_lighting_scenario(name: str)` | `str` | The scene's active lighting scenario (`""` without scenarios) / switch to another: its sky, exposure, post, lights (on/off, colour, intensity, the sun's direction) and baked bounce light take over at once, and reflection probes recapture. The lighting so far is kept in the scenario left. An unknown name is an error listing the scenario names. See `docs/renderer.md` ("Lighting scenarios"). |
| `env.lighting_scenarios()` | `[str]` | Every lighting scenario name of the scene, in menu order. |
| `env.volumetric_fog_enabled()` / `env.set_volumetric_fog_enabled(on: bool)` | `bool` | Volumetric fog: fog lit by the sun and the point and spot lights with their shadows (light shafts). Off by default; costs GPU time (`docs/renderer.md`). |
| `env.volumetric_fog_density()` / `env.set_volumetric_fog_density(v: float)` | `float` | Volumetric fog extinction per world unit (0–10). |
| `env.volumetric_fog_color()` / `env.set_volumetric_fog_color(c: vec3)` | `vec3` | Scattering albedo of the volumetric fog (0–1 per channel). |
| `env.volumetric_fog_quality()` / `env.set_volumetric_fog_quality(q: str)` | `str` | `"low"`, `"medium"` or `"high"`: froxel grid resolution. Unknown names are an error. |
| `env.ssr_enabled()` / `env.set_ssr_enabled(on: bool)` | `bool` | Screen-space reflections on smooth surfaces (reflection probes and the sky fill in what the screen does not show). Off by default. |
| `env.ssr_quality()` / `env.set_ssr_quality(q: str)` | `str` | `"low"`, `"medium"` or `"high"`: ray-march steps per reflection (16, 32, 64). Unknown names are an error. |
| `env.ssgi_enabled()` / `env.set_ssgi_enabled(on: bool)` | `bool` | Screen-space global illumination: one bounce of the light on screen (replaces SSAO while on; irradiance volumes, probes and the sky fill in where its rays miss). Off by default. |
| `env.ssgi_quality()` / `env.set_ssgi_quality(q: str)` | `str` | `"low"`, `"medium"` or `"high"`: rays and steps per half-resolution pixel (2×12, 4×16, 8×24). Unknown names are an error. |
| `env.ssgi_intensity()` / `env.set_ssgi_intensity(v: float)` | `float` | How much of the traced bounce replaces the probe and sky light, 0 to 1 (clamped; NaN is an error). |
| `env.reflection_probes_per_frame()` / `env.set_reflection_probes_per_frame(n: int)` | `int` | Reflection probes shaded per frame (1–8, default 4): the most relevant visible ones. Fewer is cheaper; more lets nearby probes blend. |
| `env.probe_face_budget()` / `env.set_probe_face_budget(n: int)` | `int` | Cube faces the `OnChange` and `Realtime` reflection probes render per frame together (0–24, default 6 = one capture); 0 pauses their refreshes. |
| `env.gi_probes_per_frame()` / `env.set_gi_probes_per_frame(n: int)` | `int` | Probes the dynamic irradiance volumes light again per frame together (0–65536, default 1024; each costs a few microseconds of GPU time); 0 pauses their relights. |
| `env.gi_captures_per_frame()` / `env.set_gi_captures_per_frame(n: int)` | `int` | Probes per frame that capture the surfaces they see, together (0–64, default 1; each is six small renders of the scene): every probe once before its volume's first relight, then again in turn for `Realtime` volumes; 0 pauses captures. |
| `env.gi_quality()` / `env.set_gi_quality(q: str)` | `str` | Dynamic GI quality preset of the relight budget: `"low"` (256 probes relit, 1 captured per frame), `"medium"` (the default: 1024, 1), `"high"` (4096, 4); `"custom"` when the budget is none of them. For a graphics options menu; costs in `docs/renderer.md` ("Dynamic GI quality"). Unknown names are an error. |
| `env.gi_blend_time()` / `env.set_gi_blend_time(s: float)` | `float` | Seconds over which a finished relight's light replaces the old one (0–60, default 0.5; 0 switches at once). |

Values must be finite and are clamped to the documented ranges (negative
values to 0 unless a range says otherwise).

```spark
// Dusk: warm white balance, thicker fog, a dimmer sky and a vignette.
env.set_white_balance(35.0)
env.set_fog_enabled(true)
env.set_fog_density(0.03)
env.set_sky_intensity(0.4)
env.set_vignette(0.3)
```

## Animation

Imported glTF models with animations get an `animator` component on their
root entity (`world.spawn_model`, the editor's model import or the RPC
`model.import`). Its clips are the glTF animations (translation, rotation,
scale and morph-target weight channels; STEP, LINEAR and CUBICSPLINE
interpolation; single-key clips are zero-length *poses*). Call the methods below
on the entity with the animator. Each frame the animators advance after every
script's `on_update`, then `on_late_update` runs, then world transforms are
recomputed, so poses are deterministic under fixed stepping (`play.step`);
bones written by a clip override `on_update` changes to the same property
(write them in `on_late_update` to post-process the pose), other bones stay
script-controlled.

`play_animation` always restarts the clip, so call it once (on an event or a
state change). `crossfade_animation` is idempotent and is the call to make
every frame from input-driven logic: requesting the clip that is already
playing changes nothing (a running fade continues), and requesting a clip that
is fading out resumes it from its current time and weight.

| Method / property | Returns | Description |
|-------------------|---------|-------------|
| `play_animation(clip: str)` | | Play a clip on the base layer from its start (hard cut; calling it again restarts). Loops according to the animator's `looping` (default true). |
| `crossfade_animation(clip: str, duration: float)` | | Fade into `clip` over `duration` seconds (weights always sum to 1); idempotent, see above. |
| `play_animation_layer(layer: int, clip: str, looping: bool, fade: float)` | | Play on layer 0–7 (`fade` 0 cuts, otherwise an idempotent crossfade). Higher layers blend over lower ones. |
| `set_animation_layer(layer: int, weight: float, additive: bool)` | | Layer weight (0–1) and mode: override (blend towards the layer's pose) or additive (add the clip's motion relative to its first frame, e.g. breathing on top of walking). |
| `set_animation_layer_weight(layer: int, weight: float)` | | Layer weight only (0–1); animate it for smooth layer blends. |
| `set_animation_layer_mask(layer: int, nodes: str)` | | Bone mask: the layer only animates the subtrees of the comma-separated node names (e.g. `"Spine"` for an upper-body attack over a walk); `""` removes the mask. Unknown names are errors. |
| `set_animation_clip_speed(layer: int, speed: float)` | | Speed of the layer's current clip (negative plays backwards; the animator speed multiplies it). |
| `stop_animation()` / `stop_animation_layer(layer: int, fade: float)` | | Stop every layer at once / fade one layer out over `fade` seconds (0 stops at once; the pose below shows through). |
| `animation_layer_clip(layer: int)` / `animation_layer_time(layer: int)` / `animation_layer_playing(layer: int)` | `str` / `float` / `bool` | The layer's current clip (`""` when idle), its time, and whether it plays and has not finished. |
| `animation_time` | `float` | Base-layer clip time in seconds; setting it seeks (no events fire for the skipped time). |
| `animation_speed` | `float` | Speed multiplier for every layer (negative plays backwards); stored in the component. |
| `animation_length()` | `float` | Length of the base layer's clip (0 when idle). |
| `animation_playing()` | `bool` | A layer plays a clip that has not finished (non-looping clips finish at their end and hold the last frame). |
| `animation_clip()` | `str` | Name of the base layer's clip (`""` when idle). |
| `animation_clips()` | `[str]` | Every clip of the model. |
| `clip_length(clip: str)` | `float` | Length of a clip. |
| `add_animation_event(clip: str, name: str, time: float)` | | Add an event marker; crossing it calls `on_animation_event(name)` on this entity. Markers can also be authored in the scene (`animator.events`). |
| `root_motion` | `bool` | When on, the root node's horizontal motion (and, with `animator.root_motion_yaw`, its turning) moves this entity instead of the bone (`animator.root_node` picks the node; default: the topmost translated node). With `animator.root_motion_manual` the motion is computed but not applied. |
| `root_motion_rotation` / `root_motion_manual` | `bool` | The animator's `root_motion_yaw` (also extract turning, read with `root_motion_yaw()`) and `root_motion_manual` (compute the motion without applying it) settings, for characters spawned by scripts. |
| `set_root_motion_node(node: str)` / `root_motion_node()` | / `str` | The node whose motion is extracted, by name (`animator.root_node`; `""` restores the default, the topmost translated node). Unknown names are errors listing the model's nodes. `root_motion_node()` names the node in use. |
| `root_motion_delta()` / `root_motion_yaw()` | `vec3` / `float` | This frame's root motion: world-space displacement and yaw change in radians (read them in `on_late_update` and feed your own movement, e.g. a character controller, in manual mode). |
| `set_morph_weight(index: int, weight: float)` / `morph_weight(index: int)` | `float` | Morph-target weights of a mesh entity (overridden by clips that animate them). |

Events fire exactly once per crossing, in playback order, even when a long
frame skips over several markers or loops; a marker at a frame boundary fires
in one frame only. On each layer the *dominant* clip fires events: the
heaviest playback (the current one on ties), as long as its weight times the
layer weight is at least 0.1. During a crossfade the clip fading out keeps
firing until the incoming one outweighs it, so footsteps are neither lost nor
doubled, and layers with weight 0 are silent. Unknown clips, layers outside
0–7 and non-finite numbers are errors that name the problem (unknown clips
list the available ones).

### Montages

A montage plays one clip once on a named **slot** over whatever the layers or
the animation graph play, with a blend in and a blend out (Unreal's montages):
an attack, a hit reaction or a door-opening gesture that interrupts the
locomotion and hands back to it, without a state for it in every graph. Every
animator has the full-body slot `"Default"` (also `""`); an animation graph
adds named slots with bone masks (`slots: [(name: "UpperBody", mask:
["Spine"])]`, see [animation.md](animation.md#montages)), and scripts can add
or reshape them with `define_montage_slot`. Slots sit above every layer and
override them (only below their mask's bones). The weight rises from the
slot's current weight to 1 over the blend in and falls to 0 over the last
`blend_out` seconds of the clip (smoothstep curves on the animator's time), so
the slot lets go exactly when the clip ends. A montage started on a busy slot
crossfades from the old clip within the slot, and the old one ends
interrupted. The clip's event markers fire `on_animation_event` as on any
layer, and `on_montage_ended(clip, slot, interrupted)` follows the end.
Slots take part in **root motion**: a lunge on the full-body slot moves the
character by the slot's weight, and the base layer's motion returns as it
blends out.

```
fn attack() {
    self.play_montage("Slash", "UpperBody")    // keeps walking below the spine
}

fn on_animation_event(name: str) {
    if name == "hit" { deal_damage() }         // a marker on the "Slash" clip
}

fn on_montage_ended(clip: str, slot: str, interrupted: bool) {
    attacking = false
}
```

| Method | Returns | Description |
|--------|---------|-------------|
| `play_montage(clip: str, slot: str)` | `float` | Play `clip` once on `slot` with a 0.2 s blend in and out. Returns its length in seconds. Unknown slots are errors listing the animator's slots. |
| `play_montage_blend(clip: str, slot: str, blend_in: float, blend_out: float, speed: float)` | `float` | The same with explicit blends (0–60 s; 0 cuts) and speed (non-zero, ±100; negative plays backwards from the end). Returns the length at that speed. |
| `stop_montage(slot: str, blend_out: float)` | | Blend the slot's montage out from its current weight over `blend_out` seconds (0 stops at once); it ends interrupted. Nothing happens on an idle slot. |
| `montage_playing(slot: str)` / `montage_clip(slot: str)` | `bool` / `str` | Whether the slot plays a montage, and its clip (`""` when idle). |
| `montage_time(slot: str)` / `montage_weight(slot: str)` | `float` | The montage's clip time and current weight (0 when idle). |
| `define_montage_slot(name: str, bones: str)` | | Add slot `name` (or change its mask) animating the subtrees of the comma-separated `bones` (`""`: the whole body). At most 8 slots per animator. |

### Blend spaces

A blend space places clips at positions on a line (1D, e.g. walk at speed 1,
run at speed 4) or a plane (2D, e.g. strafing clips around an idle at the
origin) and mixes them by a parameter: in 1D the two neighbours of the
parameter, in 2D the corners of the (Delaunay) triangle containing it with
barycentric weights; a parameter beyond the points is moved to the nearest
point of their outline, so nothing extrapolates. Define one on the animator,
then play it by name like a clip: `play_animation`, `crossfade_animation`
(between clips and blend spaces alike) and `play_animation_layer` accept blend
space names, and layers, masks, root motion and events work as with clips.
Its clips play in step: they share one phase that advances at the rate of
their weighted average length, so feet stay in sync however the weights move.
The heaviest clip fires the events. While a blend space plays, `animation_time`
and `animation_layer_time` are its phase (0–1) and `animation_length()` is 1.
Blend spaces live on the running animator (define them in `on_start`); changing
the animator's model drops them.

| Method | Returns | Description |
|--------|---------|-------------|
| `define_blend_space(name: str, clips: [str], positions: [vec2])` | | Create blend space `name` (or replace it, keeping its parameter) from one position per clip (at most 32, all different). Points on one line make a 1D space. The name must not be a clip's. |
| `set_blend_position(name: str, at: vec2)` | | Set the parameter (e.g. the velocity in the character's frame); call it every frame. Starts at (0, 0). |
| `blend_position(name: str)` | `vec2` | The parameter. |
| `blend_weight(name: str, clip: str)` | `float` | The weight the parameter gives `clip` (0 when it is not in the space). |

```spark
fn on_start() {
    self.define_blend_space("strafe",
        ["strafe_left", "strafe_right", "strafe_back", "strafe_front", "idle"],
        [vec2(-1, 0), vec2(1, 0), vec2(0, -1), vec2(0, 1), vec2(0, 0)])
    self.crossfade_animation("strafe", 0.2)
}

fn on_update(dt: float) {
    let v = vec2(input.axis("A", "D"), input.axis("S", "W"))
    self.set_blend_position("strafe", v)
}
```

### Inverse kinematics

The IK components (**Two Bone IK**, **Look At IK**, **Foot IK**; see
[animation.md](animation.md#inverse-kinematics)) sit on a bone and are solved every frame
after the animation, before `on_late_update`. These methods are called on that bone; they
write the components like the inspector does.

| Method | Returns | Description |
|--------|---------|-------------|
| `set_ik_weight(w: float)` / `ik_weight()` | / `float` | Blend between the animated pose (0) and the solved one (1), clamped to 0–1. Sets every IK component on the entity; `ik_weight()` reads the Two Bone, else Look At, else Foot IK. Error without one. |
| `set_ik_target(position: vec3)` | | Reach for (Two Bone IK) or look at (Look At IK) a world position; clears the target entity. Error without either component. |
| `set_ik_target_entity(target: entity)` | | Follow an entity instead (it must exist). |
| `clear_ik_target()` | | No target: the bone keeps its animated pose. |
| `set_ik_pole(pole: entity)` | | The entity the elbow or knee points towards (an unset entity keeps the animation's bend). Two Bone IK only. |
| `is_foot_grounded()` | `bool` | Whether the Foot IK found ground under the foot in the last frame (false before the first). |

```spark
// On the right hand bone: grab the lever while the player is close.
export var lever: entity

fn on_update(dt: float) {
    self.set_ik_target_entity(lever)
    if self.world_position.distance(lever.world_position) < 1.2 {
        self.set_ik_weight(1.0)
    } else {
        self.set_ik_weight(0.0)
    }
}
```

### Sequences

A **Sequence Player** component plays a `.sequence` cinematic (tracks of transform and
property keys, camera cuts, animation clips, sounds and events; see
[sequencer.md](sequencer.md)). These methods are called on the entity that carries it;
each is an error without one.

| Method | Returns | Description |
|--------|---------|-------------|
| `play_sequence()` | | Start or resume; a finished sequence restarts from its start. |
| `pause_sequence()` | | Hold the playhead where it is (the values and the camera stay). |
| `stop_sequence()` | | End playback: its sounds stop, the view goes back to the scene's camera, the next `play_sequence()` starts from the beginning. |
| `seek_sequence(time: float)` | | Move the playhead to `time` seconds (clamped to the sequence) and apply the values there this frame; the events in between do not fire. |
| `set_sequence(path: str)` | | Play another `.sequence` asset (stopped; call `play_sequence()`). |
| `sequence_time()` | `float` | The playhead in seconds. |
| `sequence_duration()` | `float` | The sequence's length in seconds. |
| `is_sequence_playing()` | `bool` | Whether it is playing (false when paused, stopped or finished). |

Event keys call `on_sequence_event(name)` on the player's scripts, and when the key names
a function, that `pub fn` of the track target's scripts runs too.

```spark
// On the entity with the Sequence Player (play_on_start off): another script calls
// start_intro() when the player walks in; controls come back when the intro ends.
var in_cutscene = false

pub fn start_intro() {
    in_cutscene = true
    self.seek_sequence(0.0)
    self.play_sequence()
}

fn on_sequence_event(name: str) {
    if name == "door" {
        print("the door opens")
    }
}

fn on_sequence_finished(sequence: str) {
    in_cutscene = false
}
```

### Animation graphs (state machines)

An animator whose `graph` field names an animation graph (`.animgraph.ron`,
made in the editor's **Animation Graph** panel; see
[animation.md](animation.md)) is driven by that graph: states play clips or
blend spaces, transitions crossfade between them when their conditions on the
graph's *parameters* hold. Scripts only set the parameters; the graph decides
what plays. The animator's `autoplay` is ignored while a graph is set. Blend
states are also registered as blend spaces named after their state, so the
other methods above can address them.

| Method / property | Returns | Description |
|-------------------|---------|-------------|
| `animation_graph` | `str` | The animator's graph path (`""`: none). Setting it starts the new graph from its entry states (`""` stops using one). Paths must end in `.animgraph.ron`. |
| `set_anim_float(name: str, value: float)` | | Set a float parameter (ints accept it too, rounded). Call it every frame for continuous values such as speed. |
| `set_anim_int(name: str, value: int)` | | Set an int parameter (clamped to ±16,777,216). |
| `set_anim_bool(name: str, value: bool)` | | Set a bool parameter. |
| `set_anim_trigger(name: str)` / `reset_anim_trigger(name: str)` | | Set a trigger: it stays set until a transition that tests it fires, which clears it (one jump per press). `reset_anim_trigger` clears it by hand. |
| `anim_float(name: str)` / `anim_int(name: str)` / `anim_bool(name: str)` | `float` / `int` / `bool` | Read a parameter (bools and triggers read as `anim_bool`). |
| `anim_state(layer: int)` | `str` | The current state of a graph layer (`""` when the layer has none). |
| `anim_state_time(layer: int)` | `float` | Loops of the current state's motion played since it was entered (0.5: half way through a clip; 2.0: twice through a looping one). |
| `anim_in_transition(layer: int)` | `bool` | The crossfade into the current state is still running. |
| `play_anim_state(layer: int, state: str, fade: float)` | | Jump to a state now, ignoring the transitions (cut-scenes, respawns); `fade` seconds of crossfade (0 cuts). |

Using a parameter of the wrong type (`set_anim_float` on a trigger), an
unknown parameter or state, or a graph method on an animator without a graph
is an error that names the parameters, states or problem.

```spark
fn on_update(dt: float) {
    let v = self.character_velocity
    self.set_anim_float("speed", vec2(v.x, v.z).length())
    self.set_anim_bool("grounded", self.is_grounded)
    if input.action_pressed("jump") {
        self.set_anim_trigger("jump")
    }
}

fn on_animation_event(name: str) {
    if name == "footstep" {
        audio.play("sounds/step.wav")
    }
}
```

The graph's event markers (*notifies*, edited on the clip timeline of the
graph panel) call `on_animation_event` like the animator's own markers.

The `animator` component also has `unscaled_time` (advance with real time, so
pause-menu animations keep playing while `time.set_scale(0.0)` freezes the
game). Its node bindings are glTF node indices: when a re-exported model's
hierarchy no longer matches (node count or names), the engine log says so and
the animator rebinds by node name where names are unique.

```spark
export var steps: int = 0

fn on_start() {
    self.add_animation_event("walk", "step", 0.4)
    self.crossfade_animation("walk", 0.25)
}

fn on_animation_event(name: str) {
    if name == "step" {
        steps += 1
    }
}

fn on_update(dt: float) {
    if input.key_pressed("Space") and self.animation_clip() == "walk" {
        self.play_animation_layer(1, "wave", false, 0.2)
    }
}
```

## Navigation

A scene gets a navmesh from its `nav_mesh_surface` component (the lowest-id
entity that has one; scenes can have one surface per `agent_type`, see
below): the editor bakes it into a `.navmesh` asset (`nav.bake`
over RPC) and the game loads it at start; without a baked asset it is baked
when play starts if `bake_at_runtime` is set (the default), and the console
says so. Static, non-sensor colliders are baked by default (see
[navigation.md](navigation.md) for the rules, the settings and the area
types). Without a navmesh every query below returns an empty result (an empty
path, `false`, the input point) instead of failing, so check `nav.has_mesh()`
once if a script depends on it.

Points passed to queries are snapped to the mesh within 2 m horizontally and
4 m vertically. All floats must be finite.

| Function | Returns | Description |
|----------|---------|-------------|
| `nav.has_mesh()` | `bool` | A navmesh is loaded. |
| `nav.find_path(from: vec3, to: vec3)` | `[vec3]` | The smoothed path, start and end included (empty when `from` is off the mesh). An unreachable `to` gives a partial path to the closest reachable point. |
| `nav.last_path_partial()` | `bool` | Whether the last `find_path` was partial. |
| `nav.is_reachable(a: vec3, b: vec3)` | `bool` | A complete path exists. |
| `nav.path_length(a: vec3, b: vec3)` | `float` | Length of the complete path, -1 when unreachable. |
| `nav.closest_point(p: vec3)` | `vec3` | The nearest point on the mesh (`p` itself when none is near). |
| `nav.is_on_mesh(p: vec3)` | `bool` | `p` is over the mesh (within 5 cm horizontally, 1 m vertically). |
| `nav.raycast(a: vec3, b: vec3)` | `bool` | Walks the surface from `a` towards `b`; `true` when a wall (the mesh edge) blocks the way. `nav.hit_point()` / `nav.hit_normal()` give where it stopped (`b` when clear) and the wall's normal. |
| `nav.random_point()` | `vec3` | A random point anywhere on the mesh (deterministic sequence per game). |
| `nav.random_point_near(center: vec3, radius: float)` | `vec3` | A random point reachable from `center` within about `radius`. |
| `nav.set_area_cost(area: int, cost: float)` / `nav.area_cost(area: int)` | / `float` | Cost multiplier of an area type (0–31) for every query and agent; agents re-plan. |

The functions above query the default navmesh (the lowest agent type in the
scene). For scenes with a navmesh per agent size (`nav_mesh_surface.agent_type`
and `nav_agent.agent_type`), these query one type's mesh, falling back to the
default navmesh when the type has none, as its agents do:

| Function | Returns | Description |
|----------|---------|-------------|
| `nav.agent_types()` | `[int]` | The agent types with a loaded navmesh, ascending. |
| `nav.has_mesh_for(agent_type: int)` | `bool` | That agent type has its own navmesh. |
| `nav.find_path_for(agent_type: int, from: vec3, to: vec3)` | `[vec3]` | `nav.find_path` on that type's navmesh (sets `nav.last_path_partial()`). |
| `nav.is_reachable_for(agent_type: int, a: vec3, b: vec3)` | `bool` | `nav.is_reachable` on that type's navmesh. |
| `nav.path_length_for(agent_type: int, a: vec3, b: vec3)` | `float` | `nav.path_length` on that type's navmesh. |
| `nav.closest_point_for(agent_type: int, p: vec3)` | `vec3` | `nav.closest_point` on that type's navmesh. |

Agent types are 0 or more; a negative one is an error. Path lengths count the
distance travelled over off-mesh links, so a jump link costs its arc.

Entities with a `nav_agent` component walk on the mesh. `set_destination`
plans a path at the next fixed step and, with `auto_move` (default), the
engine moves the entity along it, steering around other agents and
non-carving obstacles: through its character controller when it has one,
its velocity when it has a dynamic rigid body, and its transform otherwise.
It turns to face its motion at `angular_speed`. Agents re-plan when the
destination or the mesh (carving obstacles, links) changes, and traverse
off-mesh links (`nav_link`) in a straight line, along a jump arc (`kind:
Jump`, rising `jump_height` above the higher end) or instantly for
teleporters. A carving obstacle's new tiles take effect one fixed step after
it moves.
These methods require a live entity with a `nav_agent`:

| Method / property | Returns | Description |
|-------------------|---------|-------------|
| `set_destination(p: vec3)` | `bool` | Walk to `p` (`false` without a navmesh). An unreachable `p` makes the agent walk to the closest reachable point (`is_path_partial()`). |
| `stop_navigation()` | | Stop and forget the destination. |
| `has_path()` / `path_pending()` | `bool` | A path is being followed / the request waits for its search. |
| `remaining_distance()` | `float` | Distance left along the path (0 without one). |
| `nav_velocity()` | `vec3` | The agent's velocity; with `auto_move` off, move the entity with it yourself. |
| `is_path_partial()` | `bool` | The destination is unreachable; the path ends at the closest reachable point. |
| `destination()` | `vec3` | The current destination (the position when there is none). |
| `nav_path()` | `[vec3]` | The remaining path points (empty when idle or arrived). |
| `next_nav_corner()` | `vec3` | The next point the agent walks to. |
| `nav_warp(p: vec3)` | `bool` | Teleport onto the mesh near `p` (re-plans). `false` when no mesh is near. |
| `is_on_nav_link()` | `bool` | The agent is traversing an off-mesh link. |
| `nav_link_kind()` | `str` | The kind of link being traversed: `"straight"`, `"jump"` or `"teleport"` (`""` when not on a link). |
| `nav_link_progress()` | `float` | How far along the link the agent is, 0 to 1 (-1 when not on a link); with the kind, enough to drive a jump animation. |
| `nav_speed` | `float` | Top speed (writes `nav_agent.speed`). |

```spark
var waypoints = [vec3(5, 0, 0), vec3(5, 0, 5), vec3(0, 0, 5)]
var next = 0

fn on_start() {
    if nav.has_mesh() {
        self.set_destination(waypoints[0])
    }
}

fn on_destination_reached() {
    next = (next + 1) % waypoints.len()
    self.set_destination(waypoints[next])
}

fn on_update(dt: float) {
    let path = self.nav_path()
    for i in 1..path.len() {
        debug.line(path[i - 1], path[i], vec3(0, 1, 0))
    }
    if not nav.raycast(self.position, vec3(0, 0, 0)) {
        debug.line(self.position, vec3(0, 0, 0), vec3(1, 1, 0))
    }
}
```

## Splines and paths

A `spline` component is a smooth curve through points placed in the scene
view (select the entity: drag its points, Ctrl+click on the ground to add
one, see [editor-reference.md](editor-reference.md)). Two components move
things along routes without a script:

* `path_follower` moves its entity along the spline of the entity in its
  `path` field at `speed` m/s: `Once` (stops, then calls `on_path_end()`),
  `Loop` or `PingPong` (`Back and forth` in the inspector), optionally
  waiting `wait_at_ends` seconds, easing over `ease_distance` metres near the
  ends, and facing the direction of travel (`upright` keeps it level). An
  entity with a character controller walks the route through the controller
  (it collides, and an animator's speed driver sees it walk); a kinematic
  body placed on a route carries whoever stands on it, like a moving
  platform.
* `nav_patrol` walks a nav agent from waypoint to waypoint, waiting `wait`
  seconds at each: its own `waypoints` list, or the `route` entity's spline
  points or child markers. One waypoint with `Once` is a "Move To". The
  agent calls `on_destination_reached()` at every waypoint.

The `spline` module works in world space and by distance along the curve
(metres), whatever the spacing of the points. Every function takes the
entity with the `spline` component; indices are checked and floats must be
finite.

| Function | Returns | Description |
|----------|---------|-------------|
| `spline.length(path: entity)` | `float` | Length of the curve. |
| `spline.point_at(path: entity, distance: float)` | `vec3` | The point `distance` metres along (wrapped round a closed spline, clamped on an open one). |
| `spline.direction_at(path: entity, distance: float)` | `vec3` | The unit direction of travel there. |
| `spline.closest_distance(path: entity, p: vec3)` | `float` | The distance along the curve of the point nearest to `p`. |
| `spline.point_count(path: entity)` | `int` | Number of points. |
| `spline.get_point(path: entity, i: int)` / `spline.set_point(path: entity, i: int, p: vec3)` | `vec3` / | Read or move point `i`. |
| `spline.add_point(path: entity, p: vec3)` | `int` | Append a smooth point; returns its index. |
| `spline.remove_point(path: entity, i: int)` | | Remove point `i`. |
| `spline.is_closed(path: entity)` / `spline.set_closed(path: entity, closed: bool)` | `bool` / | Whether the last point joins the first. |

| Method / property | Returns | Description |
|-------------------|---------|-------------|
| `add_spline(points: [vec3], closed: bool)` | | Give the entity a spline through `points` (world space), replacing any it had. |
| `follow_path(path: entity)` | | Follow `path`'s spline from the follower's `start_distance` (adds a `path_follower` with default settings when the entity has none). |
| `stop_path()` / `resume_path()` | | Pause / go on (resuming a finished `Once` route goes back the other way). |
| `path_finished()` | `bool` | A `Once` route reached its end. |
| `path_distance` | `float` | Distance along the path (m); writing it jumps there. |
| `path_speed` | `float` | Speed along the path (m/s, not negative). |
| `start_patrol()` / `stop_patrol()` | | Start a `nav_patrol` over from its first waypoint (re-reading its route) / stop where it is. |
| `patrol_index()` | `int` | The waypoint the patrol walks to or waits at. |

```spark
export var track: entity
var laps = 0

fn on_start() {
    self.follow_path(track)
    self.path_speed = 4.0
}

fn on_path_end() {
    laps += 1
    print(f"lap {laps}: {spline.length(track)} m")
}

fn on_update(dt: float) {
    // A marker 2 m ahead of the follower.
    let ahead = spline.point_at(track, self.path_distance + 2.0)
    debug.line(self.position, ahead, vec3(1, 1, 0))
}
```

## Particles

A `particle_emitter` component emits camera-facing particles (fire, smoke,
sparks, dust, magic): a rate per second plus bursts per cycle, from a point,
sphere, cone or box, with lifetime, speed, size, rotation and colour ranges,
gravity, drag and turbulence, size, speed, spin, colour and opacity curves
over each particle's life, an emission-rate curve, an optional texture or
flipbook (or one of the built-in generated textures), additive or alpha blending and world or local
simulation space, collisions with planes and physics colliders, and
sub-emitters fired by births, deaths and impacts. Author emitters in the editor (the inspector previews them
live in edit mode; see [vfx.md](vfx.md)) or with `set_component`; see [renderer.md](renderer.md#particles)
for every field. Emitters with `play_on_start` (the default) start with the
game; the others wait for `play_particles()`. Particles simulate on game time
(time scale 0 freezes them unless the emitter has `unscaled_time`), and
inactive entities neither simulate nor draw. A `seed` makes runs reproducible.

These methods require a live entity with a `particle_emitter`:

| Method / property | Returns | Description |
|-------------------|---------|-------------|
| `play_particles()` | | Start emitting from the beginning of the cycle; live particles stay. Does nothing while the emitter is already playing (safe to call every frame; `stop_particles()` first to restart). A prewarmed looping emitter without live particles starts fully developed. |
| `stop_particles()` | | Stop emitting; live particles finish their lives. |
| `clear_particles()` | | Remove every live particle (emission continues if playing). |
| `burst_particles(count: int)` | `int` | Emit `count` (0–10000) particles at once, even while stopped; returns how many fit under `max_particles`. Birth sub-emitters fire at the end of the frame. |
| `particles_playing()` | `bool` | The emitter is emitting (a non-looping emitter stops after one cycle). |
| `particle_count()` | `int` | Live particles. |
| `particle_rate` | `float` | Particles per second (0–100000; writes `particle_emitter.rate`). |

```spark
fn on_collision(other: entity) {
    // A spark shower where something hits, scaled by the impact.
    let n = self.burst_particles(30)
    if n < 30 {
        print("emitter full")
    }
}

fn on_update(dt: float) {
    // Thrusters: emission follows the throttle.
    if input.key_down("Space") {
        self.particle_rate = 200.0
        self.play_particles() // no effect while already playing
    } else {
        self.stop_particles()
    }
}
```

## Custom material shaders

A material can name a custom shader: one of the built-in presets
(`builtin:ramp`, `builtin:triplanar`, `builtin:vertex_blend`, `builtin:wind`,
`builtin:dissolve`) or a project `.wgsl` file (see
[custom-shaders.md](custom-shaders.md) for writing one). Scripts choose the
shader of an entity's material, animate the parameters the shader declares
with `// @param` lines and swap the textures it declares with `// @texture`
lines. Values are stored on the entity's own material and win
over a material asset's values, so animating one entity never changes the
shared asset. These require a live entity with a `mesh_renderer`:

| Method / property | Returns | Description |
|-------------------|---------|-------------|
| `shader` | `str` | The inline material's shader (`""` = none). Must be `builtin:<name>` of an existing preset or an existing project `.wgsl` path. A material asset's shader wins over it. |
| `set_shader_param(name: str, value: float)` | | Sets a parameter (every component to `value`). The name must be declared by the entity's shader; the value must be finite (clamped to ±1000000). |
| `set_shader_vector(name: str, value: vec3)` | | Sets a vector or colour parameter (`x, y, z`; a fourth component is 1). |
| `shader_param(name: str)` | `float` | The parameter's value (its first component): the entity's own value, else the shader's declared default. |
| `shader_vector(name: str)` | `vec3` | The parameter's first three components. |
| `set_shader_texture(name: str, path: str)` | | Assigns a project texture to one of the shader's `// @texture`s (`""` clears it, so the texture reads its kind's fallback). The name must be declared by the entity's shader and the file must exist. |
| `shader_texture(name: str)` | `str` | The texture assigned on the entity's own material (`""` = none). |

```spark
var t: float = 0.0

fn on_start() {
    self.shader = "builtin:dissolve"
}

fn on_update(dt: float) {
    // Burn away over two seconds, then remove the entity.
    t = t + dt
    self.set_shader_param("amount", t / 2.0)
    self.set_shader_vector("edge_color", vec3(0.3, 0.8, 1.0))
    if t > 2.0 {
        world.destroy(self)
    }
}
```

## `tween`

Easing curves for script-driven motion (UI, doors, cameras). `t` is clamped
to 0–1; every curve starts at 0 and ends at 1 (`back` and `elastic`
overshoot in between).

| Function | Returns | Description |
|----------|---------|-------------|
| `tween.ease(curve: str, t: float)` | `float` | Eased progress. |
| `tween.float(a: float, b: float, t: float, curve: str)` | `float` | `a + (b - a) * ease(t)`. |
| `tween.vec3(a: vec3, b: vec3, t: float, curve: str)` | `vec3` | Eased vector interpolation. |
| `tween.quat(a: quat, b: quat, t: float, curve: str)` | `quat` | Eased shortest-path rotation (extrapolates for overshooting curves). |
| `tween.easings()` | `[str]` | Every curve name. |

Curves: `linear`, `smoothstep`, and `quad`, `cubic`, `quart`, `quint`,
`sine`, `expo`, `circ`, `back`, `elastic`, `bounce`, each as `_in`, `_out`
and `_in_out` (e.g. `quad_out`, `bounce_in_out`).

```spark
var t = 0.0

fn on_update(dt: float) {
    t += dt / 0.8
    self.position = tween.vec3(vec3(0, 0, 0), vec3(0, 3, 0), t, "back_out")
}
```

## `save` and `prefs`

Persistent data. `save.*` edits a working *save game* that is written to a
named slot with `save.commit(slot)` and replaced by `save.load(slot)`;
`prefs.*` edits the player's *preferences* (one set shared by all slots),
written with `prefs.save()` (the player also saves changed preferences when
the game exits). Exported games store both in the per-user data directory
(`%APPDATA%\Ember\<game>`, `~/Library/Application Support/Ember/<game>`,
`~/.local/share/ember/<game>`; the folder name comes from the manifest's
`identifier`, or its `name` — the first export writes the identifier into
the manifest so renaming the game later keeps players' saves); writes are
atomic, so a crash mid-save keeps the previous save, and every commit keeps
the slot's previous version as a backup that `save.load` falls back to
(with a logged warning) if the slot is ever found damaged; the next commit
then keeps that intact backup instead of the damaged file. Damaged
preferences fall back to their backup the same way. In the editor,
play mode uses an in-memory store unless configured otherwise (see
`save.mode` in [rpc.md](rpc.md)).

Both modules have the same typed key/value functions for `int`, `float`,
`bool`, `str`, `vec2` and `vec3`:

| Function | Description |
|----------|-------------|
| `save.set_int(key: str, value: int)` (`set_float`, `set_bool`, `set_str`, `set_vec2`, `set_vec3`) | Store a value. Floats must be finite; strings at most 64 KiB; at most 4096 keys. |
| `save.get_int(key: str, default: int) -> int` (`get_float`, ...) | The value, or `default` if the key is missing or holds another type (a save from an older version of the game; logged once per key). |
| `save.set_ints(key: str, values: [int])` (`set_floats`, `set_bools`, `set_strs`, `set_vec2s`, `set_vec3s`) / `save.get_ints(key: str, default: [int]) -> [int]` (...) | Store or read an array (inventory slots, visited levels, a path); at most 65 536 elements. The array read back is a new array. |
| `save.set_int_map(key: str, values: {str: int})` (`set_float_map`, `set_bool_map`, `set_str_map`, `set_vec2_map`, `set_vec3_map`) / `save.get_int_map(key: str, default: {str: int}) -> {str: int}` (...) | Store or read a map with string keys (item counts, quest states); keys follow the rules of save keys. |
| `save.set_value(key: str, value: T)` / `save.get_value(key: str, default: T) -> T` | Store or read a value of any type without entities: script structs and enums, nested arrays and maps, `quat`. `T` is the type of the argument (an empty `[]` or `{}` needs a typed variable). See *Saving structs* below. |
| `save.has(key: str) -> bool` / `save.type_of(key: str) -> str` | Presence / stored type name (`""` if missing). |
| `save.remove(key: str) -> bool` / `save.keys() -> [str]` / `save.clear()` | |
| `save.commit(slot: str) -> bool` | Write the working save to a slot (waits for the disk). Sets or clears `save.last_error()`. |
| `save.commit_async(slot: str) -> bool` | Snapshot the working save and write it on a background thread; returns at once (`false` only for errors found before writing). Writes happen in order; loads, deletes and synchronous commits wait for queued writes first, and the game waits for them when it exits. |
| `save.is_saving() -> bool` / `save.last_error() -> str` | A background write has not been reported yet (show a "saving" icon; it stays `true` until the frame after the write finished, so once it is `false`, `last_error` already tells the outcome) / the last failed commit (`""` once a later one succeeded). |
| `save.set_meta(key: str, value: str)` / `save.get_meta(key: str, default: str) -> str` / `save.remove_meta(key: str) -> bool` | Metadata stored with the slot for load screens (display name, level, play time): at most 32 entries, keys up to 64 and values up to 1024 bytes. |
| `save.slot_meta(slot: str, key: str, default: str) -> str` / `save.slot_time(slot: str) -> int` / `save.slot_size(slot: str) -> int` / `save.slot_version(slot: str) -> int` | A slot's metadata, commit time (Unix seconds; 0 if missing), file size in bytes and schema version (-1 if missing) without loading it, and without waiting for background writes (a slot being written reports the snapshot being written). Summaries are cached until the slot's file changes, so a load screen may call these and `save.list()` every frame. |
| `save.schema_version() -> int` / `save.set_schema_version(version: int)` (also `prefs.*`) | The game's data-format version stored with the document (0 by default; not negative). |
| `save.load(slot: str) -> bool` | Replace the working save with a slot; `false` if it does not exist or is damaged. |
| `save.exists(slot: str) -> bool` / `save.delete(slot: str) -> bool` / `save.list() -> [str]` | Slot management. `exists` answers from the store: for a slot whose first background commit is still queued it waits for that write (as `load` does), so it is `false` if the write fails. `list` does not wait and includes slots being written. |
| `save.is_committing(slot: str) -> bool` | A background commit of this slot is queued or being written. |
| `prefs.set_*` / `prefs.get_*` / `prefs.has` / `prefs.type_of` / `prefs.remove` / `prefs.keys` / `prefs.clear` | Same as above, on the preferences. |
| `prefs.save() -> bool` / `prefs.reload() -> bool` | Write the preferences / discard unsaved changes. |

`type_of` reports `"list"` and `"map"` for structured values. Saves that
hold them are written in format version 3 (others stay version 2, readable
by older engines).

**Saving structs.** `set_value`/`get_value` (and `prefs.set_value`/
`prefs.get_value`) store whole game-state values. A struct is stored as a
map of field name to value, an array as a list, a map as a map (`int` and
`bool` keys as text: `"3"`, `"true"`), an enum variant without values as
its name (`"Hard"`) and one with values as `{"variant": "Hit", "values":
[...]}`, a `quat` as a list of 4 floats; the editor's Saves Inspector (View → Saves) shows
them as such. Entities cannot be saved (handles change between runs): a
type that contains `entity` is a compile error at the call. Nesting is
limited to 16 levels of lists and maps.

`get_value` converts by the default's type and is lenient with structs so
saves survive game updates: a field missing from the save (added in a
later version) takes the default's value, extra saved fields are ignored,
and a field holding the wrong type takes the default's value too (logged
once per key). Inside arrays and maps, where there is no default value,
the field's declared default applies. Anything else that does not match —
an array element of another type, an enum variant that no longer exists —
returns the whole default (logged once per key).

```spark
struct Item { name: str, count: int = 1 }
enum Difficulty { Easy, Normal, Hard }
struct Progress { level: int, items: [Item], difficulty: Difficulty, best_laps: {int: float} }
var progress = Progress { level: 1, items: [], difficulty: Difficulty.Normal, best_laps: {} }

fn save_game() {
    save.set_value("progress", progress)
    save.commit("slot1")
}

fn load_game() {
    if save.load("slot1") {
        // A struct literal's empty `[]` and `{}` take the field types.
        progress = save.get_value("progress", Progress { level: 1, items: [], difficulty: Difficulty.Normal, best_laps: {} })
    }
}
```

Slot names are 1-64 characters of ASCII letters, digits, `_` and `-` (not a
Windows device name such as `CON`) and case-insensitive (`Slot1` and
`slot1` are the same slot; `save.list()` returns lowercase names);
anything else — `../x`, spaces, dots — is a script error, as are invalid
keys and values. Problems with the player's disk or files (I/O errors, a
truncated or corrupt slot) are not: the call returns `false` and the reason
is logged, so the game can offer a new game instead.

**Migrating old saves.** Bump the schema version when the meaning of saved
data changes, and convert after loading:

```spark
const SAVE_VERSION = 2
fn load_game(slot: str) -> bool {
    if not save.load(slot) { return false }
    if save.schema_version() < 2 and save.type_of("score") == "int" {
        save.set_float("score", float(save.get_int("score", 0)))
    }
    save.set_schema_version(SAVE_VERSION)
    return true
}
```

```spark
fn on_start() {
    if save.load("slot1") {
        self.position = save.get_vec3("checkpoint", self.position)
        let visited = save.get_strs("visited", [])
        let items = save.get_int_map("items", {"potion": 1})
        print("visited " + str(visited.len()) + " levels, potions: " + str(items.get("potion", 0)))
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

## Data assets

A *data asset* is a file of values for a script `struct`: item
definitions, enemy stats, wave tables, dialogue lines (Unity's
ScriptableObject, Godot's custom Resource). The struct is the schema,
the file (`.data.ron`) holds one value of it, and designers edit it in
the inspector with a widget per field instead of touching code.

```spark
enum Rarity { Common, Rare, Legendary }
struct Item {
    name: str = "Item"
    damage: int = 1
    cooldown: float = 0.5
    tint: color = vec3(1, 1, 1)
    rarity: Rarity = Rarity.Common
    drop: prefab
}

export var item_file: data = "items/sword.data.ron"
var item: Item

fn on_start() {
    item = data.load<Item>(item_file)
    print(f"{item.name} hits for {item.damage}")
}

// Edited while the game runs: use the new values right away.
fn on_data_changed(path: str) {
    if path == item_file {
        item = data.load<Item>(item_file)
    }
}
```

Create a data asset with **Assets → New → Data Asset…** (pick the struct,
name the file), or `data.create` over RPC. Selecting it shows its fields
in the inspector: numbers, text, check boxes, colour pickers for `color`,
dropdowns for enums, file pickers for asset fields (`prefab`, `texture`,
...), lists and nested structs. A field left at its declared default is
not written to the file, so changing the default in the struct changes
every asset that did not set it.

`data.load<Item>(path)` names the struct, and the result is an ordinary
`Item`. The struct can live in any script: one shared by several scripts
usually has a file of its own (`scripts/items.spk`), which the others
import and name as `data.load<items.Item>(path)`.

| Function | |
|---|---|
| `data.load<T>(path: str) -> T` | The data asset at `path` as a `T`, which must be the struct the file names (else a script error), with no entities or functions in it. Fields the file lacks take their declared defaults; a field holding a value of the wrong type takes its default too, with one warning per file in the console, so a struct can gain, lose or change fields after its data exists. Files are read once and cached. |
| `data.exists(path: str) -> bool` | Whether `path` is a data asset of the game. |
| `data.list(folder: str) -> [str]` | The data assets in `folder` and its subfolders (`""` for all), sorted: load every item of `items/` without listing them in code. |

`export var f: data` is a field that picks a `.data.ron` file (its value
is the path). In the file, values are plain RON: numbers, `"text"`,
`true`, lists `[...]`, maps `{"key": value}`; a `vec3` or `color` is a
list of three numbers, an enum variant its name (`"Rare"`), a variant
with values `{"variant": "Hit", "values": [3]}`, a nested struct a map of
its fields. Data assets ship in exported games; export stops with the
file and the reason when one cannot be read. The `on_data_changed` hook
runs on every script, after the frame's asset changes were applied.

## `steam`

Achievements, stats, leaderboards, rich presence, the overlay, DLC and
cloud saves for games sold on Steam. Declare the game's App ID and its
achievements, stats and leaderboards in **File → Project Settings →
Steam**, and export with a Steam player (see
[shipping.md](shipping.md#steam)).

Every call works everywhere. When the game runs outside Steam (itch.io, the
Steam client not running, a player built without Steam, no App ID), calls
do nothing and return `false`, `0` or `""`; `steam.available()` says which
case it is, for example to hide a leaderboard button. In the editor a
**simulated Steam** answers instead (Project Settings → Steam shows what it
received; RPC `steam.simulated`), and an achievement, stat or leaderboard
the project does not declare is a warning in the console.

| Function | Returns | |
|---|---|---|
| `steam.available()` | `bool` | Steam (or the editor's simulated Steam) is there |
| `steam.is_simulated()` | `bool` | running in the editor's simulated Steam |
| `steam.status()` | `str` | one line for logs: `"steam"`, `"simulated"`, or `"off: <why>"` |
| `steam.user_name()` | `str` | the player's Steam name (`""` when off) |
| `steam.user_id()` | `str` | the player's SteamID64 as text (`""` when off) |
| `steam.app_id()` | `int` | the App ID Steam runs the game as (0 when off) |
| `steam.language()` | `str` | the game language chosen in Steam (`"english"`, `"german"`…; `""` when off) |
| `steam.unlock_achievement(id)` | `bool` | unlocks an achievement (its API name); Steam shows the pop-up |
| `steam.clear_achievement(id)` | `bool` | locks it again (for testing) |
| `steam.is_achievement_unlocked(id)` | `bool` | |
| `steam.set_stat_int(id, value)` / `steam.set_stat_float(id, value)` | `bool` | sets a stat (whole number or decimal, as declared); a non-finite float is an error |
| `steam.get_stat_int(id)` / `steam.get_stat_float(id)` | `int` / `float` | the stat's value (its default when never set; 0 when off) |
| `steam.store_stats()` | `bool` | sends changed stats and achievements to Steam (call at checkpoints, not every frame) |
| `steam.upload_score(board, score)` | `bool` | uploads a score to a leaderboard; Steam keeps the player's best |
| `steam.request_scores(board, count)` | `bool` | asks for the top `count` (1 to 1000) entries |
| `steam.scores_ready(board)` | `bool` | the requested entries arrived |
| `steam.score_names(board)` / `steam.score_values(board)` | `[str]` / `[int]` | the entries, best first |
| `steam.set_rich_presence(key, value)` | `bool` | what friends see, e.g. `("steam_display", "#Level")`; keys up to 64, values up to 256 characters |
| `steam.clear_rich_presence()` | | |
| `steam.open_overlay(page)` | `bool` | `"friends"`, `"community"`, `"players"`, `"settings"`, `"officialgamegroup"`, `"stats"`, `"achievements"` |
| `steam.open_store(app_id)` | `bool` | the overlay's store page (0: this game), e.g. to sell DLC |
| `steam.open_url(url)` | `bool` | an `http(s)` page in the overlay's browser |
| `steam.overlay_active()` | `bool` | the overlay is open (pause the game) |
| `steam.owns_dlc(app_id)` | `bool` | the player owns and installed this DLC (the editor answers "Owned in editor") |
| `steam.cloud_enabled()` | `bool` | saves are mirrored to Steam Cloud (Project Settings → Steam → Cloud saves, and the player allows it) |

**Cloud saves** need no calls: with *Cloud saves* on, every `save.commit`
also writes the slot to Steam Cloud, and `save.load` reads the newer copy.

```spark
fn on_level_complete(level: int, seconds: float) {
    steam.unlock_achievement("ACH_FIRST_LEVEL")
    steam.set_stat_int("LEVELS_DONE", steam.get_stat_int("LEVELS_DONE") + 1)
    steam.store_stats()
    steam.upload_score("Fastest Level 1", int(seconds * 1000.0))
    steam.set_rich_presence("steam_display", "#Playing")
}

fn show_leaderboard() {
    if not steam.available() { return }
    steam.request_scores("Fastest Level 1", 10)
}

fn on_update(dt: float) {
    if steam.scores_ready("Fastest Level 1") {
        let names = steam.score_names("Fastest Level 1")
        let times = steam.score_values("Fastest Level 1")
        for i in 0..names.len() {
            print(names[i] + ": " + str(times[i]))
        }
    }
}
```

## `net` (online multiplayer)

Online games: one player hosts (server and player, id 1), the others join
(ids 2, 3, …). Entities with a **Network Sync** component are shared;
their owner's game simulates them and the others see them, interpolated.
The guide, with the editor's Play with clients and the rules the host
enforces, is [multiplayer.md](multiplayer.md).

Offline every call is safe: `net.is_server()` is true, `net.id()` is 0,
`net.spawn` makes a normal instance, the send functions return `false`, so
one set of scripts runs both single-player and online.

| Function | Returns | |
|---|---|---|
| `net.host(port: int)` | `bool` | Hosts on a UDP port (0: any free port; the usual one is 7777). False when the port is taken or already online; `net.error()` says why. |
| `net.join(address: str)` | `bool` | Joins `"host:port"` (the port defaults to 7777). True when connecting started; `on_connected` or `on_disconnected` follows. False for a malformed or unknown address. |
| `net.leave()` | | Leaves the game; the host leaving ends it for everyone. |
| `net.is_server()` | `bool` | Hosting, or offline (single-player is its own server). |
| `net.is_client()` | `bool` | Joined (or joining) someone else's game. |
| `net.is_online()` | `bool` | Hosting or connected. |
| `net.status()` | `str` | `"offline"`, `"connecting"`, `"connected"` or `"hosting"`. |
| `net.error()` | `str` | Why the last host, join or session failed (`""` when it did not). |
| `net.id()` | `int` | This player's id: 1 hosting, 2 and up as a client, 0 offline or still connecting. |
| `net.peers()` | `[int]` | The other players' ids, ascending (a client's include the host). |
| `net.port()` | `int` | The UDP port being hosted on (0 when not hosting). |
| `net.lan_address()` | `str` | This computer's address on the local network (`"192.168.1.20"`) for others to join; `""` when there is none. |
| `net.ping(player: int)` | `float` | Round-trip time to a player in milliseconds (clients: to the host, `net.ping(1)`). |
| `net.set_max_players(n: int)` | | Most players in a hosted game, the host included (2–64, default 8); more are refused. |
| `net.kick(player: int, reason: str)` | `bool` | Host only: disconnects a player (`on_disconnected(reason)` on their side). False when not hosting or no such player. |
| `net.send(player: int, value)` | `bool` | Sends any savable value to one player, reliably (in order, never lost). Received by `fn on_net_message(from: int, msg: T)` for its type. |
| `net.send_unreliable(player: int, value)` | `bool` | The same without retransmission: may be lost, never delayed by a lost one. |
| `net.broadcast(value)` / `net.broadcast_unreliable(value)` | `bool` | To every other player. |
| `net.rpc(e: entity, function: str, value)` | `bool` | Calls `pub fn function(value: T)` (or `(value: T, from: int)`) of networked entity `e`'s script on every other peer, reliably. |
| `net.rpc_to(player: int, e: entity, function: str, value)` | `bool` | The same on one player's game (`1`: the host). |
| `net.spawn(prefab: str, position: vec3, owner: int)` | `entity` | Host only: an instance of a prefab on every peer (players joining later too), owned by `owner` (1: the host). The prefab's root should have Network Sync. Offline: a normal instance. Error on a client. |
| `net.entity(network_id: int)` | `entity` | The local copy of the networked entity with that `e.network_id` (invalid when there is none). |
| `net.host_steam(players: int)` | `bool` | Hosts over Steam P2P and opens a friends-only lobby for `players` (2–64). False without Steam. |
| `net.join_steam(lobby: str)` | `bool` | Enters a Steam lobby and connects to its owner (`on_connected` or `on_disconnected` follows). |
| `net.lobby()` | `str` | The Steam lobby of this game (`""` when not in one). |
| `net.find_lobbies()` | `[str]` | Lobbies Steam reported (asks again every 2 s; the first call starts the search). |
| `net.invite_friends()` | `bool` | Opens Steam's invite dialog for the hosted lobby. |
| `net.pending_invite()` | `str` | A lobby a friend invited this player to (the game was started from an invite or "Join Game"), `""` when none. |

Entities: `e.network_owner` (read/write by the host), `e.is_network_owner`,
`e.network_id` (see [Properties](#properties-readwrite-unless-noted)).
Hooks: `on_peer_joined`, `on_peer_left`, `on_connected`,
`on_disconnected`, `on_net_message` (see [Lifecycle hooks](#lifecycle-hooks)).

```spark
// A lobby menu's script.
export var host_button: entity
export var join_button: entity
export var address_field: entity

fn on_ui_click(e: entity) {
    if e == host_button and net.host(7777) {
        net.spawn("prefabs/player.prefab.ron", vec3(0, 1, 0), net.id())
    } else if e == join_button {
        net.join(ui.get_text(address_field))
    }
}

fn on_peer_joined(id: int) {
    if net.is_server() {
        net.spawn("prefabs/player.prefab.ron", vec3(float(id) * 2.0, 1, 0), id)
    }
}

fn on_disconnected(reason: str) {
    print(f"left the game: {reason}")
}
```

## `display`

Window settings for settings menus. Requests are validated immediately and
applied by the player after the frame; headless and in the editor they are
only recorded, so menus are testable. `prefs.save_settings()` and
`prefs.apply_settings()` persist and restore the whole settings menu in one
call (see below).

| Function | Returns | Description |
|----------|---------|-------------|
| `display.fullscreen()` / `display.set_fullscreen(mode: str)` | `str` | `"windowed"`, `"borderless"` (desktop resolution) or `"exclusive"` (the monitor's current resolution, or the size set with `display.set_size` in the same frame; falls back to borderless when the monitor has no such mode). |
| `display.size()` / `display.set_size(width: int, height: int)` | `vec2` | Window size (or exclusive video mode) in physical pixels, 320-16384 per side. |
| `display.vsync()` / `display.set_vsync(on: bool)` | `bool` | Synchronize presentation with the display. |
| `display.cursor_visible()` / `display.set_cursor_visible(visible: bool)` | `bool` | Show or hide the OS cursor (a locked cursor is always hidden). |
| `display.resolutions()` | `[vec2]` | Resolutions of the current monitor, largest first (empty without a window). |
| `display.refresh_rates()` | `[int]` | Refresh rates of the current monitor in Hz, highest first (empty without a window). |
| `display.monitors()` | `[str]` | Names of the connected monitors in the system's order (at most 16; empty without a window). |
| `display.monitor()` / `display.set_monitor(index: int)` | `int` | The monitor the window is on (index into `display.monitors()`, -1 without a window). Setting it moves the game there: a windowed game is centered on it (where the platform lets windows place themselves; not on Wayland), fullscreen modes switch to it (exclusive fullscreen picks its video mode from that monitor). An index outside the list is an error. |
| `display.render_scale()` / `display.set_render_scale(scale: float)` | `float` | The fraction of the window's resolution the 3D view renders at, 0.25-2.0 (default 1). Below 1 the scene renders fewer pixels (0.5 shades a quarter) and is upscaled with a Catmull-Rom filter: a cheap way to run on slow GPUs. Above 1 it is supersampled (2.0 averages four pixels into each). The HUD and UI are always drawn at the window's full resolution. Applies to the player's live view, not to screenshots or the editor viewport. |
| `display.max_fps()` / `display.set_max_fps(fps: int)` | `int` | Frame cap while the window is focused: 0 (default, no cap; vsync may still limit) or 10-1000. |
| `display.background_fps()` / `display.set_background_fps(fps: int)` | `int` | Frame cap while the window is unfocused (default 30; 0 = same as focused). While minimized or hidden the player always runs at 10 fps instead of spinning. |
| `prefs.save_settings()` | `bool` | Store the display mode, monitor (by name, so it is found again when monitors are plugged in another order), render scale, window size (not a borderless window's monitor size), vsync, frame caps, every audio bus's volume and the player's input rebinding in the preferences and write them. All or nothing: if one value cannot be stored (a rebinding document over 64 KiB), nothing is stored and it returns `false`. |
| `prefs.apply_settings()` | `int` | Re-apply stored settings (call it in `on_start`); returns how many were applied. Values from a hand-edited or outdated preference file that do not fit (a monitor that is no longer connected) are skipped with a warning. |
| `prefs.forget_settings()` | `int` | Remove the stored settings (keys under `settings.` in the preferences); returns how many. |

```spark
fn on_start() {
    prefs.apply_settings()
}

// Called by the settings menu's "Apply" button.
fn apply_settings(mode: str, fps: int, music: float) {
    display.set_fullscreen(mode)
    display.set_max_fps(fps)
    audio.set_bus_volume("music", music)
    if not prefs.save_settings() { debug.warn("could not save settings") }
}
```

## Testing

Write unit tests next to the code they check, in any game script or
module, as `test "name" { ... }` blocks (language reference §5.12):

```spark
export var coins: int = 0
const COIN_VALUE = 5

fn pick_up() {
    coins += COIN_VALUE
}

test "a coin is worth five" {
    pick_up()
    pick_up()
    assert_eq(coins, 10)
}

test "the player starts on the ground" {
    on_update(0.016)
    assert(self.position.y >= 0.0, f"y is {self.position.y}")
}
```

* `assert_eq(a, b)` and `assert_ne(a, b)` compare two values of one type
  like `==`; a failure shows both (`assert_eq failed: the values differ`,
  then `left:  1` and `right: 2`). Both, and `assert(cond)`, take an
  optional message: `assert_eq(hp, 0, "the spike kills")`.
* Each test runs on its own, in a fresh, empty game: one entity named
  `Test` is `self`, the file's variables start at their initial values
  (exported ones at their defaults), and engine functions act on that game
  (`world.spawn(...)`, `self.position`, physics queries), so nothing one
  test does is seen by the next. Hooks do not run by themselves: call them
  (`on_start()`, `on_update(0.5)`) to drive the code. A test cannot wait;
  `print` output is shown with its result.
* A test fails at the first runtime error, with the message and the line
  (and the call stack when the failure is in a function it called). An
  instruction budget stops a test whose loop never ends.
* Games never contain tests: play mode and exports compile scripts without
  them, so a broken test does not stop the game. The script editor checks
  them as you type.
* Run them from **Play → Run All Tests** (or **Run Tests in This Script**,
  or the ▶ next to a file or a test in **View → Test Runner**), from a
  terminal or CI with `ember-editor test --project <dir>` (optionally a
  script path, a test name and `--filter <text>`; the exit code is non-zero
  when a test fails), or over RPC (`test.list`, `test.run`). Tests run
  against the saved files; scripts in `editor/` and `addons/` (editor
  plugins) are not searched.

## Script templates

**New Script** and **Attach new script…** offer finished, commented scripts
for the parts of a beginner game (the sources are in
`crates/ember-editor/templates/scripts/`; the new script is your own copy,
so read it and change it). **Attach new script…** suggests the template that
fits the entity: its name and tags first ("Enemy", "Checkpoint", "Kill
Zone", "Spike Trap", tagged `coin`…), then its components (a character
controller is a player, a trigger a pickup, a camera follows, a kinematic
body moves back and forth). Attaching a template adds the tags it needs and,
on a physical entity, the body type it needs (a script that moves its entity
makes the body Kinematic, in the same undo step, and the status bar says
so). Create → Gameplay makes the common entities with their template already
attached (`gameplay.create` over RPC).

A script that moves its own entity (`self.position = …`, `self.translate`,
`self.rotate`, …) needs a **Kinematic** body: a Static body is teleported
from frame to frame, so it carries nothing standing on it and pushes nothing.
When the body is Static (or the entity has a solid collider and no body at
all) the inspector shows a warning on the Rigid Body with a **Make it
Kinematic** button, and the console warns once in play mode when a Static
body keeps moving (`physics.static_movers` lists them over RPC). Triggers may
move freely.

| Template | What it does | Put it on | Settings (exported) |
|----------|--------------|-----------|---------------------|
| **Player controller** | WASD / arrows walk, Space jumps; steps, slopes, moving platforms; takes damage (a `float` message), stops at 0 health. Tags its entity `player`. | A Player Character (capsule with a Character Controller). | `speed`, `health`, `invulnerable_time` |
| **Rolling ball** | WASD / arrows roll a physics ball, Space jumps; takes damage. Tags its entity `player`. | A sphere with a Dynamic body. | `speed`, `acceleration`, `brake`, `air_control`, `jump_speed`, `health`, `invulnerable_time` |
| **Follow camera** | Follows the player from behind and above, in front of walls. | The camera. | `target`, `target_tag`, `offset`, `smoothing`, `look_height`, `avoid_walls`, `wall_margin` |
| **Collectible** | A coin or pickup: spins, disappears when the player touches it. Tags its entity `coin`. | A trigger. | `target_tag`, `spin_degrees` |
| **Hazard** | Lava, spikes, lasers: hurts and knocks back the player, again every `repeat_every` seconds while touching. | A trigger or a solid. | `damage`, `target_tag`, `repeat_every`, `knockback` |
| **Moving platform** | Moves back and forth (1.2 m/s on average, easing in and out), pausing 1.5 s at the ends; carries characters. | A Kinematic body with a collider. | `travel`, `speed`, `pause` |
| **Health** | Takes damage messages, flashes, is destroyed at 0. | Enemies, crates, targets. | `health`, `max_health`, `destroy_at_zero` |
| **Timer** | Counts down, shows m:ss, sets `time_up`. | Any entity. | `seconds`, `label`, `running`, `time_up` |
| **Character animation** | Plays idle / walk / run / jump clips from how its parent moves. | The model under the player. | the clip names, `run_speed`, `blend`, `turn_speed` |
| **Rotator** | Spinner: spins around any of its own axes (obstacles, fans, windmills, coins). | Anything; a Kinematic body to push the player. | `axis` (Up, Forward or Side: a dropdown), `speed` (degrees per second), `reverse` |
| **Disappearing platform** | When the player touches it: flashes `flash_color` for `warning_time` seconds (faster and faster), then turns non-solid and see-through (`ghost_alpha`; 0 hides it) for `gone_time` seconds and comes back. `gone` is true meanwhile. **Create → Gameplay → Disappearing Platform** makes one. | A platform with a collider, or a blockout piece (its parts vanish). | `target_tag`, `warning_time`, `gone_time`, `ghost_alpha`, `flash_color`, `gone` |
| **Spinner** | Turns `degrees_per_second` around one of its own axes (`axis`: **Up**, **Side**, **Forward**); with `kills` touching it sends the player back like a kill zone (the respawn message names it), otherwise it pushes and carries. **Create → Gameplay → Spinner** (a kill bar) and **Spinning Platform** make one. | A Kinematic body with colliders (on it or its parts). | `degrees_per_second`, `axis`, `kills`, `target_tag` |
| **Spawn point** | Moves the player onto it at start (not with the editor's Play From Here: the player starts, and respawns, on the chosen spot); respawns it there (without reloading) when it falls below `fall_height`, its `health` drops to 0, or a kill zone asks; gives the health back and keeps it full for `protect_time`. A respawn is seen and heard: the screen flashes `flash_color` for `flash_seconds`, `respawn_message` ("Try again!") fades out and `respawn_sound` plays (**Create → Gameplay → Spawn Point** picks the starter `hurt.wav`); clear them to turn each off. Under the message it says what sent the player back ("Touched Spinner", "Fell off the level", "Out of health: hit by Enemy"): kill zones and spinners set `respawn_cause` to their name, hazards and enemies set `last_hurt_by` whenever they hurt the player (`show_cause` turns the line off). Tags its entity `spawn_point`. | A flat pad. | `target_tag`, `place_at_start`, `spawn_height`, `fall_height`, `respawn_at_zero_health`, `protect_time`, `flash_seconds`, `flash_color`, `respawn_message`, `respawn_sound`, `respawn_position`, `respawn_now`, `respawns`, `respawn_cause`, `last_hurt_by`, `show_cause` |
| **Checkpoint** | When the player touches it, the spawn point's `respawn_position` moves above it (the last one touched wins); lights up and says "Checkpoint!" the first time. | A trigger. | `target_tag`, `spawn_height`, `reached_color`, `reached` |
| **Kill zone** | Sends the player back to the last checkpoint (sets the spawn point's `respawn_now`); without a spawn point, restarts the level. | A trigger (the void under a level) or a solid (a kill brick). | `target_tag` |
| **Jump pad** | Launches the player up (plus `push_forward` along its forward axis) by setting its `velocity`: a walking character and a dynamic body (a rolling ball) alike; `target_height` (m, when > 0) replaces `launch_speed` with the speed that reaches that height; `cooldown` makes one touch one jump. A selected pad shows its throw in the Scene view. **Create → Gameplay → Jump Pad** makes one. | A trigger reaching a little above the pad. | `target_tag`, `launch_speed`, `target_height`, `push_forward`, `sound`, `cooldown` |
| **Goal** | The finish line: touching it wins. With `need_all_coins`, only once no entity tagged `coin_tag` is left ("Collect all the coins first (3 left)"). Tells the Game rules (`won`), or shows "You win!" itself and `restart_key` restarts. Tags its entity `goal`. | A trigger. | `target_tag`, `need_all_coins`, `coin_tag`, `restart_key`, `reached` |
| **Game rules** | Score (`points_per_coin` per collected coin, plus what scripts add), a timer counting up or a `time_limit` counting down, lives (spawn point respawns), win (all coins, unless the level has a Goal; or `won` set) and lose (time up, out of lives, player destroyed; without a spawn point also falling or 0 health); shows them ("Gems 3 / 7" with `collectible_name`, the score in front with `show_score` or when there is nothing to collect) in the UI texts `score_label`, `timer_label`, `message_label` (entity fields: **Create → Gameplay → Game Rules + HUD** connects the texts it makes, so two of them never share a HUD; empty: draws its own), shows the player's health with `show_health` (ticked by **Create → Gameplay → Game Rules + HUD** in a level with an enemy or a hazard), stops the game at the end with `win_text`, `lose_text`, `time_up_text`, `out_of_lives_text` or `fell_off_text` (plus "Press R to play again" with `show_restart_hint`) and restarts on `restart_key`. Tags its entity `game_rules`. | One empty entity (or the HUD canvas). | `target_tag`, `coin_tag`, `points_per_coin`, `score`, `collectible_name`, `show_score`, `win_with_all_coins`, `time_limit`, `show_timer`, `lives`, `fall_height`, `restart_key`, `show_health`, `win_text`, `lose_text`, `time_up_text`, `out_of_lives_text`, `fell_off_text`, `show_restart_hint`, `freeze_on_end`, `score_label`, `timer_label`, `message_label`, `won`, `lost`, `clock` |
| **Title screen** | The start menu: shows its `menu` (a full-screen background with the game's title) and pauses the game behind it (`pause_game`: `time.set_scale(0)`), hiding the `hud` canvas (empty: the one named `HUD`); **Play** hides the menu and starts the game; **Options** swaps the buttons for the `options_panel`, whose `volume_slider` sets the master volume (`audio.set_master_volume`, kept with `prefs.save_settings()` on **Back** and restored by `prefs.apply_settings()` at the next start); **Quit** calls `game.quit()`. Focuses Play for keyboard and gamepad players. It leaves Escape alone, so the exported game's built-in pause menu stays on. A restart of the level (`scene.load`) goes straight into the game (it remembers it was started in the working save) unless `show_on_restart`. `open` is true while the menu shows. **Create → Gameplay → Title Screen** builds the menu and connects every part. | A screen canvas holding the menu (UI events reach the canvas's script). | `pause_game`, `show_on_restart`, `hud`, `menu`, `buttons`, `play_button`, `options_button`, `quit_button`, `options_panel`, `volume_slider`, `back_button`, `open` |
| **Enemy chaser** | Chases the player within `sight_range` (8 m) at `speed` (2.5 m/s; the Player controller walks at 6) with the character motor (around walls along a navmesh path when the scene has one, straight otherwise), faces where it walks, hurts on touch every `hit_cooldown` seconds (2) with a knockback and stands still for `pause_after_hit` (1 s) so the player can get away; waits `start_delay` seconds (3) after the game starts before chasing. `difficulty` (**Easy**, **Normal**, **Hard**) scales those in one go: Easy is 30% slower with 30% less sight, waits 2 s longer and hits half as often; Hard is 40% faster, sees 50% further, waits half as long and hits more often; Normal uses the values as set. Tags its entity `enemy`. | A capsule; it adds a Character Controller. **Create → Gameplay → Enemy** puts it at least 11 m from the player, out of sight. | `difficulty`, `target_tag`, `speed`, `sight_range`, `damage`, `hit_range`, `hit_cooldown`, `pause_after_hit`, `start_delay`, `knockback`, `turn_speed`, `chasing` |
| **Multiplayer** | Hosts or joins an online game: **Host** hosts on `port` and gives the host a character; **Join** (or Enter in the address field) joins the address typed (`host` or `host:port`, default `127.0.0.1`); the host spawns `player_prefab` for every player who joins, owned by them, around `spawn_point` (empty: its own entity), `spacing` apart; **Leave** and losing the host show the menu again; the status line shows the LAN address and the number of players (hosting) or the ping (client). Started online (the editor's Play with clients, `--host`, `--join`) it skips the menu. **Create → Gameplay → Multiplayer** builds the menu, writes the character prefab and connects every part. | A screen canvas holding the menu. | `port`, `max_players`, `player_prefab`, `spawn_point`, `spacing`, `menu`, `host_button`, `join_button`, `leave_button`, `address_field`, `status_label` |
| **Network player** | A character in an online game: only its owner's keyboard moves it (WASD / arrows, Space jumps), the others move as their owners' games say; takes damage like the Player controller. Tags its own player's character `player` at start, so cameras and rules find the local player. Tags its entity `network_player`. | The root of the networked character prefab (a Character Controller capsule with Network Sync). | `speed`, `health` |
| **Enemy patrol** | A state machine (`enum State { Patrol, Chase, Return }` and `match`): walks the stops of its `route` (the route entity's children, in order; without one, back and forth along its X axis), chases a player within `sight_range`, gives up beyond `lose_range` and goes back. Hurts like the chaser. Tags its entity `enemy`. | A capsule. | `route`, `patrol_distance`, `walk_speed`, `chase_speed`, `wait_time`, `sight_range`, `lose_range`, `target_tag`, `damage`, `hit_range`, `hit_cooldown`, `knockback`, `turn_speed`, `state_name` |
| **Timed attack** | An attack on a rhythm, written as one coroutine with `wait` (see [A gameplay example: attack and cooldown](#a-gameplay-example-attack-and-cooldown)): when the player comes within `reach` it winds up for `wind_up` seconds (glows `warning_glow` and swells: the warning), strikes once (damage and knockback, only if the player is still in reach, so it can be dodged) and rests for `cooldown` seconds. A crusher, a slam trap, an enemy's swing. | Anything; with a mesh it glows. | `target_tag`, `reach`, `wind_up`, `damage`, `knockback`, `cooldown`, `warning_glow`, `attacking`, `strikes`, `hits` |
| **Door** | Opens smoothly (slides up by its height, or swings on its left edge) when the player walks into it once the entity named `key` is gone (picked up), saying "Locked: find the Key" before; or while its `switch` is pressed. Can close again. | A scaled cube with a Kinematic body. | `key`, `switch`, `target_tag`, `swing`, `swing_degrees`, `slide_height`, `open_time`, `stay_open`, `close_after`, `open` |
| **Switch** | A button or pressure plate: `pressed` while the player stands on it, or flipped on every step with `toggle`; sinks and changes colour. | A flat cube (trigger or solid). | `target_tag`, `toggle`, `pressed`, `sink`, `pressed_color` |

**How they work together.** Templates find each other by tags and talk
through exported fields, which you can watch in the inspector while the game
runs and use from your own scripts. The Door (`opened`, `closed`), Switch
(`turned_on`, `turned_off`) and Health (`damaged`, `died`) templates also
have signals for the inspector's Events section (a Switch's `turned_on` to
a Door's `open_door`, say):

* The player is whatever is tagged `player` (`target_tag`). Damage is a
  plain `float` message: hazards and enemies do `player.send(1.0)`, and the
  Player controller, Rolling ball and Health templates take it in
  `fn on_message(damage: float)`.
* A Checkpoint does `spawn.set_vec3("respawn_position", …)` on the entity
  tagged `spawn_point`; a Kill zone does `spawn.set_bool("respawn_now",
  true)`; Game rules read `spawn.get_int("respawns")` for lives.
* A Goal does `rules.set_bool("won", true)` on the entity tagged
  `game_rules`; scripts add points with `rules.set_int("score",
  rules.get_int("score") + 10)`.
* Coins are entities tagged `coin`; Game rules count the ones that are gone,
  a Goal waits for none to be left. (Attaching the Collectible template to an
  entity named like a key, such as "Key" or "Red Key", does not tag it `coin`;
  remove the tag from any other pickup that should not count.)
* A Door reads `switch.get_bool("pressed")`.

When a partner is missing, a template does not fail: it falls back (a kill
zone without a spawn point restarts the level, a goal without game rules
shows "You win!" itself, a door whose key does not exist opens on touch) and
says once in the console what to add.

## `scene`, `game`, `debug`

* `scene.load(path: str)` — switch scenes at the end of the frame. The
  switch is atomic: if the file is missing or invalid the current scene keeps
  running and the error is logged. Every script that goes away gets
  `on_destroy` once; entities marked `persistent` survive (see below).
  In the editor's play mode, loading the scene being played
  (`scene.load(scene.current())`, a restart) loads it as it was when Play
  was pressed, unsaved edits included, not the file on disk.
* `game.quit()` — request exit (the player closes; the editor stops play).
* `game.play_from_here() -> bool` — true while the editor runs the game with
  **Play From Here** (right-click in the Scene view, or Ctrl+Shift+F5): the player was
  put on a chosen spot before `on_start`. Scripts that place the player at
  the start or show a title screen or intro skip that when it is true (the
  Spawn point and Title screen templates do). The engine also puts the
  player back on the spot when an `on_start` moved it anyway. A restart
  (`scene.load(scene.current())`, R in the templates) starts on the spot
  again and keeps it true, unless **Preferences → Restart at Play From Here
  spot** is off (then a restart starts normally). False in exported games
  and after the game loads another scene.
* `debug.line(a: vec3, b: vec3, color: vec3)` — draw a line this frame.
* `debug.warn(message: str)` — log a warning. (`print(...)` logs info.)

### Scene management

| Function | Returns | Description |
|----------|---------|-------------|
| `scene.load_async(path: str)` | | Start loading a scene in the background (reading, parsing, prefab expansion, and decoding its textures, models and sounds on a worker thread). The running scene continues; it is replaced at the end of the frame in which loading completes (a host with a renderer first uploads the decoded assets, a few megabytes per frame). The scene's environment HDRI is decoded on the worker too. Errors: the file does not exist. A load already in flight for another scene is cancelled and replaced (the latest request wins); requesting the scene that is already loading keeps that load. A load that fails later is logged and the current scene keeps running. A `scene.load` cancels it. |
| `scene.cancel_load()` | `bool` | Cancel the asynchronous load in flight: the current scene keeps running and the worker stops at its next checkpoint. Returns `true` if a load was cancelled, `false` if none was in flight. |
| `scene.is_loading()` | `bool` | An asynchronous load is in flight. |
| `scene.progress()` | `float` | Progress of the asynchronous load in 0..1. It never decreases and reaches 1 when no load is in flight; use it for loading bars. |
| `scene.current()` | `str` | Path of the running main scene (empty for scenes built in memory). |
| `scene.load_additive(path: str)` | `int` | Load a scene into the running world next to the current one (its settings are ignored) and return a handle. Its entities get fresh ids; references inside it are remapped, including references into its linked prefab instances, children added under instance members, and entity references held by instance overrides. At most 256 additive scenes at a time. |
| `scene.unload(handle: int)` | | Destroy the entities of an additive scene at the end of the frame (`on_destroy` runs). Unknown handles are an error. |
| `scene.is_loaded(handle: int)` | `bool` | The additive scene is loaded. A main scene change unloads every additive scene. |

**Persistent entities.** `self.persistent = true` keeps the entity and its
children across `scene.load` / `scene.load_async`. Entities of the incoming
scene then get fresh ids above every id used so far (their references are
remapped), so an entity id a persistent script remembered from the old
scene reads as destroyed (`valid()` is false) instead of naming something in
the new scene. A persistent entity whose parent is not persistent becomes a
root at its current world position. `on_destroy` of the scripts that go away
runs *before* the persistent entities are carried over, so a level script
can save its results on a persistent game manager in `on_destroy` and the
manager keeps them.

**A persistent player placed in every level.** Persistence does not merge
entities: if every level file contains the player prefab and the player is
persistent, the second level has two players (the one carried over and the
level's own). Place the player in the first scene only, or let the level's
copy remove itself when a persistent one already exists:

```spark
// On the player prefab's root script (the root is tagged "player").
fn on_start() {
    for other in world.find_all("player") {
        if other.id() != self.id() and other.persistent {
            world.destroy(self)   // a player came with us from the last level
            return
        }
    }
    self.persistent = true
}
```

```spark
// A music manager that plays across levels.
var music = -1
fn on_start() {
    self.persistent = true
    music = audio.play_looped("audio/theme.ogg", 0.6)
}
```

```spark
// A loading screen.
fn on_start() { scene.load_async("scenes/level2.scene.ron") }
fn on_update(dt: float) {
    ui.text("Loading " + str(math.floor(scene.progress() * 100.0)) + "%", vec2(40, 40), 24.0, vec3(1, 1, 1))
}
```

