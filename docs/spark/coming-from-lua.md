# Spark for Lua developers

A cheat sheet for people who know Lua — from Roblox (Luau), LÖVE, Defold or
plain Lua — and want to write Ember scripts in Spark. Every Spark example on
this page is compiled by the test suite
(`crates/ember-runtime/tests/sandbox.rs`), so it is known to work.

## The big differences

* **Types are checked before the game runs.** Variables keep the type of
  their first value; function parameters are annotated (`fn hit(dmg: int)`).
  Mistakes show up in the editor as you type, not as a crash mid-game.
* **Braces instead of `then`/`do`/`end`**, and `//` comments instead of `--`.
* **Arrays start at 0**, and arrays, maps and structs are separate types
  instead of one "table".
* **There is no `nil`.** Every variable has a value (numbers start at 0,
  strings at `""`, entities at an invalid handle you test with `.valid()`).
* **A script belongs to one entity**, like a Roblox `Script` under a part:
  `self` is that entity (`script.Parent`), top-level `var`s are its own
  state, and the engine calls hook functions such as `on_update`.
* **Closures copy, and there are no metatables.** Lambdas
  (`fn(x: int) => x * 2`) capture the local variables they use *by value*
  (a copy taken when the lambda is created), unlike Lua upvalues, which are
  shared; script variables are shared as usual. Structs with methods
  replace metatable classes. Coroutines and `wait` exist (see below),
  scheduled by the engine.

## Cheat sheet

| Lua | Spark |
|-----|-------|
| `-- comment`, `--[[ block ]]` | `// comment`, `/* block */` |
| `local x = 5` | `var x = 5` (or `let x = 5` if it never changes) |
| `local name = "Ada"` | `let name = "Ada"` (type `str`) |
| `x = nil` | no `nil`: use a default value, `entity.valid()`, `map.has(k)` |
| `if a and not b then ... elseif c then ... else ... end` | `if a and not b { ... } else if c { ... } else { ... }` |
| `a ~= b` | `a != b` |
| `"Hi " .. name` | `"Hi " + name` |
| `"Score: " .. score` | `"Score: " + str(score)` or `f"Score: {score}"` |
| `string.format("%.1f", x)` | `f"{x:.1}"` |
| `tostring(x)`, `tonumber(s)` | `str(x)`, `int(s)` / `float(s)` |
| `#list`, `#text` | `list.len()`, `text.len()` |
| `for i = 1, 10 do ... end` | `for i in 1..11 { ... }` (the end is excluded) |
| `for i = 10, 1, -1 do` | `for i in 10..0 step -1 {` |
| `for i, v in ipairs(list) do` | `for i, v in list {` (`i` starts at 0) |
| `for k, v in pairs(map) do` | `for k, v in map {` (keys in sorted order) |
| `while cond do ... end` | `while cond { ... }` |
| `repeat ... until cond` | `while true { ... if cond { break } }` |
| `function add(a, b) return a + b end` | `fn add(a: int, b: int) -> int { return a + b }` |
| `local list = {}` / `table.insert(list, v)` | `var list: [int] = []` / `list.push(v)` |
| `table.remove(list)` | `list.pop()` |
| `table.sort(list)` | `list.sort()` (`[int]`, `[float]`, `[str]`; no comparator: order other elements through `keys.sorted_indices()`) |
| `local hp = {}` / `hp["bob"] = 10` | `var hp: {str: int} = {}` / `hp["bob"] = 10` |
| `hp.bob or 0` | `hp.get("bob", 0)` |
| `math.floor(x)` | `math.floor(x)` (a `float`; `int(x)` truncates to an `int`) |
| `math.random(1, 6)` | `math.random_range(1, 7)` (the end is excluded) |
| `math.huge`, `math.pi` | `math.infinity()`, `math.pi()` |
| `7 // 2` | `7 / 2` (integer division when both are `int`s) |
| `print(a, b)` | `print(a, b)` (goes to the editor console) |
| `require("util")` | `import "scripts/util.spk"` (then `util.fn_name()`) |
| `error("bad")` / `assert(x, "bad")` | `assert(false, "bad")` / `assert(x, "bad")` |
| busted's `it("adds", function() assert.are.equal(5, add(2, 3)) end)` | `test "adds" { assert_eq(add(2, 3), 5) }` in the script itself (run by the Test Runner or `ember-editor test`) |

### Roblox

