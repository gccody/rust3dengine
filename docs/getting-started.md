# Getting started: your first game in Ember

This tutorial takes you from nothing to a small game you can play and share:
a character you walk around a platform to collect coins, with a score on
screen, a lava pit to stay out of, a way to win, ways to lose and a key to
play again. No prior engine experience is needed. It takes about 30 minutes.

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
| **Hierarchy** (left) | Every object ("entity") in the scene. Click to select, F2 to rename, drag to put one inside another (hold the drag near the top or bottom edge to scroll). **Create → Folder** and **Entity → Move to New Folder** organise objects in folders that never move them; the lock icon on a row (shown on hover) stops the scene view picking that object and everything under it, handy for floors and walls you build around. Imported models and prefab instances start collapsed. |
| **Scene** (centre) | The 3D view. Hold the **right mouse button** and use **W A S D** (Q/E for down/up) to fly. Middle-drag pans, Shift+middle-drag (or Alt+left-drag, or Alt+middle-drag where the desktop takes Alt+left-drag; **File → Preferences → Orbit modifier** can make it Ctrl+Alt or Shift+Alt instead) orbits, the wheel zooms, **F** frames the selection. A click on part of an imported model, a prefab instance, a blockout piece or a **Ctrl+G** group selects the whole first; click again to select the part (the status bar says so; **File → Preferences → Click selects: Object** selects the part at once, as in Godot). Parts of plain parents and of hierarchy folders are picked directly, and locked objects (the lock icon on a hierarchy row) are never picked. The hierarchy scrolls to what you pick. |
| **Inspector** (right) | The components of the selected entity: position, mesh, physics, script… Hover any label for an explanation. Click a number to type a new value. The link icon in front of **Scale** keeps the proportions (changing one axis scales all three; holding **Ctrl** does the same once). A card you fold stays folded on every object of that kind; rarely used options sit under **Advanced**. |
| **Scene Settings** (right, second tab) | Sky, lighting, post-processing and gravity. |
| **Assets** (bottom) | Your project's files. Double-click to open; drag them into the scene or onto inspector fields. Right-click a file to **Find usages**; sounds have a play button. **Delete** moves a file into the project's trash (`.ember/trash`, emptied after a week): **Undo** puts it back. |
| **Console** (bottom) | Messages from the engine and your scripts (`print`). Click an error to jump to the line and see the whole message in the details pane below the list (hovering shows it too; **Wrap** shows every line in full). **Collapse** shows an error reported by many entities, or the same error at one script line with other values (`index 178`, `index 179`), once with a count; expand it to see (and select) the entities. A script that keeps failing the same way reports it at most every two seconds. |
| **Search** (bottom, opens on demand) | **Ctrl+Shift+F** searches every script; usages of an asset are listed here too. Click a result to jump to it. **Ctrl+Shift+H** (or the ⇄ button) replaces: the results preview every change, untick a file to leave it out, and the whole replacement is one **Undo**. |

The editor window opens maximized with the Hierarchy and the Inspector in
full-height columns, sized for your screen (a 1366×768 laptop included).
Drag any splitter or tab to rearrange the panels: the layout is kept per
project. **View → Layout** switches to the **compact layout** (a bigger
Scene view with every other panel in a column on the right) or back to the
default, and **Save Layout As…** keeps your own arrangement under a name,
listed in that menu in every project (**Delete Layout** removes one).
Double-click any panel's tab, or press **Shift+Space** over
the Scene view, to maximize it; a maximized Scene view floats a small
inspector with the selection's position, rotation, scale and blockout
parameters. While flying, the mouse wheel changes the fly speed, and flying
slows down close to what you look at.

**Building a level.** The **Place** strip under the Scene view (toolbar
button, **B** places again) puts walls, walls with a door or window,
platforms, ramps, stairs and lights where you click. Pieces face away from
you, so stairs and ramps climb away from the camera; **.** (period) turns the
next ones a quarter turn, and turning off **Face camera** on the strip makes
them arrive world-aligned. A new piece goes to the end of the scene (or into
the selected hierarchy folder, where the next pieces you stamp follow it)
with a numbered name (`Wall (2)`), selected, and the Hierarchy scrolls to it;
**F2** names it at once (in the maximized Scene view, right in the floating
inspector). The Hierarchy's right-click **Create child** menu creates under
an object.

