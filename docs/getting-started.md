# Getting started: your first game in Ember

![The Ember editor with the starter game open](images/editor.png)

This page takes you from nothing to a small game you can play and share. No
engine experience is needed. Pick a track:

* **[Your first obby](#your-first-obby)** (15 minutes, no code): an obstacle
  course with platforms, a moving platform, a kill brick, coins, checkpoints
  and a finish line, built from ready-made pieces.
* **The coin game** (steps 1–11 below, about 30 minutes, a little code): a
  character you walk around a platform to collect coins, with a score on
  screen, a lava pit to stay out of, a way to win, ways to lose and a key to
  play again. You write the game's rules yourself, one small script at a
  time.

Rather be shown around inside the editor? **Help → Interactive Tutorial**
points at each menu and button in turn and moves on as soon as you have done
what it asks: make a player, give it a script, play, add a coin. It starts by
itself the first time you open the editor; **Not now** hides it until you
open it again, **Don't show again** turns it off for good.

![The interactive tutorial pointing at the Create menu](images/tour-step.png)

Every key, panel and option of the editor is listed in the
[Editor cheat sheet](editor-reference.md). Coming from Roblox, LÖVE or
another Lua engine? Keep [spark/coming-from-lua.md](spark/coming-from-lua.md)
open next to this page.

## 1. Create a project

1. Start the editor (`ember-editor`, or `cargo run --release -p
   ember-editor` from the Ember sources). The **project launcher** opens.
2. Click **New Project**, type a name and choose where the project folder
   goes (**Location**).
3. Pick a template:
   * **Starter game** — a small finished game (run around an island, jump,
     collect every coin, don't fall off) to learn from. Press **Play** to try
     it right away, then change anything.
   * **Empty 3D** — a camera, a sun, a floor and a cube. This tutorial uses
     it.
4. Click **Create & Open**.

![The New Project page of the launcher](images/new-project.png)

From a terminal: `ember-editor new my_game --name "My Game" --template empty`
then `ember-editor --project my_game` (without `--template` you get the
starter game, as in the launcher).

## 2. Find your way around

| Panel | What it is for |
|-------|----------------|
| **Hierarchy** (left) | Every object ("entity") in the scene. Click to select, F2 to rename, drag one onto another to put it inside. |
| **Scene** (centre) | The 3D view. Hold the **right mouse button** and use **W A S D** to fly; the wheel zooms, **F** frames the selection. |
| **Inspector** (right) | What the selected object is made of: position, mesh, physics, script… Hover any label for an explanation; click a number to type a new value. New to all this? Click **Simple** in its header: advanced settings you have not touched are hidden and some rows get plainer names. |
| **Scene Settings** (right, second tab) | Sky, lighting, post-processing and gravity. |
| **Assets** (bottom) | Your project's files. Double-click to open; drag them into the scene or onto inspector fields. |
| **Starter Content** (bottom) | Free models, materials and sounds to drag into your game (see [Starter Content](#starter-content)). |
| **Console** (bottom) | Messages from the engine and your scripts. Click an error to jump to its line. |

Four things worth knowing from the start:

* **Ctrl+Z** undoes anything, **Ctrl+S** saves.
* **Ctrl+K** opens the command palette: type what you want ("sphere",
  "export", "gravity") instead of hunting through menus. (This guide names
  the default keys; with the Godot, Unity or Unreal keymap preset chosen in
  **Help → Keyboard Shortcuts** the menus show yours, and the palette is
  Ctrl+Shift+P in Godot and Ctrl+P in Unreal.)
* **Play** (the triangle at the top, or **Ctrl+P** / **F5**) runs the game
  inside the editor; press it again (or **Shift+F5**) to stop, and everything
  goes back to how it was.
* The **Help** menu opens this tutorial and the other guides in a window
  inside the editor; **Help → Keyboard Shortcuts** lists (and changes) every
  key, with presets that feel like Unity or Godot.

Layouts, building tools, the script editor's keys, the debugger and more are
in the [Editor cheat sheet](editor-reference.md).

## 3. Make the player

1. Open the **Create** menu and click **Physics → Player Character**. A
   character named `Player` appears on the ground in front of the camera:
   the Starter Content humanoid (copied into `assets/starter/models/`),
   with idle, walk, run, jump and fall animations that play from how it
   moves. It already has everything a walking character needs: a
   **Character Controller** (walks up steps and slopes, sticks to the
   ground going down them, rides moving platforms), a kinematic **Rigid
   Body** and a capsule **Collider** (it bumps into things; the humanoid is
   only its look).
2. Look at the inspector header: the player is tagged `player`. Tags let
   scripts recognise objects (type into **+ add tag** and press Enter to add
   one).
3. Press **Play** (or **Ctrl+P** / **F5**, which also work while you type in
   a script). The player stands on the floor, breathing; it does not move yet. Press
   **Play** again (it shows a stop square while playing) or **Shift+F5** to
   stop — everything goes back to how it was.

![Create → Physics → Player Character](images/create-player.png)

**Rather have a rolling ball?** Use **Create → Physics → Physics Sphere** instead: a
ball with a *Dynamic* **Rigid Body**, moved by physics. In the next step the
editor suggests the **Rolling ball** template, which spins the ball with the
keys, jumps with **Space** and tags the ball `player` when you attach it.
Everything else in this tutorial works the same for the ball: coins, lava
and the game script find the player by its `player` tag, whatever its name.

**Have your own character model?** Drag a glTF or GLB file from **Assets**
onto `Player` in the hierarchy (or onto it in the Scene view). The model
replaces the humanoid as the player's look — standing on the capsule
collider's feet, sized to it — and if the model has
animations, a **Character animation** script plays its idle, walk, run and
jump clips from the controller's speed. See
[Use your own character](#use-your-own-character).

## 4. Make it move with a script

1. Right-click `Player` in the hierarchy → **Attach new script…**
2. The name is already `player` and the editor suggests the **Player
   controller** template for a character; keep it and click **Create**. The
   script opens in its own tab and is attached to the capsule. (New scripts
   go into `scripts/`; the dialog's **Folder** changes that, a name like
   `lib/combat` creates `scripts/lib/combat.spk`, and **New → Script…** in a
   folder's right-click menu in the Assets panel creates it in that folder.)

   ![The New Script dialog suggesting the Player controller](images/attach-script.png)

3. Read the script: `export var speed` and `export var health` show up in
   the inspector, so you can tune them without editing code.
   `on_fixed_update` runs every physics step: it turns the keys into a
   direction and calls `self.walk(...)`, and **Space** calls `self.jump()`.
   The Character Controller does the rest: gravity, steps, slopes and
   jumps.
4. Press **Play**: the game gets the keyboard and mouse at once. Walk with
   **W A S D** (or the arrow keys), jump with **Space**. Press
   **Shift+Esc**, or click any other panel or a script tab, to give the
   mouse and keyboard back to the editor; click the Scene view to hand them
   to the game again (that click only hands the input over, unless it lands
   on one of the game's buttons, which it presses too).

![Playing in the editor](images/play-mode.png)

Change `speed` in the inspector while playing — the change applies
immediately. Edit the script and press **Ctrl+S** while playing: it reloads
without restarting the game.

The inspector's **Character Controller** section tunes how the character
moves: **Step height** (0.3 m: it walks up stairs and kerbs that high),
**Max slope degrees** (45: steeper ramps are walls), **Jump height** and
more. Try **Create → Blockout → Stairs** and **Create → Blockout → Ramp**
and walk up them, or **Create → Blockout → Wall with Door** and walk through
it (the inspector sizes and moves the opening; a sill height above 0 makes it a
window). Its 1.2 m doorway also lets a navigation agent of the default
0.4 m radius through; a narrower door blocks the navmesh (see
[navigation.md](navigation.md)).

If you make a mistake in a script, the code is underlined with a red wavy
line and the problem is listed below the code; click it to jump there. A
misspelt name comes with a fix: click **Change to position** (or whatever
Spark suggests) under the code. To watch a script run line by line, click a
line number to set a breakpoint and press **Play**. The
[cheat sheet](editor-reference.md#debugging-scripts) explains warnings,
breakpoints, stepping and watches.

## 5. Make the camera follow the player

Walk a few steps and the player leaves the screen: the game shows what
`Main Camera` sees, and the camera stays where it is. Make it follow.

1. Right-click `Main Camera` in the hierarchy → **Attach new script…**. The
   editor suggests the **Follow camera** template for a camera; keep it and
   click **Create**.
2. Press **Play** and walk around: the camera follows from
   behind and above, and moves in front of walls that would hide the
   player.

The camera follows the first entity tagged `player`. To follow something
else, drag it from the hierarchy onto the script's **Target** field in the
inspector. **Offset** is where the camera sits relative to the player
(`0`, `4`, `8`: 4 m up and 8 m behind) and **Smoothing** how quickly it
catches up.

## 6. Add coins to collect

1. **Create → 3D Objects → Cylinder.** Rename it `Coin`. In **Transform**, set
   **Scale** to `0.6`, `0.1`, `0.6` and **Rotation** X to `90` so it stands
   up like a coin.
2. In **Mesh Renderer → Material**, set **Base color** to `#FFC83D` (type
   into the field next to the swatch), **Metallic** to `1` and **Emissive**
   to `#663300` so it glows a little.
3. Click **Add Component**, type `collider` and pick **Collider**. It is
   automatically a cylinder. Tick **Is trigger**: triggers notice touches
   but don't block movement.
4. Type `coin` into **+ add tag** and press Enter. The score in step 7
   counts the entities with this tag.
5. Right-click `Coin` → **Attach new script…**. The editor suggests the
   **Collectible** template for a trigger; keep it and click **Create**.
   It spins the coin and removes it when something tagged `player` touches
   it.
6. Click the **Scene** tab, select the coin and press **Ctrl+D** a few
   times; move each copy with the move gizmo (drag the arrows, or the
   squares to move on a plane; moves snap to the step shown in the
   viewport toolbar, which `[` and `]` halve and double, and holding
   **Ctrl** moves freely). Copies keep
   the tag, the trigger and the script. **Edit → Duplicate Array…**
   (Ctrl+Shift+D) makes several evenly spaced copies in one go.
7. Press **Play** and collect them all. Each pickup prints a message in the
   **Console**.

**Shortcut:** **Create → Gameplay → Coin** makes a ready coin (gold disc,
trigger, `coin` tag and Collectible script) in one click. Building one by
hand once shows you what it is made of.

## 7. Show the score on screen

Game UI (menus, scores, health bars) is made of UI entities under a
**canvas**, laid out for every screen size. See [ui.md](ui.md) for
everything it can do.

1. **Create → Game UI → Text.** This adds a `Canvas` with a `Text` inside
   it. Rename the text to `Score`. A new text is empty — the script below
   fills it — so the Scene view shows its name as a faint placeholder,
   `‹Score›`, in the middle of the view (small, whatever the text's size).
   The placeholder is only drawn in the editor; the game shows nothing until
   the script sets the text. **View → Placeholders for empty texts** hides
   them.
2. Pin it to the top-left corner. In **UI Rect**, open **Anchors, pivot &
   rotation** and set **Anchor min** and **Anchor max** to `0`, `0` (the
   top-left of the screen) and **Pivot** to `0`, `0` (the text's own
   top-left); then set **Position** to `40`, `30` (a margin, in pixels of a
   1920×1080 screen). The anchor grid at the top of **UI Rect** does the
   same in one click: Shift+click its top-left square to set the pivot too.
3. In **UI Text**, set **Align** to `Left`, **Outline width** to `2` (easy
   to read on any background) and **Size** to `48`. Leave **Text** empty.
4. `‹Score›` now sits in the top-left corner of the Scene view, where the
   game will show the score. The Scene view previews the game UI while a
   UI element is selected and hides it while you work on the level, so
   menus never cover what you build; the **UI** button in the view's
   toolbar (**UI hidden** / **UI editing** / **UI on**) switches it on for
   good.

**Shortcut:** **Create → Game UI → HUD Text** does steps 1 to 3 in one
click: a big outlined text pinned to the top-left corner (rename it
`Score`).

Now make it count. Right-click `Canvas` → **Attach new script…**, name it
`game`, choose the **Empty** template, click **Create** and replace the
code with:

```spark
// Shows how many coins are collected. Lives on the Canvas.
var score: entity
var total = 0

fn on_start() {
    score = world.find("Score")
    total = world.find_all("coin").len()
}

fn on_update(dt: float) {
    let left = world.find_all("coin").len()
    ui.set_text(score, f"Coins: {total - left} / {total}")
}
```

Press **Ctrl+S**, then **Play**. `world.find` looks an entity up by name,
`world.find_all` returns every entity with a tag, and `f"..."` puts values
into a string. Collect a coin: the score goes up.

## 8. Win and lose

The game needs an ending: you win when every coin is collected and lose when
you walk off the floor.

1. Select `Canvas` and click **Create → Game UI → Text** again. Rename the
   new text to `Message`. Like `Score`, it stays empty: the script writes
   the message.
2. In **UI Rect**, set **Size** to `1000`, `200` so a long message fits,
   and under **Anchors, pivot & rotation** set **Anchor min** and **Anchor
   max** to `0.5`, `0.25`: centred, a quarter of the way down the screen,
   above the player instead of on top of it. In **UI Text**, set **Outline
   width** to `3` and **Size** to `72`.
3. Replace the code of `game.spk` with:

```spark
// The rules: collect every coin to win, don't fall off the floor.
// Lives on the Canvas and keeps the texts up to date.
export var won: bool = false
export var lost: bool = false

var score: entity
var message: entity
var player: entity
var total = 0

fn on_start() {
    score = world.find("Score")
    message = world.find("Message")
    player = world.find_tagged("player")
    total = world.find_all("coin").len()
    ui.set_visible(message, false)
}

fn on_update(dt: float) {
    if won or lost {
        return
    }
    let left = world.find_all("coin").len()
    ui.set_text(score, f"Coins: {total - left} / {total}")
    if left == 0 {
        won = true
        show_message("You win!")
    } else if player.world_position.y < -5.0 {
        lost = true
        show_message("You fell off!")
    }
}

fn show_message(text: str) {
    ui.set_text(message, text)
    ui.set_visible(message, true)
}
```

4. Press **Ctrl+S** and **Play**. Collect every coin: **You win!** appears.
   Play again and walk off the edge of the floor: **You fell off!**

`world.find_tagged("player")` finds the player by its tag, like the coins:
rename the player (or use a ball called `Ball`) and the game still finds
it. `world.find("Score")` looks for the *name* `Score`, so the texts must
be called exactly that; if no entity in your scenes has a name you look up,
the script editor warns with a yellow underline and suggests the closest
name.

`won` and `lost` are `export var`s, so you can watch them change in the
inspector while the game runs (select `Canvas`). Once the game has ended,
`on_update` returns early and nothing changes any more — until the player
restarts.

## 9. Avoid the lava

A game gets interesting when something can go wrong. Add a lava pit that
hurts the player: touch it three times and you lose.

1. Click the **Scene** tab, then **Create → 3D Objects → Cube**. Rename it `Lava`. In
   **Transform**, set **Position** to `4`, `0.05`, `0` and **Scale** to `3`,
   `0.1`, `3`: a flat slab on the floor, a few metres to the right of the
   cube the project started with.
2. In **Mesh Renderer → Material**, set **Base color** to `#FF4A1C` and
   **Emissive** to `#FF3300` so it glows.
3. **Add Component → Collider** (a box that fits the cube) and tick **Is
   trigger**: the player walks into the lava instead of onto it. A trigger
   fires when another collider overlaps it; the slab sticks 9 cm out of the
   floor, so the player touches it as it steps onto the edge. (A slab level
   with the floor would never fire: a walking character floats 2 cm above
   what it stands on. The inspector says so in red under the collider, and
   **Make it reach up** fixes it.)
4. Right-click `Lava` → **Attach new script…**. The editor suggests the
   **Hazard** template; keep it and click **Create**. A hazard sends
   `damage` to whatever tagged `player` touches it, again every
   `repeat_every` seconds while it stays, and throws it back (`knockback`).
   These are `export var`s: tune them on the `Lava` in the inspector. If
   nothing in the scene is tagged `player` (`target_tag`), the inspector
   says so in red, and the console says so (once per hazard) when something
   touches the lava.
5. Press **Play** and walk into the lava. The player is
   thrown back and blinks for a moment (it cannot be hurt again while it
   blinks), and the console shows `ouch! health 2.0`: the Player controller
   from step 4 has `health` 3 and loses one point per hit. At 0 it stops
   moving.

Now make the game notice. `get_float` reads another entity's `export var`,
so the game script can read the player's health, show it next to the coins
and end the game at 0. Replace the code of `game.spk` with:

```spark
// The rules: collect every coin to win; don't fall off the floor or walk
// into the lava. Lives on the Canvas and keeps the texts up to date.
export var won: bool = false
export var lost: bool = false

var score: entity
var message: entity
var player: entity
var total = 0

fn on_start() {
    score = world.find("Score")
    message = world.find("Message")
    player = world.find_tagged("player")
    total = world.find_all("coin").len()
    ui.set_visible(message, false)
}

fn on_update(dt: float) {
    if won or lost {
        return
    }
    let left = world.find_all("coin").len()
    let health = player.get_float("health")
    ui.set_text(score, f"Coins: {total - left} / {total}   Health: {int(health)}")
    if left == 0 {
        won = true
        show_message("You win!")
    } else if player.world_position.y < -5.0 {
        lost = true
        show_message("You fell off!")
    } else if health <= 0.0 {
        lost = true
        show_message("The lava got you!")
    }
}

fn show_message(text: str) {
    ui.set_text(message, text)
    ui.set_visible(message, true)
}
```

Press **Ctrl+S** and **Play**. The score line shows the health; walk into
the lava three times and **The lava got you!** appears.

You don't have to write every rule yourself. **Create → Gameplay** makes
ready-to-play pieces with their script already attached — **Spawn Point**,
**Checkpoint**, **Kill Zone**, **Jump Pad**, **Goal**, **Coin**, **Moving
Platform**, **Disappearing Platform** (flashes, vanishes under the player and
comes back), **Spinner** (a spinning bar that sends the player back; untick
**Kills** to make it only push), **Spinning Platform**, **Enemy**, **Game Rules + HUD** (a score, a timer, win and lose messages
and R to restart), **Title Screen** (the menu the game opens on: Play,
Options with a volume slider, Quit) — and **Create → Game UI → HUD Text** is a big outlined
text already pinned to the top-left corner, like the `Score` you made in
step 7. [Your first obby](#your-first-obby) builds a whole game from them.

![Create → Gameplay](images/create-gameplay.png)

The **Attach new script…** dialog has more templates: **Moving platform**
(the player rides it), **Rotator**, **Door** and **Switch**, **Enemy
patrol** and **Enemy chaser**, **Timer** (a countdown that sets `time_up` at
zero), **Health** (health for enemies and props, destroyed at 0), **Timed
attack** (winds up, strikes, cools down: the example to copy for anything
timed, written with `wait`; see
[attack and cooldown](scripting-api.md#a-gameplay-example-attack-and-cooldown))
and more, each described in [Script templates](scripting-api.md#script-templates).
The dialog suggests the one that fits the object's name and components. A
script that moves its own object needs a **Kinematic** Rigid Body: attaching
a template that does (Moving platform, Rotator, Door…) sets that for you,
and if a Static object is moved by a script anyway, the inspector warns on
its Rigid Body with a **Make it Kinematic** button (and the console says so
once when you press Play).

## 10. Play again

Loading the running scene again resets everything: the player, the coins and
the script state.

1. In `game.spk`, add these lines at the start of `on_update`, before
   `if won or lost`:

```spark
if input.key_pressed("R") {
    // Loading the running scene again restarts the game.
    scene.load(scene.current())
    return
}
```

2. Tell the player about it: in `show_message`, change the first line to
   `ui.set_text(message, text + "\nPress R to play again")` (`\n` starts a
   new line).
3. Press **Ctrl+S** and **Play**. Win or lose, press **R**, and the game
   starts over with every coin back and full health. (In the editor, R
   restarts the scene as it was when you pressed Play, even with unsaved
   changes.)

The finished script:

```spark
// The rules: collect every coin to win; don't fall off the floor or walk
// into the lava. Lives on the Canvas and keeps the texts up to date.
// R restarts.
export var won: bool = false
export var lost: bool = false

var score: entity
var message: entity
var player: entity
var total = 0

fn on_start() {
    score = world.find("Score")
    message = world.find("Message")
    player = world.find_tagged("player")
    total = world.find_all("coin").len()
    ui.set_visible(message, false)
}

fn on_update(dt: float) {
    if input.key_pressed("R") {
        // Loading the running scene again restarts the game.
        scene.load(scene.current())
        return
    }
    if won or lost {
        return
    }
    let left = world.find_all("coin").len()
    let health = player.get_float("health")
    ui.set_text(score, f"Coins: {total - left} / {total}   Health: {int(health)}")
    if left == 0 {
        won = true
        show_message("You win!")
    } else if player.world_position.y < -5.0 {
        lost = true
        show_message("You fell off!")
    } else if health <= 0.0 {
        lost = true
        show_message("The lava got you!")
    }
}

fn show_message(text: str) {
    ui.set_text(message, text + "\nPress R to play again")
    ui.set_visible(message, true)
}
```

The **Starter game** template is the same game, grown a little: an island
with props, a follow camera, bobbing coins and a character that climbs
steps and ramps. Create a project from it and read its `scripts/` folder
next.

## 11. Save and share

* **Ctrl+S** saves what you are working on: the script in a script tab,
  otherwise the scene. **File → Save All** (**Ctrl+Alt+S**) saves both; the
  status bar reminds you when the scene is unsaved while you edit a
  script. The dot after the scene name means unsaved changes; the editor asks before closing
  if there are any. Unsaved work is also copied aside every 30 seconds: if
  the editor crashes, the next start offers to **Restore** it.
* **File → Export Game…** builds a standalone game that runs without the
  editor. Choose the **Target** — Windows, macOS or Linux; the dialog starts
  on the system you are using — and click **Export**. The game goes into a
  folder next to the project (`<project>-build/linux`,
  `<project>-build/windows`, …). The dialog tells you in plain words if
  something is missing, such as the player program for another system.
* To share the game, send your friends one file: **Create .zip** (on the
  dialog's result page) packs the game into `<game>-<system>.zip`. They
  unzip it and start the game. Export again later and the zip is updated
  with it.
* **File → Project Settings** sets the game's name and version, and whether
  Escape opens a small pause menu (Resume / Quit) in the exported game. By
  default it does, unless your scripts use Escape themselves. Its other
  tabs give the game its own **Icon** (a square PNG; you see it at every
  size), a **Splash Screen** (your logo and/or "Made with Ember") and how
  the **Window** opens: windowed or fullscreen, its size, and whether the
  game keeps running in the background.
* To put the game online, upload the zips to a page on
  [itch.io](https://itch.io/game/new), or let the result page upload it
  with itch.io's butler tool. [Shipping a game](shipping.md) walks through
  it, with what Windows shows players for an unsigned game and how to sell
  on Steam.

Where the players for each system come from, how big a game is, native
scripts and the details of Escape are in
[Exporting in detail](editor-reference.md#exporting-in-detail); saving,
recovery and files changed by other programs in
[Saving and recovery](editor-reference.md#saving-and-recovery).

After exporting, the editor's console lists anything left to do before you
share the game:

* **macOS blocks apps from unknown developers.** Exported on a Mac, the
  `.app` is signed ad hoc automatically; players who download it still
  confirm it once (Control-click the app → **Open**, or **System Settings →
  Privacy & Security → Open Anyway**). Exported elsewhere, the app is not
  signed and macOS refuses it outright: sign it on a Mac with
  `codesign --force --deep -s - my-game.app`, or players run
  `xattr -dr com.apple.quarantine my-game.app` and then choose **Open
  Anyway**. Shipping without any warning needs an Apple Developer ID and
  notarization.
* **Exporting on Windows for Linux or macOS loses the "executable"
  permission** in the folder (Windows does not record it). Share the zip
  from **Create .zip** (or `--zip`), which records it; otherwise zip the
  export on Linux, macOS or WSL after `chmod +x my-game` (for macOS:
  `chmod +x my-game.app/Contents/MacOS/my-game`), or tell players to run
  that command once.

## Your first obby

An *obby* (obstacle course) is a row of platforms to jump across, with
things that send you back and a finish line at the end. You can build one
without writing a line of code: every piece comes from **Create →
Gameplay**, with its script already attached. Below, "set **Position** to
`0`, `1`, `-9`" means: select the object and type those three numbers into
**Transform → Position** in the inspector (X is left/right, Y up, and
negative Z goes away from the camera).

![Playing the finished obby](images/obby-play.png)

**The start**

1. Create a project with the **Empty 3D** template (step 1). Select `Floor`
   and press **Delete**, then the same for `Cube`: the course floats in the
   sky, so falling off means something.
2. **Create → Gameplay → Spawn Point** and set its **Position** to `0`, `0`,
   `0`. This blue pad is where the player starts, and where it comes back to
   after falling.
3. Make the player as in steps 3 and 4: **Create → Physics → Player
   Character**, then right-click `Player` → **Attach new script…** →
   **Create** (the suggested **Player controller**). Set its **Position** to
   `0`, `1`, `0`, on the pad.
4. Make the camera follow it as in step 5: right-click `Main Camera` →
   **Attach new script…** → **Create** (the suggested **Follow camera**).

**The course**

5. **Create → Blockout → Platform** twice. Set the first one's **Position**
   to `0`, `-0.25`, `-4` and the second one's to `0`, `0.75`, `-9`: a step
   and a jump up.
6. **Create → Gameplay → Checkpoint**, **Position** `0`, `1`, `-9`, on the
   second platform. Once the player has touched it, falling brings it back
   here instead of to the start.
7. **Create → Gameplay → Moving Platform**, **Position** `0`, `0.75`,
   `-17.5`. It slides 4 m towards the second platform and back, and carries
   the player. Its **Travel**, **Speed** and **Pause** are in the inspector.
8. Two more **Create → Blockout → Platform**, at `0`, `0.75`, `-21.5` and
   at `0`, `0.75`, `-25.5`: one long deck where the moving platform turns
   back.
9. **Create → Gameplay → Kill Zone**, **Position** `0`, `1.15`, `-23.5` and
   **Scale** `4`, `0.3`, `0.6`: a red stripe across the middle of the deck
   that sends the player back to the checkpoint. Walk up to it and jump over.
10. **Create → Gameplay → Goal**, **Position** `0`, `1`, `-26.5`, at the far
    end. Touching it wins.

**Coins and rules**

11. **Create → Gameplay → Coin** four times, at `0`, `1`, `-4`, at `1.2`,
    `2`, `-9`, at `0`, `2.5`, `-15` (over the gap: grab it from the moving
    platform) and at `-1.2`, `2`, `-25.5`.
12. **Create → Gameplay → Game Rules + HUD**. It counts the coins, shows a
    timer, and shows **You win!** at the goal; press **R** to play again.
    Its options (a time limit, a number of lives, the restart key) are in the
    inspector when you select `Game Rules`.
13. **Create → Gameplay → Title Screen**. The game now opens on a menu with
    the project's name, **Play**, **Options** (a volume slider) and
    **Quit**; the level waits behind it until you press Play, and the arrow
    keys, Enter and a gamepad work too. Change the title, the button texts
    and colours by selecting them under `Title Screen` in the Hierarchy.

Press **Play** and run the course: walk off the pad,
jump up to the checkpoint, ride the moving platform, hop the red stripe and
touch the flag. Then make it yours: duplicate platforms with **Ctrl+D**,
spread them further apart, put a **Create → Gameplay → Jump Pad** in front
of a high platform (its **Launch Speed** sets how high it throws you), add
**Create → Gameplay → Enemy**, or give the
platforms colours and models from the [Starter Content](#starter-content).
For a harder course add **Create → Gameplay → Disappearing Platform** and
**Spinner** (its **Degrees Per Second** and **Axis** are in the inspector).

**Why did I go back?** The respawn message says what sent you back
("Touched Spinner", "Fell off the level"). To see every invisible trigger
and kill zone while you play, click the see-through cube on the play
toolbar (**Show collision shapes while playing**, also in the View menu):
solid things are drawn green, triggers blue, and whatever kills or hurts
red.

**See-through or walk-through platforms.** A blockout platform draws and
collides through its part (the `Deck` child). Its inspector has a **Parts**
card with **Solid** (untick it and the player walks through, like Roblox's
CanCollide), **Visible**, **Transparency** and **Colour**, and in a script
`self.solid = false` or `self.alpha = 0.3` on the platform itself works the
same way.
The **Place** strip under the Scene view (**B**) puts platforms, ramps and
stairs where you click, which is quicker than typing positions once you get
going.

**Try a jump without running the whole course.** Right-click a platform in
the Scene view and choose **Play From Here** (or point at it and press
**Ctrl+Shift+F5**): the game starts with the player standing right there, skipping the
title screen, and falling brings you back to that spot until you touch a
checkpoint. Restarting the game (**R**) starts you there again too (turn that
off in **File → Preferences → Restart at Play From Here spot**). Press the stop button (or **Ctrl+P**) to go back to editing, move
the platform, and try again. Select the `Player` or the `Spawn Point` to see
how far and how high the player can jump (the green arc in the Scene view);
select a Jump Pad to see where it throws you.

## Block out a level

Blocking out means building a level from plain shapes first, to try its
sizes and paths before anything is modelled. Ember draws those shapes
straight into the scene, edits them like ProBuilder, and cuts doors with
booleans. Start from any project with a player (step 3, or the **Starter**
template) and a floor.

1. **Draw a room's floor.** Press **Shift+D** over the Scene view (or click
   the pencil in its toolbar; right-click the pencil and pick **Platform**).
   Drag a rectangle on the floor about 8 m by 6 m (the panel at the bottom
   left shows the sizes, snapped to the grid), let go, move the mouse up a
   little and click. Or, while dragging, type `8`, **Tab**, `6`, **Tab**,
   `0.5` and press **Enter** for exact sizes.
2. **Draw the walls.** Right-click the pencil and pick **Wall**, then drag
   along one edge of the platform, let go, pull the height to 3 m and click.
   Draw the other three walls the same way. **Esc** stops drawing.
3. **Cut a doorway.** Pick **Box** in the pencil's menu and draw a box 1.2 m
   wide and 2.3 m high pushed through the middle of a wall. Click the wall,
   **Shift**+click the box (the box is now the active object), and choose
   **Tools → Mesh → Boolean: Subtract Active from First**. The box is gone
   and the wall has a door. **Ctrl+Z** would bring both back.
4. **Add a balcony.** Draw a box 2 m wide, 1 m deep and 3 m high against
   the back wall, select it and press **Ctrl+E** to edit its mesh. Press
   **3** for faces, click the face pointing into the room, then hold
   **Shift** and drag the gizmo arrow that points into the room: the face
   extrudes into a ledge. Click **Done** (or press **Esc**).
5. **Stairs up.** Pick **Stairs** in the pencil's menu and drag from the
   floor towards the balcony: the stairs climb along the drag. Pull their
   height to the ledge's top and click.
6. **Check it from every side.** Press **Alt+Q**: the Scene view shows
   perspective, top, front and side views at once. Click in the top view
   and drag the stairs until they meet the ledge; press **Alt+Q** again to
   go back to one view.
7. **Paint a face.** Edit the floor (**Ctrl+E**, **3**) and drag a material
   from Assets onto one face: only that face changes. The **Mesh editing**
   card in the inspector moves and turns its texture.
8. **Walk it.** Turn on **View → Character collision (playing)** and press
   **Play**. Walk through the door and up the stairs. The player's capsule
   is drawn green while it stands on ground; if it ever gets stuck, the
   view shows on what.

Every drawn shape is solid in the game right away (its collider follows
every edit), and all of it is saved with the scene. The full list of mesh
operations, shortcuts and options is in the
[editor reference](editor-reference.md#level-geometry).

## Set the mood

Open **Scene Settings** (the tab next to the Inspector). **Quick setup** at
the top has what you need most: pick a **Sky** (**Day**, **Sunset**,
**Night**, **Overcast**, **Space** or **Studio**; each sets the sky, the sun
and the exposure in one step, and Ctrl+Z undoes it), drag **Time of day** to
move the sun from sunrise through noon to night, switch **Fog** on, and make
the picture lighter or darker with **Brightness**. The same presets are
buttons in **Sky & Ambient Light**. With the *Physical* sky, the sun's
**Elevation** in the **Sun** section is the time of day: lower it and the sky
turns red and the light orange; below the horizon the stars and the moon come
out and the sun becomes moonlight. **Sky → Sky colour** is the quick
alternative: one colour, and the horizon and ground follow it.

Lights from **Create → Lights** cast shadows, and spot and area lights hang in
front of the camera, aimed at what you are looking at. A model that looks
like shiny plastic gets a **Make matte** button in its material section.

## Starter Content

The **Starter Content** tab (next to **Assets**; **View → Show Starter
Content** or **Assets → New → From Starter Content…** also open it) holds
free models, materials, sounds and music that come with the editor: a
character, a coin, a gem, a heart, a key, a crate, a tree, a rock, spikes and a flag; grid
"prototype" materials for blocking out levels, and textured brick, concrete,
cobblestones, floor tiles, wood planks, grass, brushed steel, gold, fabric and
glowing lava (full PBR: colour, normal, roughness and occlusion maps); jump, pickup, hurt, checkpoint, win and lose
sounds and more; two music loops. They are all CC0, so you can use them in any
game. The materials are projected in world space, so they tile at the same
size on a stretched floor, a wall or a small box without any UVs to set up.

![The Starter Content tab](images/starter-content.png)

* **Drag** a model into the Scene view to place it there, or a material onto
  an object to paint it.
* **Double-click** a tile: a model is placed in front of the camera, a
  material goes onto the selected objects, a sound plays (so does the play
  button on its tile).
* **Add to project** only copies the file.

Some models arrive ready to play, as the piece they picture: the **coin**
and the **gem** as collectibles, the **key** as a pickup named Key, the
**flag** as the Goal and the **spikes** as a hazard that hurts and knocks
the player back. Each has its trigger and script, like the pieces of
**Create → Gameplay**; remove the script in the inspector to keep only the
look. The **character** is what new Player Characters wear; drop it onto
another character to dress it.

Whatever you use is copied into your project, under `assets/starter/`, and
exported with your game; a tile with a check mark is already there. A drag
you drop on nothing copies nothing.

## Use your own character

The Starter Content humanoid is only the player's stand-in. To give it your own look,
import a glTF or GLB character (drag the file into **Assets**, or **File →
Import…**), then drag it from **Assets** onto `Player` — its row in the
hierarchy, or the capsule in the Scene view. In one undo step the editor:

* puts the model under `Player` as its visual child, standing on the
  capsule's feet and scaled to its height (the capsule's collider stays:
  it is what bumps into things), and removes the capsule mesh;
* if the model has animations, adds a **Character animation** script
  (`scripts/character_animation.spk`, written the first time) to the model
  and fills in its clips by name: **Idle clip** (a clip named *idle*,
  *stand* or *breath*, else the first one), **Walk clip** (*walk*), **Run
  clip** (*run*, *sprint* or *jog*), **Jump clip** (*jump*) and **Fall clip**
  (*fall* or *air*).

Press **Play**: standing still plays the idle clip, walking the walk clip,
faster than **Run speed** (4 m/s) the run clip, and jumping or falling the
jump and fall clips, blended over **Blend** seconds. The model turns to face
where it walks. Pick other clips in the inspector (the script's fields on
the model; leave one empty to skip that state). Dropping another model onto
the player (or onto the model it wears) replaces the old one; a model
dropped onto another child of the player, or while the game runs, is
imported as an object of its own. On a player you stretched (a scale of
1, 2, 1, say) the model keeps its proportions.

The script expects the model to face +Z, as glTF models do; if yours faces
another way, turn the model (the child of `Player`) around Y in its
**Transform**: the script keeps that turn underneath its own. On a rolling
ball (a Physics Sphere tagged `player`) the script undoes the ball's spin:
the model keeps its place under the ball, stands upright and turns to face
where the ball rolls, with the walk and run clips following its horizontal
speed.

## Where next

* [Editor cheat sheet](editor-reference.md) — every panel, key and option
  of the editor, building tools, the debugger and exporting in detail.
* [Sound & Effects](sound.md) — sounds, music and particle effects (fire,
  sparkles, smoke) for your game.
* [spark/coming-from-lua.md](spark/coming-from-lua.md) — Spark for Lua,
  Roblox and LÖVE developers.
* [scripting-api.md](scripting-api.md) — everything scripts can do (physics,
  input, audio, UI, scenes, saves…), and every
  [script template](scripting-api.md#script-templates).
* [ui.md](ui.md) — game UI: menus, buttons, sliders, layouts and HUDs.
* [spark/spec.md](spark/spec.md) — the Spark language reference.
* `projects/` — complete example games (a starter game, Tetris, an arena
  shooter, a racer, an orbital puzzle, a swarm strategy game) to read and
  modify.