| Roblox (Luau) | Ember (Spark) |
|---------------|---------------|
| `script.Parent` | `self` |
| `part.Position = Vector3.new(0, 5, 0)` | `self.position = vec3(0, 5, 0)` |
| `part.CFrame = CFrame.lookAt(a, b)` | `self.position = a` then `self.look_at(b)` |
| `workspace:FindFirstChild("Door")` | `world.find("Door")` |
| `CollectionService:GetTagged("Coin")` | `world.find_all("coin")` |
| `CollectionService:HasTag(part, "Coin")` | `e.has_tag("coin")` |
| `Instance.new("Part")` | `world.spawn_primitive("cube", position)` |
| `part:Clone()` of a model in `ReplicatedStorage` | `world.instantiate("prefabs/enemy.prefab.ron", position)` |
| `part:Destroy()` | `world.destroy(e)` |
| `RunService.Heartbeat:Connect(fn)` | `fn on_update(dt: float)` |
| `RunService.Stepped` (physics) | `fn on_fixed_update(dt: float)` |
| `part.Touched:Connect(fn)` | `fn on_collision(other: entity)` |
| `part.TouchEnded` | `fn on_collision_end(other: entity)` |
| `UserInputService:IsKeyDown(Enum.KeyCode.W)` | `input.key_down("W")` |
| `InputBegan` for a key | `input.key_pressed("Space")` (true for one frame) |
| `part:ApplyImpulse(v)` | `e.apply_impulse(v)` |
| `part.AssemblyLinearVelocity` | `e.velocity` (a physics body, or a player's character: `other.velocity = vec3(0, 14, 0)` is a jump pad) |
| `Humanoid.WalkSpeed` / `Humanoid.JumpPower` | the Player script's `speed` field / `self.set_jump_height(2.0)` |
| `Humanoid:Move(dir)` | `self.walk(dir * speed, dt)` in `on_fixed_update` |
| `Humanoid.Jump = true` | `self.jump()` |
| `task.wait(2)` | `wait(2.0)` in a coroutine (see below) |
| `task.spawn(f, a)` / `task.defer(f, a)` | `start(f, a)` (runs in this frame's coroutine pass, like `task.defer`) |
| `task.cancel(thread)` | `h.stop()` where `h = start(...)` |
| `coroutine.status(co) ~= "dead"` | `h.running()` |
| `task.delay(2, f)` | `start(later)` with `fn later() { wait(2.0); f() }` |
| `event.Event:Wait()` | `wait_signal(h.opened)` |
| `repeat task.wait() until cond` | `wait_until(cond)` |
| `BindableEvent:Fire(data)` | `target.send(value)` / `broadcast(value)`, received by `fn on_message(msg: T)` |
| `TweenService:Create(...)` | `tween.vec3(a, b, t, "quad_out")` and friends |
| `TextLabel.Text = "..."` | `ui.set_text(label, "...")` (see [ui.md](../ui.md)) |
| `game.Players.LocalPlayer` | the entity your player script is on, or `world.find("Player")` |

### LÖVE

| LÖVE | Ember (Spark) |
|------|---------------|
| `love.load()` | `fn on_start()` |
| `love.update(dt)` | `fn on_update(dt: float)` |
| `love.draw()` | nothing to do: entities draw themselves; quick text and shapes with `ui.text`, `ui.rect` from `on_update` |
| `love.keyboard.isDown("space")` | `input.key_down("Space")` |
| `love.keypressed(key)` | `if input.key_pressed("Space") { ... }` in `on_update` |
| `love.mouse.getPosition()` | `input.mouse_position()` |

## Side by side

### Variables and types

```lua
local speed = 5
local name = "Ada"
local alive = true
speed = speed * 1.5   -- now a float, Lua doesn't mind
```

```spark
var speed = 5.0            // a float, so it can hold 7.5
let name = "Ada"           // let: never reassigned
var alive = true
speed = speed * 1.5
var lives: int = 3         // an explicit type
var target: entity         // no initializer: the invalid entity
```

An `int` widens to a `float` automatically (`speed = 2` is fine); the other
way needs `int(x)`, which truncates.

### Strings

```lua
local msg = "HP: " .. hp .. "/" .. max_hp
local loud = string.upper(msg)
if string.find(msg, "HP") then print(#msg) end
```

```spark
let hp = 7
let max_hp = 10
let msg = f"HP: {hp}/{max_hp}"
let loud = msg.to_upper()
if msg.contains("HP") {
    print(msg.len())
}
let parts = "a,b,c".split(",")    // ["a", "b", "c"]
print(parts.join(" + "), 3.14159)
```

### If, loops and functions

```lua
function clamp_health(hp)
  if hp > 100 then
    return 100
  elseif hp < 0 then
    return 0
  end
  return hp
end

for i = 1, 3 do
  print(i)
end
```

```spark
fn clamp_health(hp: int) -> int {
    if hp > 100 {
        return 100
    } else if hp < 0 {
        return 0
    }
    return hp
}

fn on_start() {
    for i in 1..4 {         // 1, 2, 3
        print(i)
    }
    var n = 0
    while n < 3 {
        n += 1              // += -= *= /= work; there is no n++
    }
    print(clamp_health(250))
}
```

Functions can be called before they are declared, and from any other
function in the same script. They are values too: store them in variables
and fields or pass them around, and write anonymous ones as lambdas:

```lua
local function apply(list, f) for i, v in ipairs(list) do list[i] = f(v) end end
apply(scores, function(s) return s * bonus end)
```

```spark
fn apply(list: [int], f: fn(int) -> int) {
    for i, v in list { list[i] = f(v) }
}
fn on_start() {
    let bonus = 2
    let scores = [10, 20, 30]
    apply(scores, fn(s) => s * bonus)    // `bonus` is copied into the lambda
}
```

A lambda's copy of `bonus` does not change when `bonus` does later, and a
lambda cannot assign it (assign a script variable instead).

### Tables as lists

```lua
local scores = {10, 20, 30}
table.insert(scores, 40)
print(scores[1])           -- 10: Lua counts from 1
for i, s in ipairs(scores) do print(i, s) end
```

```spark
var scores = [10, 20, 30]
scores.push(40)
print(scores[0])           // 10: Spark counts from 0
for i, s in scores {
    print(i, s)            // 0 10, 1 20, ...
}
let last = scores.pop()
print(last, scores.len(), scores.contains(20))
var names: [str] = []      // an empty list needs its element type
names.push("Ada")
```

Reading past the end (`scores[10]`) is an error, not `nil`. Lists are shared
like Lua tables: `let b = scores` refers to the same list; `scores.copy()`
makes an independent one.

### Tables as dictionaries

```lua
local ammo = {pistol = 12, rifle = 30}
ammo.shotgun = 8
print(ammo.laser or 0)
for weapon, count in pairs(ammo) do print(weapon, count) end
```

```spark
var ammo = {"pistol": 12, "rifle": 30}
ammo["shotgun"] = 8
print(ammo.get("laser", 0))        // a missing key with a default
if ammo.has("rifle") {
    ammo["rifle"] -= 1
}
for weapon, count in ammo {        // always in sorted key order
    print(weapon, count)
}
ammo.remove("pistol")
```

Keys are `int`, `str`, `bool` or `entity`; all values of one map have the
same type. Sorted iteration keeps games deterministic (the same input always
gives the same result).

### Tables as objects

Lua builds classes from tables and metatables; Spark has structs with
methods.

```lua
local Enemy = {}
Enemy.__index = Enemy
function Enemy.new(hp) return setmetatable({hp = hp, speed = 2}, Enemy) end
function Enemy:damage(n) self.hp = self.hp - n end
function Enemy:alive() return self.hp > 0 end

local e = Enemy.new(50)
e:damage(10)
```

```spark
struct Enemy {
    hp: int = 100
    speed: float = 2.0

    fn alive() -> bool { return this.hp > 0 }
    mut fn damage(n: int) { this.hp -= n }
}

fn on_start() {
    var e = Enemy { hp: 50 }       // fields you leave out keep their defaults
    e.damage(10)                   // `mut fn` may change the struct
    print(e.hp, e.alive())         // 40 true
}
```

Inside methods the struct is `this` (`self` is always the entity). Structs
are copied on assignment: `var b = e; b.hp = 0` leaves `e` alone.

### Enums instead of string states

```lua
local state = "idle"   -- typos like "idel" fail silently
if state == "chase" then ... end
```

```spark
enum State {
    Idle
    Chase(entity)
    Flee(float)
}

var state = State.Idle

fn on_update(dt: float) {
    match state {
        Idle => { }
        Chase(target) => self.look_at(target.world_position)
        Flee(seconds) => {
            if seconds <= dt {
                state = State.Idle
            } else {
                state = State.Flee(seconds - dt)
            }
        }
    }
}
```

`match` must handle every variant (or have a `_ =>` arm), so adding a state
shows you every place that needs updating.

### `nil` checks

```lua
local door = workspace:FindFirstChild("Door")
if door then door:Destroy() end
```

```spark
let door = world.find("Door")
if door.valid() {          // invalid when nothing is called "Door"
    world.destroy(door)
}
```

### `wait()` and timers

`wait` works as in Luau, inside a *coroutine*: a function started with
`start(f)` (Luau's `task.spawn`), or a hook such as `on_start` or
`on_collision` that waits. `on_update` must return every frame, so it
cannot wait: the compiler points at the wait and suggests `start`.

```lua
task.spawn(function()
  while true do
    task.wait(2)
    spawnEnemy()
  end
end)
```

```spark
export var interval: float = 2.0

fn on_start() {
    start(spawn_forever)
}

fn spawn_forever() {
    while true {
        wait(interval)
        world.spawn_primitive("sphere", self.world_position)
    }
}
```

| Luau | Spark |
|------|-------|
| `task.wait(s)` | `wait(s)` (game time; `wait_realtime(s)` ignores the time scale) |
| `task.wait()` / `RunService.Heartbeat:Wait()` | `wait_frames(1)` |
| `task.spawn(f, ...)` | `start(f, ...)` returns a `coroutine` handle |
| `task.spawn(function() ... end)` | `start(fn() { ... })` |
| `task.cancel(t)` | `h.stop()`; `stop_coroutines()` stops them all |
| `signal:Wait()` | `wait_signal(sig)` |

Differences: `start` does not run the function immediately but in the
frame's coroutine pass after `on_update` (like `task.defer`); coroutines
end with their entity or script (no leaked threads); and a lambda
started this way sees copies of the variables around it, taken when it
starts. A plain timer in `on_update` still works and is
the cheapest choice for something that repeats every frame anyway:

```spark
export var interval: float = 2.0
var timer = 0.0

fn on_update(dt: float) {
    timer += dt
    if timer >= interval {
        timer -= interval
        world.spawn_primitive("sphere", self.world_position)
    }
}
```

`time.elapsed()` gives the seconds since the game started, and the
[`tween`](../scripting-api.md#tween) module eases values over time.

### A whole script: a pickup

The same coin in Roblox and in Ember:

```lua
-- Script inside a Part
local part = script.Parent
game:GetService("RunService").Heartbeat:Connect(function(dt)
  part.CFrame = part.CFrame * CFrame.Angles(0, math.rad(90) * dt, 0)
end)
part.Touched:Connect(function(hit)
  if hit.Parent:FindFirstChild("Humanoid") then
    print("picked up " .. part.Name)
    part:Destroy()
  end
end)
```

```spark
// Attached to the coin entity (its collider is a trigger).
export var spin_degrees: float = 90.0

fn on_update(dt: float) {
    self.rotate(quat.from_euler(0, math.radians(spin_degrees) * dt, 0))
}

fn on_collision(other: entity) {
    if other.has_tag("player") {
        print("picked up " + self.name)
        world.destroy(self)
    }
}
```

`export var` makes `spin_degrees` editable in the inspector, like an
attribute. Angles in `quat.from_euler` are radians, as in `CFrame.Angles`.

### Talking to other scripts

Instead of `BindableEvent`s or `_G`, scripts send each other typed messages.

```spark
// On the player: tell the HUD how many coins we have.
var coins = 0

fn on_collision(other: entity) {
    if other.has_tag("coin") {
        coins += 1
        world.find("HUD").send(coins)
    }
}
```

```spark
// On the HUD entity: receives every int sent to it.
fn on_message(coins: int) {
    print(f"coins: {coins}")
}
```

Use an `enum` shared through an `import`ed file when a script receives
several kinds of messages.

## Gotchas

* `1..10` stops at **9**. `for i in 0..list.len()` visits every index.
* `7 / 2` is `3` (both are `int`s); write `7.0 / 2` for `3.5`.
* `"Score: " + 5` does not compile; use `str(5)` or `f"Score: {5}"`.
* Comparisons do not chain: write `a < b and b < c`.
* A line cannot start with an operator or `.` to continue the line above;
  break long expressions after an operator instead.
* `let` makes the *name* constant, not the list it holds: `let a = [1]` can
  still `a.push(2)`.
* Each entity running a script has its own copy of the script's top-level
  `var`s. Share data with messages, or keep it on one "manager" entity.
* A runtime error (index out of range, division by zero) stops that hook
  call and is shown in the console with the line; the game keeps running.

Next: the [getting-started tutorial](../getting-started.md), the
[engine API](../scripting-api.md) and the [language reference](spec.md).