Ramps and stairs are set by their **Height** (the rise) and **Length** (the
run), with the pivot on the low edge, so a 1 m ramp placed on a 1 m platform's
edge meets its top. Doors are 2.3 m high and the default player is 1.8 m tall,
so it walks through them and up the default ramps and stairs. Blockout pieces
and plain walls are parametric (sizes in the inspector, not scale) and use a
world-space grid material whose 1 m squares stay square however a piece is
stretched; drag a piece's arrow handles to lengthen it from either end.

While you move pieces, **snap to objects** (the box toolbar button, **Tools →
Toggle Snap to Objects**) pulls the moving piece's faces, edges and centre
onto its neighbours' within a few pixels: a cyan outline shows the contact
("X touching"), and a yellow line measures the gap to the nearest piece
("0.50 m to Platform"). Hold **V** and drag to move a piece by the corner
under the cursor onto another piece's corner (blockout pieces included).
With the **Resize** tool (**T**), drag a face to move just that side, or
**Shift+drag** a face to extrude a new block from it; after either, type an
exact size in the field at the bottom left and press **Enter**.

**Tools → Scatter Props** (or the brush on the Place strip) paints prefabs
onto surfaces: tick the prefabs, set the radius, density, size range, random
rotation and alignment to the surface, and drag; **Shift+drag** erases.
Each stroke is one **Undo**, and the props go into a "Scatter: …" folder.
A **prefab variant** (right-click a prefab in Assets → **Create variant**,
or **Variant…** on a prefab instance in the inspector) is a new prefab that
inherits everything from its base: change the variant freely, and later
edits of the base still reach it and its instances.

**Alt+drag** a move, rotate or scale gizmo handle to duplicate the selection
and drag the copies (Shift+drag does the same with the move tool). For exact moves press
**G** (grab), **Shift+E** (rotate) or **Shift+R** (scale) over the Scene
view, then **X**, **Y** or **Z** to lock an axis (twice for the object's own
axis), type a number such as `2` or `-90`, and **Enter** (or a click) to
confirm; **Escape** or a right-click cancels. Hold **Ctrl** to toggle
snapping. Scaling never goes below 0.01, and a world-axis lock scales the
object along that world axis even when it is turned. In a text field these
Shift keys just type capitals. These keys can be changed like every other. **Edit → Arrange**
lines up, distributes (also along Y), snaps pivots to the grid and sets
objects' bottoms down on the surface below. **File → Preferences → Handle
size** makes the gizmo and the blockout handles bigger. To try a jump you
just built, right-click the spot in the Scene view and choose **Play from
here** (or press **Ctrl+Shift+F5** with the mouse over it): the player
starts there. **Play → Editor camera follows the player** keeps the Scene
view on the player while you play.

