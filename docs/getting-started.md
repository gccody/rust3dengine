# Getting started: your first game in Ember

This tutorial takes you from nothing to a small game you can play and share:
a ball you roll around a platform to collect coins. No prior engine
experience is needed. It takes about 20 minutes.

## 1. Create a project

Start the editor without arguments:

```sh
ember-editor            # or: cargo run --release -p ember-editor
```

The **project launcher** opens. Click **New Project**, type a name, and pick
a template:

* **Starter game** — a finished mini game (player, camera, coins) to learn
  from. Press **Play** to try it right away.
* **Empty 3D** — a camera, a sun, a floor and a cube. This tutorial uses it.

Click **Create & Open**. (Command line alternative:
`ember-editor new my_game --name "My Game"` then
`ember-editor --project my_game`.)

## 2. Find your way around

| Panel | What it is for |
|-------|----------------|
| **Hierarchy** (left) | Every object ("entity") in the scene. Click to select, F2 to rename, drag to put one inside another. |
| **Scene** (centre) | The 3D view. Hold the **right mouse button** and use **W A S D** (Q/E for down/up) to fly. Middle-drag pans, the wheel zooms, **F** frames the selection. |
| **Inspector** (right) | The components of the selected entity: position, mesh, physics, script… Hover any label for an explanation. |
| **Scene Settings** (right, second tab) | Sky, lighting, post-processing and gravity. |
| **Assets** (bottom) | Your project's files. Double-click to open; drag them into the scene or onto inspector fields. Right-click a file to **Find usages**; sounds have a play button. |
| **Console** (bottom) | Messages from the engine and your scripts (`print`). Click an error to jump to the line. **Collapse** shows an error reported by many entities once, with a count; expand it to see (and select) the entities. |
| **Search** (bottom, opens on demand) | **Ctrl+Shift+F** searches every script; usages of an asset are listed here too. Click a result to jump to it. |

In a script, **Ctrl+F** finds and **Ctrl+H** replaces; typing `.` after a
value lists what that value has (`len` on arrays, `get` on maps, the fields
of your structs, …).

Every command is in the menus and in the command palette (**Ctrl+K**), which
also finds files, entities and components to add to the selection.
**Help → Keyboard Shortcuts** lists all shortcuts.

## 3. Make the player ball

1. **Create → Physics → Physics Sphere.** A ball appears on the ground in
   front of the camera, already with a **Rigid Body** (it falls and rolls)
   and a matching sphere **Collider** (it bumps into things).
2. In the hierarchy press **F2** and rename it to `Player`.
3. In the inspector, in the header, type `player` into **+ add tag** and press
   Enter. Tags let scripts recognise objects.
4. Press **Play** (or **Ctrl+P** / **F5**). The ball drops onto the floor.
   Press **Play** again (it shows a stop square while playing) to stop —
   everything goes back to how it was.

## 4. Make it move with a script

1. Right-click `Player` in the hierarchy → **Attach new script…**
2. Name it `player`, choose the **Player controller** template, click
   **Create**. The script opens in its own tab and is attached to the ball.
3. Read the script: `export var speed` values show up in the inspector, so
   you can tune them without editing code. `on_fixed_update` runs every
   physics step and sets the ball's velocity from the keyboard.
4. In the inspector, open **Rigid Body** and tick **Lock rotation** so the
   ball slides instead of tumbling (untick it later for a rolling ball).
5. Press **Play**, then **click the Scene view** so the game receives the
   keyboard. Move with **W A S D**, jump with **Space**. Press
   **Shift+Esc** to give the mouse and keyboard back to the editor.

Change `speed` in the inspector while playing — the change applies
immediately. Edit the script and press **Ctrl+S** while playing: it reloads
without restarting the game.

If you make a mistake in a script, the line turns red with a wavy underline
and the problem is listed below the code. Click it to jump there.

## 5. Add coins to collect

1. **Create → 3D Object → Cylinder.** Rename it `Coin`. Set its
   **Transform → Scale** to `0.6, 0.1, 0.6` and **Rotation** X to `90`.
2. In **Mesh Renderer → Material**, pick a gold **Base color**, set
   **Metallic** to `1` and give it an **Emissive** colour so it glows.
3. **Add Component → Collider.** It is automatically a cylinder. Tick
   **Is trigger**: triggers notice touches but don't block movement.
4. Right-click `Coin` → **Attach new script…** → template **Collectible**.
   It spins the coin and removes it when something tagged `player` touches it.
5. Select the coin and press **Ctrl+D** a few times; move each copy with the
   move gizmo (drag the arrows, or the squares to move on a plane; hold
   **Ctrl** to snap to the step shown in the viewport toolbar, which `[`
   and `]` halve and double). **Edit → Duplicate Array…** (Ctrl+Shift+D)
   makes several evenly spaced copies in one go.
6. Press **Play** and collect them all. Each pickup prints a message in the
   **Console**.

## 6. Save and share

* **Ctrl+S** saves the scene. The editor asks before closing if you have
  unsaved changes.
* **File → Export Game…** builds a standalone game (an executable plus a
  `.pak` file with your assets) that runs without the editor. Export a
  release build of the editor/player for distribution — the dialog warns
  when the player is a large debug build.

## Where next

* [scripting-api.md](scripting-api.md) — everything scripts can do (physics,
  input, audio, UI text, scenes…).
* [spark/spec.md](spark/spec.md) — the Spark language reference.
* `projects/` — complete example games (Tetris, an arena shooter, a racer,
  an orbital puzzle, a swarm strategy game) to read and modify.
