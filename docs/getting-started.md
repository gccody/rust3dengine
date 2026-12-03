# Getting started: your first game in Ember

This tutorial takes you from nothing to a small game you can play and share:
a ball you roll around a platform to collect coins, with a score on screen,
a way to win, a way to lose and a key to play again. No prior engine
experience is needed. It takes about 30 minutes.

Coming from Roblox, LÖVE or another Lua engine? Keep
[spark/coming-from-lua.md](spark/coming-from-lua.md) open next to this page.

## 1. Create a project

Start the editor without arguments:

```sh
ember-editor            # or: cargo run --release -p ember-editor
```

The **project launcher** opens. Click **New Project**, type a name, choose
where the project folder goes (**Location**), and pick a template:

* **Starter game** — a small finished game (run around an island, jump,
  collect every coin, don't fall off) to learn from. Press **Play** to try
  it right away, then change anything.
* **Empty 3D** — a camera, a sun, a floor and a cube. This tutorial uses it.

Click **Create & Open**. (Command line alternative:
`ember-editor new my_game --name "My Game" --template empty` then
`ember-editor --project my_game`. Without `--template` you get the starter
game, as in the launcher.)

## 2. Find your way around

| Panel | What it is for |
|-------|----------------|
| **Hierarchy** (left) | Every object ("entity") in the scene. Click to select, F2 to rename, drag to put one inside another. |
| **Scene** (centre) | The 3D view. Hold the **right mouse button** and use **W A S D** (Q/E for down/up) to fly. Middle-drag pans, the wheel zooms, **F** frames the selection. |
| **Inspector** (right) | The components of the selected entity: position, mesh, physics, script… Hover any label for an explanation. Click a number to type a new value. |
| **Scene Settings** (right, second tab) | Sky, lighting, post-processing and gravity. |
| **Assets** (bottom) | Your project's files. Double-click to open; drag them into the scene or onto inspector fields. Right-click a file to **Find usages**; sounds have a play button. |
| **Console** (bottom) | Messages from the engine and your scripts (`print`). Click an error to jump to the line. **Collapse** shows an error reported by many entities once, with a count; expand it to see (and select) the entities. |
| **Search** (bottom, opens on demand) | **Ctrl+Shift+F** searches every script; usages of an asset are listed here too. Click a result to jump to it. |

In a script, **Ctrl+F** finds, **Ctrl+H** replaces and **Ctrl+W** closes the
tab; typing `.` after a value lists what that value has (`len` on arrays,
`get` on maps, the fields of your structs, …). In the suggestion list
**Tab** always takes the highlighted entry; **Enter** takes it when you have
typed the start of a longer name (`ret` → `return`) or picked it with the
arrow keys, and is a plain new line when the word is already complete.
Prefer VS Code, Rider or another editor? **File → Preferences → External
script editor** opens scripts there instead (double-click in Assets, console
errors, the inspector's script button).

Every command is in the menus and in the command palette (**Ctrl+K**), which
also finds files, entities and components to add to the selection.
**Help → Keyboard Shortcuts** lists all shortcuts and lets you change them:
click a key to record a new one, **+** adds a second key, and a key that
another command already uses asks before it moves. Presets make the editor
feel like **Unity** (Ctrl+P plays) or **Godot** (F5 plays, F8 stops); each
preset keeps its own changes, so trying another one loses nothing. Your
changes are saved with your preferences and every menu shows the keys you
chose. Ctrl+C, Ctrl+X and Ctrl+V are the system clipboard keys and cannot be
recorded (they run whatever is bound to them, Copy, Cut and Paste by
default); the hierarchy's arrow keys and the script editor's Ctrl+Space and
Ctrl+/ are fixed. The **Help** menu also opens this tutorial and the other guides in a
documentation window inside the editor.

The panel you last clicked owns the keyboard, and an undocked panel is no
different. Scene commands — Select All, Delete, Duplicate, the W/E/R/T
tools, F to frame, H to hide — work while the Scene view or the Hierarchy
has it (or the mouse is over them), so a stray Ctrl+A after clicking next
to an inspector field, or inside a window floating over the scene, cannot
select the whole scene. When
Select All did select everything, the inspector says so in a yellow banner,
because an edit then changes every entity.

## 3. Make the player ball

1. Open the **Create** menu and click **Physics Sphere** (in the *Physics*
   group). A ball appears on the ground in front of the camera, already
   with a **Rigid Body** (it falls and rolls) and a matching sphere
   **Collider** (it bumps into things).
2. In the hierarchy press **F2** and rename it to `Player`.
3. In the inspector, in the header, type `player` into **+ add tag** and press
   Enter. Tags let scripts recognise objects.
4. Press **Play** (or **Ctrl+P** / **F5**, which also work while you type in
   a script). The ball drops onto the floor. Press **Play** again (it shows
   a stop square while playing) or **Shift+F5** to stop — everything goes
   back to how it was.

## 4. Make it move with a script

1. Right-click `Player` in the hierarchy → **Attach new script…**
2. The name is already `player` and the editor suggests the **Player
   controller** template for a moving body; keep it and
   click **Create**. The script opens in its own tab and is attached to the
   ball.
3. Read the script: `export var speed` values show up in the inspector, so
   you can tune them without editing code. `on_fixed_update` runs every
   physics step and sets the ball's velocity from the keyboard.
4. In the inspector, scroll to **Rigid Body** and tick **Lock rotation** so
   the ball slides instead of tumbling (untick it later for a rolling ball).
5. Press **Play**, then **click the Scene view** so the game receives the
   keyboard (that click also reaches the game, so it can press a menu
   button right away). Move with **W A S D**, jump with **Space**. Press
   **Shift+Esc** to give the mouse and keyboard back to the editor.

Change `speed` in the inspector while playing — the change applies
immediately. Edit the script and press **Ctrl+S** while playing: it reloads
without restarting the game.

If you make a mistake in a script, the line turns red with a wavy underline
and the problem is listed below the code. Click it to jump there.

To see what a script does while it runs, click a line number in the script
editor (or press **F9** on a line): a red dot marks a breakpoint. Press
**Play**; when the game reaches that line it stops, the line is highlighted
and the **Debug** panel shows the call stack, the local variables and the
script's variables. Step with **F10** (over), **F11** (into) and
**Shift+F11** (out), continue with **F5**. Add expressions such as `score`
or `items[i]` to the watch list, click a frame of the call stack to look at
its caller, and use **Copy stack** to paste the stack into a bug report.
Tick **Pause on errors** to stop at a script's runtime error instead of
only logging it; errors in the console link to their line.

## 5. Add coins to collect

1. **Create → Cylinder.** Rename it `Coin`. In **Transform**, set
   **Scale** to `0.6`, `0.1`, `0.6` and **Rotation** X to `90` so it stands
   up like a coin.
2. In **Mesh Renderer → Material**, set **Base color** to `#FFC83D` (type
   into the field next to the swatch), **Metallic** to `1` and **Emissive**
   to `#663300` so it glows a little.
3. Click **Add Component**, type `collider` and pick **Collider**. It is
   automatically a cylinder. Tick **Is trigger**: triggers notice touches
   but don't block movement.
4. Type `coin` into **+ add tag** and press Enter. The score in step 6
   counts the entities with this tag.
5. Right-click `Coin` → **Attach new script…**. The editor suggests the
   **Collectible** template for a trigger; keep it and click **Create**.
   It spins the coin and removes it when something tagged `player` touches
   it.
6. Click the **Scene** tab, select the coin and press **Ctrl+D** a few
   times; move each copy with the move gizmo (drag the arrows, or the
   squares to move on a plane; hold **Ctrl** to snap to the step shown in
   the viewport toolbar, which `[` and `]` halve and double). Copies keep
   the tag, the trigger and the script. **Edit → Duplicate Array…**
   (Ctrl+Shift+D) makes several evenly spaced copies in one go.
7. Press **Play** and collect them all. Each pickup prints a message in the
   **Console**.

## 6. Show the score on screen

Game UI (menus, scores, health bars) is made of UI entities under a
**canvas**, laid out for every screen size. See [ui.md](ui.md) for
everything it can do.

1. **Create → Game UI → Text.** This adds a `Canvas` with a `Text` inside
   it. Rename the text to `Score`.
2. Pin it to the top-left corner. In **UI Rect**, open **Anchors, pivot &
   rotation** and set **Anchor min** and **Anchor max** to `0`, `0` (the
   top-left of the screen) and **Pivot** to `0`, `0` (the text's own
   top-left); then set **Position** to `40`, `30` (a margin, in pixels of a
   1920×1080 screen). The anchor grid at the top of **UI Rect** does the
   same in one click: Shift+click its top-left square to set the pivot too.
3. In **UI Text**, set **Align** to `Left`, **Outline width** to `2` (easy
   to read on any background), **Size** to `48` and **Text** to `Coins: 0`.
4. The text appears in the top-left corner of the Scene view, which
   previews the game UI (**View → Game UI** toggles it), and of the game
   when you press **Play**.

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

## 7. Win and lose

The game needs an ending: you win when every coin is collected and lose when
you roll off the floor.

1. Select `Canvas` and click **Create → Game UI → Text** again. Rename the
   new text to `Message`. It stays in the middle of the screen.
2. In **UI Rect**, set **Size** to `1000`, `200` so a long message fits. In
   **UI Text**, set **Outline width** to `3` and **Size** to `72`.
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
    player = world.find("Player")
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
   Play again and roll off the edge of the floor: **You fell off!**

`won` and `lost` are `export var`s, so you can watch them change in the
inspector while the game runs (select `Canvas`). Once the game has ended,
`on_update` returns early and nothing changes any more — until the player
restarts.

## 8. Play again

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
3. Press **Ctrl+S** and **Play**. Win or fall off, press **R**, and the
   game starts over with every coin back.

The finished script:

```spark
// The rules: collect every coin to win, don't fall off the floor.
// Lives on the Canvas and keeps the texts up to date. R restarts.
export var won: bool = false
export var lost: bool = false

var score: entity
var message: entity
var player: entity
var total = 0

fn on_start() {
    score = world.find("Score")
    message = world.find("Message")
    player = world.find("Player")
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
    ui.set_text(message, text + "\nPress R to play again")
    ui.set_visible(message, true)
}
```

The **Starter game** template is the same game, grown a little: an island
with props, a follow camera, bobbing coins and a jump with a ground check.
Create a project from it and read its `scripts/` folder next.

## 9. Save and share

* **Ctrl+S** saves the scene (and, in a script tab, the script). The editor
  asks before closing if you have unsaved changes. The dot after the scene
  name means unsaved changes; undoing back to the saved state clears it.
* If the scene changes on disk while you have unsaved changes (another
  program, a teammate, a version-control update), a banner offers
  **Reload from disk** (Undo brings your version back), **Keep mine** or
  **Compare…**. Saving over a newer file always asks first, and so does
  **Save Scene As…** onto a file that exists. A script tab works the same
  way: saving a script changed elsewhere since you opened it shows **Reload
  from disk** / **Keep my version** in the tab (keeping yours, the next save
  replaces the file).
* Unsaved work (scene, prefab, script tabs) is copied every 30 seconds to
  the project's `.ember/recovery` folder, never over your files. If the
  editor crashes, the next start offers to **Restore** it; **File → Recover
  Unsaved Work…** offers it again later.
* A prefab moved or deleted outside the editor marks its instances with a
  warning icon in the hierarchy; the inspector offers **Relink…** (files
  with the same name are listed first) and **Unpack**.
* **File → Export Game…** builds a standalone game that runs without the
  editor: an executable plus a `.pak` file with your assets (on macOS, one
  `.app` bundle). Choose the **Target** — Windows, macOS or Linux — and an
  output folder, then click **Export**.

Every target needs an `ember-player` built for that system. Editors
downloaded as a package (built with `tools/build_dist.py`) bring players
for Linux and Windows in their `players/` folder, and the dialog finds them
automatically: choose a target and click **Export** — no Rust toolchain
needed. The dialog shows the player it will ship, what kind of build it is
and how big the game will be, or exactly how to get a player on your
computer:

| Target | Player |
|--------|--------|
| Any target the editor package includes | Found in `players/<target>/` next to the editor. |
| The system the editor runs on, from the Ember sources | Found in cargo's target folder (`cargo build --profile dist -p ember-runtime --bin ember-player` builds it). |
| Windows, from Linux or macOS, from the Ember sources | Cross-compiled: `rustup target add x86_64-pc-windows-gnu`, install MinGW-w64 (`sudo apt install gcc-mingw-w64-x86-64`, `brew install mingw-w64`, …), then `cargo build --profile dist -p ember-runtime --bin ember-player --target x86_64-pc-windows-gnu`. The dialog finds the result and can copy the command for you. |
| macOS, from another system | Needs Apple's SDK, so build `ember-player` on a Mac and choose it in the **Player** field. |
| Any target | A prebuilt `ember-player` for that system, chosen in the **Player** field. The editor remembers it per target and refuses a player built for another system. |

**Game size.** A release player (cargo's `dist` profile: whole-program
optimisation, no debug information, stripped) is about 25 MB; a debug build
of the same player is about 233 MB and much slower. Every player records
how it was built, and the dialog (like `ember-editor export` and the
`export.game` RPC) warns before shipping a debug player, says how big it
is and where to get a release one. It also records which engine sources it
was built from: when several players are around, the one built from the
same sources as the editor wins, and a stale one (say, an old
`target/release` build) gets a warning.

When the export is done the dialog shows where the game is, its size and
anything left to do, with **Open Folder** and, for the system the editor
runs on, **Play**. From the command line:
`ember-editor export --project my_game --out dist/my_game --target windows`.

**Escape in your game.** Exported games pause on Escape with a small
Resume / Quit menu, so players can always leave, unless your scripts use
Escape themselves (for example `input.key_pressed("escape")` for your own
pause menu); then Escape is yours. The export result says which it is and
why (for example "left to the game because scripts/pause.spk line 12 calls
`input.key_pressed("escape")`"). Only literal key names are detected: if
your script builds the name at run time, decide yourself by adding
`player: (escape_menu: Off)` (Escape always goes to your scripts) or
`player: (escape_menu: Always)` to `ember.project.ron`. Quitting from the
menu takes two steps (select **Quit game**, then Enter or a click).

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
  permission** (Windows does not record it). Zip the export on Linux, macOS
  or WSL after `chmod +x my-game` (for macOS:
  `chmod +x my-game.app/Contents/MacOS/my-game`), or tell players to run
  that command once.

## Where next

* [spark/coming-from-lua.md](spark/coming-from-lua.md) — Spark for Lua,
  Roblox and LÖVE developers.
* [scripting-api.md](scripting-api.md) — everything scripts can do (physics,
  input, audio, UI, scenes, saves…).
* [ui.md](ui.md) — game UI: menus, buttons, sliders, layouts and HUDs.
* [spark/spec.md](spark/spec.md) — the Spark language reference.
* `projects/` — complete example games (a starter game, Tetris, an arena
  shooter, a racer, an orbital puzzle, a swarm strategy game) to read and
  modify.