In a script, **Ctrl+F** finds, **Ctrl+H** replaces and **Ctrl+W** closes the
tab; typing `.` after a value lists what that value has (`len` on arrays,
`get` on maps, the fields of your structs, …). In the suggestion list
**Tab** always takes the highlighted entry; **Enter** takes it when you have
typed the start of a longer name (`ret` → `return`) or picked it with the
arrow keys, and is a plain new line when the word is already complete.
A new line starts at the indentation of the one above (one step further
after `{`); if you type your own indentation there (spaces or Tab) it
replaces that, so code typed from this tutorial keeps its shape, and a `}`
on such a line moves back a step. Pasted code keeps its indentation, moved
as a block to where you paste it. **Tab** and **Shift+Tab** indent or
outdent the selected lines. Code blocks in the documentation window have a
**Copy** button, and Spark examples a **New script** button that puts the
example in a new script and opens it.
Prefer VS Code, Rider or another editor? **File → Preferences → External
script editor** opens scripts there instead (double-click in Assets, console
errors, the inspector's script button). Editors installed on your computer
(VS Code, Zed, Sublime Text, Kate, Neovim in a terminal, …) are listed first.
When that editor saves a script, Ember checks it and reports the result in
the console; a tab of the same script with unsaved edits here asks which
version to keep.

Every command is in the menus and in the command palette (**Ctrl+K**), which
also finds files, entities and components to add to the selection. It knows
the names other engines use: "profiler" or "fps" finds the statistics
overlay, "outliner" the hierarchy, "build" the export.
**Help → Keyboard Shortcuts** lists all shortcuts and lets you change them:
click a key to record a new one, **+** adds a second key, and a key that
another command already uses asks before it moves. Presets make the editor
feel like **Unity** (Ctrl+P plays), **Godot** (F5 plays, F8 stops) or
**Unreal** (Alt+P plays, Ctrl+W duplicates, End drops to the floor); each
preset keeps its own changes, so trying another one loses nothing. Your
changes are saved with your preferences and every menu shows the keys you
chose. Ctrl+C, Ctrl+X and Ctrl+V are the system clipboard keys and cannot be
recorded (they run whatever is bound to them, Copy, Cut and Paste by
default); the hierarchy's arrow keys, the scene view's held V (vertex snap)
and S (drop onto a surface) and the script editor's Ctrl+Space and Ctrl+/ are
fixed. A plain letter on **Pause Scripts (Break)** gets a warning: it works
while the game has the keyboard, so the game would never see that key. The camera views (Alt+J/H/K, Alt+G), saved views (Ctrl+1..9, 1..9),
the ruler (M), placing again (B) and the grid height (Page Up / Page Down)
are scene commands like the others and can be changed the same way. The **Help** menu also opens this tutorial and the other guides in a
documentation window inside the editor.

The panel you last clicked owns the keyboard, and an undocked panel is no
different. Scene commands — Select All, Delete, Duplicate, the W/E/R/T
tools, F to frame, H to hide — work while the Scene view or the Hierarchy
has it (or the mouse is over them), so a stray Ctrl+A after clicking next
to an inspector field, or inside a window floating over the scene, cannot
select the whole scene. When
Select All did select everything, the inspector says so in a yellow banner,
because an edit then changes every entity.

## 3. Make the player

1. Open the **Create** menu and click **Player Character** (in the
   *Physics* group). A blue capsule named `Player` appears on the ground in
   front of the camera. It already has everything a walking character
   needs: a **Character Controller** (walks up steps and slopes, sticks to
   the ground going down them, rides moving platforms), a kinematic **Rigid
   Body** and a capsule **Collider** (it bumps into things).
2. Look at the inspector header: the capsule is tagged `player`. Tags let
   scripts recognise objects (type into **+ add tag** and press Enter to add
   one).
3. Press **Play** (or **Ctrl+P** / **F5**, which also work while you type in
   a script). The capsule stands on the floor; it does not move yet. Press
   **Play** again (it shows a stop square while playing) or **Shift+F5** to
   stop — everything goes back to how it was.

**Rather have a rolling ball?** Use **Create → Physics Sphere** instead: a
ball with a *Dynamic* **Rigid Body**, moved by physics. In the next step the
editor suggests the **Rolling ball** template, which spins the ball with the
keys, jumps with **Space** and tags the ball `player` when you attach it.
Everything else in this tutorial works the same for the ball: coins, lava
and the game script find the player by its `player` tag, whatever its name.

**Have your own character model?** Drag a glTF or GLB file from **Assets**
onto `Player` in the hierarchy (or onto it in the Scene view). The model
becomes the player's look — standing on the capsule's feet, sized to it —
the capsule mesh is removed (its collider stays), and if the model has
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
3. Read the script: `export var speed` and `export var health` show up in
   the inspector, so you can tune them without editing code.
   `on_fixed_update` runs every physics step: it turns the keys into a
   direction and calls `self.walk(...)`, and **Space** calls `self.jump()`.
   The Character Controller does the rest: gravity, steps, slopes and
   jumps.
4. Press **Play**, then **click the Scene view** so the game receives the
   keyboard (that click only hands the input over: it does not reach the
   game or select anything). Walk with **W A S D** (or the arrow keys),
   jump with **Space**. Press **Shift+Esc**, or click any other panel or a
   script tab, to give the mouse and keyboard back to the editor.

Change `speed` in the inspector while playing — the change applies
immediately. Edit the script and press **Ctrl+S** while playing: it reloads
without restarting the game. The inspector's **Character Controller**
section tunes how the character moves: **Step height** (0.3 m: it walks up
stairs and kerbs that high), **Max slope degrees** (45: steeper ramps are
walls), **Jump height** and more. Try **Create → Stairs** and **Create →
Ramp** and walk up them, or **Create → Wall with Door** and walk through it
(the inspector sizes and moves the opening; a sill height above 0 makes it a
window). Its 1.2 m doorway also lets a navigation agent of the default
0.4 m radius through; a narrower door blocks the navmesh (see
[navigation.md](navigation.md)).

If you make a mistake in a script, the code is underlined with a red wavy
line and the problem is listed below the code; click it to jump there.
Hover the underlined code to read the message. Misspell a name — say
`self.positon` — and Spark suggests the one you meant ("did you mean
`position`?"): click **Change to position** under the code to fix it. Yellow
underlines are warnings: the script still runs, but something looks wrong,
such as a hook named `on_fixed_updat` that the engine would never call. A
variable that is never used is drawn faded; its problem line offers
**Change to _name** (keep it, on purpose) or **Remove** (delete the
statement, offered when that changes nothing else).

To see what a script does while it runs, click a line number in the script
editor (or press **F9** on a line): a red dot marks a breakpoint. Press
**Play**; when the game reaches that line it stops, the line is highlighted
and the **Debug** panel shows the call stack, the local variables and the
script's variables. Hover a name in the paused script to see its value;
click a long value in the Debug panel to read all of it. Step with **F10**
(over), **F11** (into) and **Shift+F11** (out), continue with **F5**. A step
past the end of a hook stops at the next line the game runs, and the Debug
panel says where that is ("Now in camera.spk · on_update of Camera");
stepping *out* of a hook simply continues. Right-click a line number for
**Add Conditional Breakpoint…** (stop only when an expression such as
`hp <= 0` is true, or only on some hits) and **Add Logpoint…** (write a
message such as `hit by {other.name}, hp {hp}` to the console instead of
stopping); the Breakpoints list edits them too. Add expressions such as `score`,
`items[i].hp`, `hp < MAX_HP` or `other.name` to the watch list (expressions
as you write them in the script: variables, constants, enum variants,
operators and builtins that only read; calls that could change the game and
array or struct literals are not evaluated), click a frame of the call stack to look at
its caller, and use **Copy stack** to paste the stack into a bug report.
A watch over a name the paused line cannot see (a local of another
function) shows a grey "not in scope" rather than an error.
Tick **Pause on errors** to stop at a script's runtime error instead of
only logging it (it also stops right after a `target.send(...)` whose
target is not set, which would otherwise only warn); errors in the console
link to their line. An entity field (`export var target: entity`) that the
script uses but that has no entity assigned shows a yellow "not set" note in
the inspector.

## 5. Make the camera follow the player

Walk a few steps and the player leaves the screen: the game shows what
`Main Camera` sees, and the camera stays where it is. Make it follow.

1. Right-click `Main Camera` in the hierarchy → **Attach new script…**. The
   editor suggests the **Follow camera** template for a camera; keep it and
   click **Create**.
2. Press **Play**, click the view and walk around: the camera follows from
   behind and above, and moves in front of walls that would hide the
   player.

The camera follows the first entity tagged `player`. To follow something
else, drag it from the hierarchy onto the script's **Target** field in the
inspector. **Offset** is where the camera sits relative to the player
(`0`, `4`, `8`: 4 m up and 8 m behind) and **Smoothing** how quickly it
catches up.

## 6. Add coins to collect

1. **Create → Cylinder.** Rename it `Coin`. In **Transform**, set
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
   squares to move on a plane; hold **Ctrl** to snap to the step shown in
   the viewport toolbar, which `[` and `]` halve and double). Copies keep
   the tag, the trigger and the script. **Edit → Duplicate Array…**
   (Ctrl+Shift+D) makes several evenly spaced copies in one go.
7. Press **Play** and collect them all. Each pickup prints a message in the
   **Console**.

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
   game will show the score. The Scene view previews the game UI: the
   **Game UI** button in the view's toolbar (the four squares) hides and
   shows it, and it fades while a 3D object is selected so the level shows
   through (**View → Fade game UI while editing 3D objects** turns that
   off).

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

1. Click the **Scene** tab, then **Create → Cube**. Rename it `Lava`. In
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
5. Press **Play**, click the view and walk into the lava. The player is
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

Other gameplay templates work the same way: **Moving platform** (attach it
to a cube with a **Rigid Body** set to *Kinematic Position*; the player
rides it), **Timer** (a countdown that sets `time_up` at zero) and **Health**
(health for enemies and props, destroyed at 0).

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

* **Ctrl+S** saves the scene (and, in a script tab, the script). The editor
  asks before closing if you have unsaved changes. The dot after the scene
  name means unsaved changes; undoing back to the saved state clears it.
* If the scene changes on disk while you have unsaved changes (another
  program, a teammate, a version-control update), a banner offers
  **Reload from disk** (Undo brings your version back, and a banner then
  reminds you that saving replaces the version on disk), **Keep mine** or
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
  `.app` bundle). Choose the **Target** — Windows, macOS or Linux; the
  dialog starts on the system you are using — and click **Export**. Each
  system gets its own output folder next to the project,
  `<project>-build/linux`, `<project>-build/windows`, …, so exports for
  different systems never mix.

Every target needs an `ember-player` built for that system. Editors
downloaded as a package (built with `tools/build_dist.py`; the Windows
package is cross-built on Linux with `--os windows`) bring players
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
optimisation, no debug information; function names are kept so crash
reports are readable) is about 40 MB (16 MB zipped); a debug build
of the same player is about 233 MB and much slower. Every player records
how it was built, and the dialog (like `ember-editor export` and the
`export.game` RPC) warns before shipping a debug player, says how big it
is and where to get a release one. It also records which engine sources it
was built from: when several players are around, the one built from the
same sources as the editor wins, and a stale one (say, an old
`target/release` build) gets a warning.

When the export is done the dialog shows where the game is, its size and
anything left to do, with **Open Folder** and, for the system the editor
runs on, **Play**. To share the game, send your friends one file:
**Create .zip** packs the game and its `.pak` (or the macOS app) into
`<game>-<system>.zip` next to the system's folder (for example
`my_game-build/my-game-windows.zip`; inside the folder when you typed
another one), with the executable permission Linux and macOS need
recorded inside, whichever system you export on. They unzip it and start
the game. The zip is made in the background: you can close the result
page meanwhile, the status bar says when it is done, and exporting into
the same folder waits until then. From the command line:
`ember-editor export --project my_game --out dist/my_game --target windows --zip`.

**Native scripts.** An export also compiles your scripts to native code
with a C compiler (any `cc`, `clang` or `gcc` for your own system; MinGW-w64
to export for Windows from Linux or macOS). The library ships next to the
game and makes script-heavy games faster from the first frame. If no
compiler is found, the export still works, the scripts run as they do in
the editor, and the export notes say what to install. See
[spark/aot.md](spark/aot.md).

**Escape in your game.** Exported games pause on Escape with a small
Resume / Quit menu, so players can always leave, unless your scripts use
Escape themselves (for example `input.key_pressed("escape")` for your own
pause menu); then Escape is yours. The export result says which it is and
why (for example "left to the game because scripts/pause.spk line 12 calls
`input.key_pressed("escape")`"). Only literal key names are detected: if
your script builds the name at run time, decide yourself by adding
`player: (escape_menu: Off)` (Escape always goes to your scripts) or
`player: (escape_menu: Always)` to `ember.project.ron`. A click on **Quit
game** quits at once; with the keyboard it takes two steps (select **Quit
game** with the arrow keys or Tab, then press Enter), so a stray key never
ends the game.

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

## Use your own character

The blue capsule is only the player's stand-in. To give it a real look,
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

* [Sound & Effects](sound.md) — sounds, music and particle effects (fire,
  sparkles, smoke) for your game.
* [spark/coming-from-lua.md](spark/coming-from-lua.md) — Spark for Lua,
  Roblox and LÖVE developers.
* [scripting-api.md](scripting-api.md) — everything scripts can do (physics,
  input, audio, UI, scenes, saves…).
* [ui.md](ui.md) — game UI: menus, buttons, sliders, layouts and HUDs.
* [spark/spec.md](spark/spec.md) — the Spark language reference.
* `projects/` — complete example games (a starter game, Tetris, an arena
  shooter, a racer, an orbital puzzle, a swarm strategy game) to read and
  modify.
