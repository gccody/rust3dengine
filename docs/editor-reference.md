# Editor cheat sheet

Everything the editor's panels, keys and dialogs can do, in one place. New to
Ember? Start with the [Getting started](getting-started.md) tutorial (or
**Help → Interactive Tutorial** in the editor) and come back here when you
want the details. Every key below is the default: **Help → Keyboard
Shortcuts** changes them.

## The panels

| Panel | What it is for |
|-------|----------------|
| **Hierarchy** (left) | Every object ("entity") in the scene. Click to select, F2 to rename, drag to put one inside another (hold the drag near the top or bottom edge to scroll). **Create → Folder** and **Entity → Move to New Folder** organise objects in folders that never move them, and a click on a folder makes it the active folder new objects go into (see *The active folder* below); the lock icon on a row (shown on hover) stops the scene view picking that object and everything under it, handy for floors and walls you build around. The eye next to it hides the row's mesh and, on a folder, group or model, every mesh inside (one undo step; a dim slashed eye means part of it is hidden, and a click hides the rest); **H** does the same for the selection. Imported models, prefab instances and the Create → Gameplay pieces built of parts (Coin, Checkpoint, Goal…) start collapsed (the Title Screen's menu does not: its buttons and texts are edited one by one), and a new object whose name is taken gets a number ("Coin (2)"). The **⋮** menu beside the search **Collapse All** rows, **Collapse Others** (everything but the way to the selection) and switches to **Compact rows** (also in Preferences); Alt+click a row's arrow to open or close its whole branch. |
| **Scene** (centre) | The 3D view. Hold the **right mouse button** and use **W A S D** (Q/E for down/up) to fly. Middle-drag pans, Shift+middle-drag or Alt+left-drag orbits, the wheel zooms, **F** frames the selection (with nothing selected, the whole scene). While the game runs, a "Click to control the game" hint shows for a few seconds when play starts (and after **Esc** gives the input back), then fades so it is not in your captures; the status bar keeps the reminder. Where the window manager moves windows on Alt+drag (Xfce, Cinnamon, MATE, KDE Plasma 5, Openbox…) the editor notices and orbits with **Ctrl+Alt**+left-drag instead (the status bar names the binding in use; **File → Preferences → Orbit modifier** picks one yourself, and Alt+middle-drag always orbits). Without a middle button, drag the orientation widget in the top-right corner to orbit, and the hand and magnifier under it to pan and zoom. A click on part of an imported model, a prefab instance, a blockout piece, a Create → Gameplay piece or a **Ctrl+G** group selects the whole first; click again to select the part (the status bar says so; **File → Preferences → Click selects: Object** selects the part at once, as in Godot). Parts of plain parents and of hierarchy folders are picked directly, and locked objects (the lock icon on a hierarchy row) are never picked. The hierarchy scrolls to what you pick. A click on the ground selects the ground (as in Unity); to select nothing press **Esc** in the Scene view or the Hierarchy, click empty sky, or click the status bar's "1 selected". The status bar counts the scene as objects and parts ("88 objects · 41 parts"): a Goal or an imported model is one object, the entities inside it are parts. At launch the panels work at once while the renderer compiles its shaders on a worker thread (the view says *Starting the renderer* meanwhile), and models still loading in the background are named at the top of the view as they arrive. |
| **Inspector** (right) | The components of the selected entity: position, mesh, physics, script… Hover any label for an explanation. Click (or double-click) a number to type a new value: the whole number is selected, so typing replaces it. The link icon in front of **Scale** keeps the proportions, like Unreal's scale lock and Unity's constrained proportions: the axis you type in or drag drives and the other two scale by the same factor (holding **Ctrl** does the same once). While it is on, a bracket joins the three fields, and after each linked edit the status bar names the axis that drove. Collider sizes are in the object's own units, like Unity's; on a scaled object (a plate scaled 0.1 tall) the Collider card adds **World size** (or **World radius** / **World height**) rows in metres: type the size you want in the world and the collider's own size follows. A card you fold stays folded on every object of that kind; rarely used options sit under **Advanced**. The **Simple** button in the header (also **View → Simple inspector** and **File → Preferences**) is the beginner's view: settings only experts change (decal layers, double-sided shadows, clearcoat and sheen, collision layers, flat ambient light, lux and lumens…) are hidden while they keep their default, a few rows get plainer names (**Main camera** for *Primary*, **Colour** for *Base color*), and a line under the cards counts what is hidden, with **Show all**. A value someone changed is never hidden. Scripted with `prefs.set {"values": {"inspector_simple": true}}`. A placed model file that holds several separate models all authored at the same spot (a vehicle kit) stands stacked; its inspector says so and offers **Spread apart** (lines the parts up side by side, one undo step; `model.spread_parts`) and **Split into separate models** (one prefab per part; `model.split`). |
| **Scene Settings** (right, second tab) | Sky, lighting, post-processing and gravity. **Quick setup** on top has the four everyday settings: **Sky** (the presets), **Time of day** (moves the sun along its path: east at 6:00, highest at noon, west at 18:00, below the horizon at night; the sky follows; `scene.time_of_day` over RPC), **Fog** on or off, and **Brightness** (the exposure). In the Simple view the expert sections are folded under **Advanced**; searching finds every setting. **Lighting Scenarios** keeps several lightings of one scene (day and night, before and after an alarm): type a name in **New scenario** and press **Add** to record the current lighting, then add another name to copy it under that name for you to change; click a scenario to switch (its sky, exposure, post, lights and baked bounce light take over, and bakes go to files of its own); the row's **⋯** renames or removes it; scripts switch with `env.set_lighting_scenario`, RPC with `lighting.scenario_switch` (see [renderer.md](renderer.md), "Lighting scenarios"). **Baked Lighting** bakes irradiance volumes (light for everything that moves through them); **Lightmaps** bakes the indirect light of static meshes (tick **Lightmapped** in their Mesh Renderer) into lightmaps with soft contact shading and bounced colour: **Bake lightmaps** runs in the background with a progress bar, time left and **Cancel**, and the section lists objects moved since the bake. **Exposure** sets the exposure in stops (with its camera EV100); **Auto exposure** adapts within **Camera EV100 limits** (absolute, 15 a sunny day; turning it on, or a sky preset, puts them two stops either side of the scene's exposure so a night stays dark) and the exposure is then a compensation; its **Meter** shows the view's EV100, the camera's and a histogram (`render.exposure_meter`), and **False colour view** shows the view in bands of stops from middle grey (also *View › Render mode › False colour*). **Post-process Volumes** lists the scene's volumes and adds local or global ones (**Add volume: Local / Global**). The search understands other engines' words (post, PP, GI, AO, LUT, tonemap; DOF points at the camera), and a card's caret folds it during a search. |
| **Assets** (bottom) | Your project's files. Double-click to open; drag them into the scene or onto inspector fields. Right-click a file to **Find usages**; sounds have a play button. **Delete** moves a file into the project's trash (`.ember/trash`, emptied after a week): **Undo** puts it back. **New → Data Asset…** (also **File → New Data Asset…**) makes a `.data.ron` file of values for a struct of your scripts (item definitions, enemy stats; Unity's ScriptableObject): pick the struct, name the file. Click one to edit it in the inspector, a widget per field (colour pickers for `color`, dropdowns for enums, file pickers for asset fields, nested structs, lists with **Add**, reorder and remove); a field you set is marked **•** and has a reset button that puts it back to the struct's default. A drag of a number is one undo step, and a running game sees the change at once (`on_data_changed`). Scripts read it with `data.load<Item>(path)`; see [Data assets](scripting-api.md#data-assets). |
| **Starter Content** (bottom, next to Assets) | Free models, materials, sounds and music that come with the editor (all CC0). Search or pick a category; sounds play from their tile. Drag a tile into the scene, onto an object or onto an inspector field, or double-click it: a model is placed in front of the camera, a material goes onto the selected objects, a sound plays. What you use is copied into your project (`assets/starter/…`) and exported with your game; **Add to project** only copies. A drag dropped on nothing copies nothing. |
| **Console** (bottom) | Messages from the engine and your scripts (`print`). Compile errors of the scripts on the scene's objects are listed as soon as the editor sees them (not only when you save in the script editor) and leave once fixed; the inspector's Script card of an object using such a script says it does not run, shows the first error and opens the script there. Click an error to jump to the line and see the whole message in the details pane below the list (hovering shows it too; **Wrap** shows every line in full). **Collapse** shows an error reported by many entities, or the same error at one script line with other values (`index 178`, `index 179`), once with a count; expand it to see (and select) the entities. Counts start again with each Play, so the same error in two runs is two lines. **Clear on Play** (on by default, like Unity's; also in Preferences) empties the console when Play starts. A script that keeps failing the same way reports it at most every two seconds. A script another program adds (VS Code, `git checkout`) or deletes is named in the console: a new one with its first compile error (click to open it), a deleted one with the entities that still use it. |
| **Animation graph** (next to Scene, opens on demand) | The state machine of an `.animgraph.ron` file (double-click it in Assets, or **Open graph editor** in an Animator). Parameters left, states and transitions in the middle (Shift+drag from a state to another draws a transition, right-click creates states, the wheel zooms, F frames), the selection's details right: blend spaces with a preview point, conditions, crossfades, layers and notifies. While the game runs it shows the character's current state and live parameters. See [animation.md](animation.md). |
| **Timeline** (bottom, opens on demand) | A `.sequence` cinematic (**File → New Sequence…**, or double-click one in Assets, or **Open in Timeline** in a Sequence Player). Tracks left, keys and sections in the lanes, the selection's details right. Click the ruler to scrub (the Scene view shows the sequence there), **Space** plays, **K** (or **Key**) keys the selected entities, **Del** deletes keys, Ctrl+wheel zooms, **F** fits. While it is open, a **◆** in an inspector card header keys that component at the playhead. **Render…** writes the sequence as PNG frames and an MP4. See [sequencer.md](sequencer.md). |
| **Undo History** (right, opens on demand) | **Edit → Undo History**: every undo step by name ("Set Door › Script › Swing degrees"), oldest first, the current state in bold and the steps you can redo in italics below it. Click a step to undo or redo everything up to it at once; **Opened** goes back to before the oldest step remembered. The state you last saved carries a **saved** tag; an undo or redo that leaves it says so in the status bar and a warning (the scene then differs from its file), and one that comes back to it says that too. Scripted as `history.list` / `history.jump`. |
| **Search** (bottom, opens on demand) | **Ctrl+Shift+F** searches every script; usages of an asset are listed here too. Click a result to jump to it. The results follow the files: a renamed or deleted script, a replace, or an edit (saved or not) runs the search again. **Ctrl+Shift+H** (or the ⇄ button) replaces: the results preview every change, untick a file to leave it out, and the whole replacement is one **Undo**. |

## Window layout

The editor window opens maximized with the Hierarchy and the Inspector in
full-height columns, sized for your screen (a 1366×768 laptop included).
Drag any splitter or tab to rearrange the panels: the layout is kept per
project. **View → Layout** switches to the **compact layout** (a bigger
Scene view: the Hierarchy above the Inspector on the right, the bottom panel
collapsed) or back to the default (**Reset Layout to Default**), and **Save Layout As…** keeps your own arrangement under a name,
listed in that menu in every project (**Delete Layout** removes one).
The panel under the Scene view (Assets, Starter Content, Console) collapses
to its tab bar with the chevron at the right end of its tabs or **Ctrl+J**
(**View → Layout → Collapse / Open Bottom Panel**); click any of its tabs to
open it again, or drag its splitter. A tab bar too narrow for its titles
shows the inactive tabs as icons (hover one for its name); scripts and
graphs, whose icons look alike, keep the start of their names instead
(`enemy_pa…`). The list
button at its right end names every tab of the panel: click a name to open
it. A tab shows its close button (✕) when it is the panel's open tab or
under the pointer; middle-click closes any tab, icons included.
A closed panel comes back from the **View** menu (**Show Hierarchy**,
**Show Console**, …) exactly where it was: in the same panel among the same
tabs, or on the same side with the same size when it had a panel of its own.
**View → Reset Layout to Default** (right under the panel list, also in the
command palette) puts every panel back in the default layout, keeping open
scripts and graphs.
Drag a tab out of its panel and drop it away from a dock target to float it
in its own window (handy for a material or animation graph next to the
Scene view). A floating window always stays inside the editor window, even
after the editor is resized or reopened on a smaller screen. **Dock** at
its top-right corner (or **Dock in main window** in its tab's right-click
menu) puts its tabs back next to the Scene view; dragging the tab onto a
panel's drop targets docks it there.
Double-click any panel's tab, or press **Shift+Space** over
the Scene view, to maximize it; a maximized Scene view floats a small
inspector with the selection's position, rotation, scale and blockout
parameters (in the quad view it starts folded to its header, and unfolded it
keeps to a corner of the pane). While flying, the mouse wheel changes the fly speed, and flying
slows down close to what you look at.

## Building a level

The **Place** strip under the Scene view (toolbar
button) puts walls, walls with a door or window,
platforms, ramps, stairs and lights where you click: pick a piece, click once
to place one (**Shift+click** keeps placing, **Esc** or a right-click stops),
and **B** arms the last piece again. The strip shows each piece's name under
its icon when the view is wide enough (right-click **Place** to turn the names
off); on a narrow view it shows icons and wraps rather than cutting buttons
off. Pieces face away from
you, so stairs and ramps climb away from the camera; **.** (period) turns the
next ones a quarter turn, and turning off **Face camera** on the strip makes
them arrive world-aligned. A new piece goes to the end of the scene (or into
the active folder, below) with a numbered name (`Wall (2)`), selected, and the Hierarchy scrolls to it;
**F2** names it at once (in the maximized Scene view, right in the floating
inspector). The Hierarchy's right-click **Create child** menu creates under
an object. An object made from a **Create** menu (Empty, a cube, a light, a
gameplay piece…) starts with its name being edited in the Hierarchy, as in
Unity: type the name and press Enter (Esc keeps the given one); the letters go
to the name, not to the W/E/R tools. **Empty Child** is always listed and
enabled when one object is selected, so the menu's entries never move.

**The active folder.** Click a hierarchy folder and it becomes the *active
folder* (Blender's active collection): everything new (the Create menus,
the Place strip, prefabs, models, sounds and Starter Content dropped into
the scene view, new folders) goes into it, whatever you select afterwards,
until you click another folder. The folder's row is tinted and says *adding
here* (a small down-arrow mark when the panel is too narrow for the words), a bar under the Hierarchy's search line says **Adding to
…**, and the Create menu starts with **Into …**. The bar's ✕, or
right-click → **Clear Active Folder**, sends new objects back to the scene
root (**Set as Active Folder** is there too, and in the command palette).
Setting the active folder opens it and scrolls the Hierarchy to it, and every
object you create scrolls into view, even at the bottom of a long list.
Build a level one area at a time: make an "Area 1" folder,
click it, and fill it.

Ramps and stairs are set by their **Height** (the rise) and **Length** (the
run), with the pivot on the low edge, so a 1 m ramp placed on a 1 m platform's
edge meets its top. Doors are 2.3 m high and the default player is 1.8 m tall,
so it walks through them and up the default ramps and stairs. Blockout pieces
and plain walls are parametric (sizes in the inspector, not scale) and use a
world-space grid material whose 1 m squares stay square however a piece is
stretched; drag a piece's arrow handles to lengthen it from either end.
**Pillars** (Create → Blockout → Pillar or Round Pillar, and the Place strip)
are parametric too: **Width**, **Depth** and **Height** in metres and a
**Section** of Square or Round (a round pillar's width is its diameter;
different width and depth make an oval), standing on their origin with a
collider that matches the shape.

Moves, turns and scales **snap** by default (like Unreal): the magnet in the
Scene view's toolbar turns it off (**Tools → Toggle Snapping**), and the
fields next to it are the move, rotate and scale increments (on a narrow view
only the active tool's; `[` and `]` halve and double it). The caret after
them (or a right-click on the magnet) opens the snapping popover with every
tool's increment and presets (0.5 m, 15°, 0.25×, …), so a laptop reaches the
rotate and scale steps without switching tools. With snapping on, **Ctrl+G**
(Group) puts the new group's pivot on the move grid, so pieces placed on the
grid keep on-grid positions inside the group. Hold **Ctrl** while dragging to do the opposite for that
drag. Shift+drag and Alt+drag copies snap the same way.

While you move pieces, **snap to objects** (the box toolbar button, **Tools →
Toggle Snap to Objects**) pulls the moving piece's faces, edges and centre
onto its neighbours' within a few pixels: a cyan outline shows the contact
("X touching"), and a yellow line measures the gap to the nearest piece
("0.50 m to Platform"). Hold **V** and drag to move a piece by the corner
under the cursor onto another piece's corner (blockout pieces included); until
you have used it, every move shows these keys at the bottom of the view.
Snap to objects also catches a blockout piece's size handles: drag a ramp's or
stairs' top up beside a deck and it stops at the deck's height, drag its end
towards the deck and it stops against the side ("height meets the top of Deck
High", outlined in cyan), so a ramp is fitted to a ledge in two drags instead
of typed numbers.
A prefab or model dragged from Assets (or placed from the Place strip)
rests on the surface under the cursor. **Tools → Toggle Align to Surface
Normal** (also in the surface-snapping button's right-click menu) makes it
tilt with that surface as it stands on level ground, like Unreal's *rotate
to surface normal*: a crate dropped on a slope leans with it, a lamp
dropped on a wall sticks out of it; level ground changes nothing. The same
setting turns objects dragged with surface snapping. The drop hint in the
Scene view says when it is on.
With the **Resize** tool (**T**), drag a face to move just that side, or
**Shift+drag** a face to extrude a new block from it; after either, type an
exact size in the field at the bottom left and press **Enter**. Blockout
pieces extrude the same way from their coloured handles (the handle's label
says when Shift+drag extrudes): **Shift+drag** a platform's side or top for a
new platform touching it, a wall's end, top or face for a wall continuing it
(without the opening), the high end of a ramp or stairs for a landing level
with its top, and their sides for a flight beside them. The original piece
stays as it was and the drag sizes the new one (one **Undo**); a Shift+click
without a drag adds nothing.

**Tools → Scatter Props** (or the brush on the Place strip) paints prefabs
onto surfaces: tick the prefabs in the brush panel's list (painted ones are
highlighted with a check, "1 of 3 painted"), set the radius, density (0.1
per m² to start: about three props per dab, ~2.4 m apart; its tooltip says
how many a dab places), size range, random rotation and alignment to the surface, and drag; **Shift+drag**
erases. Surface filters keep props where they belong: **Paint on** "Where the
stroke starts" (the default: a stroke started on the floor leaves a wall's top
alone), "Selected objects only" or "Anything under the brush"; **Max slope**
(45° by default) skips steeper surfaces; **Avoid overlapping objects** skips
spots where a prop would poke into a wall or another prop.
Each stroke is one **Undo**, and the props go into a "Scatter: …" folder.
A **prefab variant** (right-click a prefab in Assets → **Create variant**,
or **Variant…** on a prefab instance in the inspector) is a new prefab that
inherits everything from its base: change the variant freely, and later
edits of the base still reach it and its instances.
With several prefab instances selected, the prefab bar counts them and how
many differ from their prefab ("3 instances · 2 with overrides"); click the
count for the list (select one, or apply or revert one instance), and
**Apply all** / **Revert all** cover every selected instance as one undo
step (the prefab files included).
In the Hierarchy, the parts of a prefab instance are drawn in the prefab
colour (hover one: "Part of gate.prefab.ron (owned by the prefab)"), and an
object you add inside an instance has a small **+** on its icon: it is an
override, and **Apply** adds it to the prefab. Deleting a prefab part is an
override too: the status bar says so, and the row it was under gets a
**− 1** chip that names it on hover and brings it back when clicked.
**Editable Children** (Godot's name; right-click an instance → **Prefab**,
the inspector's prefab **⋯** menu, or the command palette) turned off makes
the instance one piece: its parts leave the Hierarchy (a lock follows its
name) and a click in the scene view always selects the whole instance, so
nothing inside can be changed or deleted by accident. It is saved with the
scene and is not an override.

**Alt+drag** a move, rotate or scale gizmo handle to duplicate the selection
and drag the copies (Shift+drag does the same with the move tool). Duplicating
uses the same keys as orbiting: where the window manager moves windows with
Alt+drag (Xfce, Cinnamon, MATE, Openbox…) both become **Ctrl+Alt+drag**
(Ctrl then does not invert snapping), and the scene view says so while Alt is
held over a handle. The editor reads the window manager's setting at start-up
and also notices when the window moves under an Alt+drag, switching at once
(Preferences › Scene View › Orbit modifier picks another combination; Help ›
Keyboard Shortcuts lists the keys in effect). Holding the keys and pressing the
button at the same moment on a lit handle duplicates too. For exact moves press
**G** (grab), **Shift+E** (rotate) or **Shift+R** (scale) over the Scene
view, then **X**, **Y** or **Z** to lock an axis (twice for the object's own
axis), type a number such as `2` or `-90`, and **Enter** (or a click) to
confirm; **Escape** or a right-click cancels. Hold **Ctrl** to invert
snapping. Scaling never goes below 0.01, and a world-axis lock scales the
object along that world axis even when it is turned. In a text field these
Shift keys just type capitals. These keys can be changed like every other. **Edit → Arrange**
lines up, distributes (also along Y), snaps pivots to the grid and sets
objects' bottoms down on the surface below. **File → Preferences → Handle
size** makes the gizmo and the blockout handles bigger. To try a jump you
just built, right-click the spot in the Scene view and choose **Play from
here** (or press **Ctrl+Shift+F5** with the mouse over it): the player
starts there. **Play → Editor camera follows the player** keeps the Scene
view on the player while you play. **Play → Game View Size** (also the
**Game** strip above the image while playing) shows the game at an aspect
ratio (16:9, 16:10, 4:3, 21:9, 9:16 portrait), letterboxed with black bars,
or at a fixed resolution (1280×720, 1366×768, 1920×1080, 2560×1440, 4K, a
1080×1920 phone, or a custom size), scaled down to fit but never up. The
game sees that size from its first frame: `ui.screen_size()`, the HUD's
layout, mouse positions and the camera's aspect all follow it, as in an
exported game in a window of that size. The choice is kept per project
(`play.resolution` over RPC). The game keeps running while the editor window is in the background (like Unity); switch on **Play → Pause When the Editor Loses Focus** (also in Preferences) to pause it while you are in another window and resume it when you come back; the status bar then reads *paused while the editor is in the background*. A right-click in the Scene view never
changes the selection: its menu always lists **Create here ▸**, **Play from
here** and **Select** *the object under the cursor* in that order, then the
selection's own entries (Cut, Copy, Duplicate, …); **Esc** closes it.

## Level geometry

**Draw shapes.** The pencil button in the Scene view's toolbar (**Shift+D**,
or **Tools → Mesh → Draw …**; right-click the pencil to pick the shape) draws
boxes, walls, platforms, ramps, stairs and cylinders the way ProBuilder's
shape tool and SketchUp do: drag the footprint on the floor or on any
surface, let go, move the mouse up to pull the height, and click. Sizes snap
to the grid (Ctrl inverts it). While drawing, the panel at the bottom left
shows the sizes: type them instead (**Tab** goes from width to depth to
height) and press **Enter**. **Esc** cancels the shape, a second **Esc**
turns the tool off. A wall follows the drag as a line from where you pressed
to where you let go, at any angle (diagonal walls included; with snapping
both ends sit on grid points so walls meet end to end), 0.2 m thick unless
you type a **Thick**ness. Ramps and stairs run along the longer side of the
drag. Each shape remembers the sizes the drag does not decide: a wall's
typed thickness and height, a ramp's or stairs' width, and every shape's
height are filled in for the next one ("Sizes kept from the last wall";
empty a field to draw it again), and **Enter** on a bare footprint gives it
the last height. Walls, platforms, ramps and stairs become parametric
blockout pieces; boxes and cylinders become editable meshes. Each shape is
one **Undo**.

**Edit a mesh.** Select a blockout piece, a built-in shape or a drawn box and
press **Ctrl+E** (the polygon button in the Scene view's toolbar, **Edit
Mesh** in the object's Hierarchy right-click menu, or the inspector's **Edit
mesh** button): it becomes an
editable mesh, keeping its look, and the Scene view edits its vertices
(**1**), edges (**2**) or faces (**3**), like ProBuilder or Blender's edit
mode. Click to select, **Shift**+click to add, drag a box to select what is
visible inside it, **Ctrl+A** selects everything. The gizmo moves, turns and
scales the selection; **Shift+drag** with the move gizmo extrudes the
selected faces (or open edges) first, as in ProBuilder. The toolbar in the
view's top left (and right-click in the view) has **Extrude**, **Inset**,
**Bevel**, **Subdivide**, **Loop cut**, **Merge**, **Weld**, **Delete**
(also **Delete**/**Backspace**) and **Flip**, each with its amount next to
it; every operation is one **Undo**. **Done** or **Esc** leaves the mode.
While editing, the inspector's **Mesh editing** card gives the selected
faces a material and moves, scales and turns their texture (UV offset, tiling,
rotation); dropping a material from Assets onto a face paints just that face
(**Shift** while dropping paints the whole object). The mesh is saved in the
scene, its collider follows every edit, and it exports with the game.

**Booleans.** Select the object to keep, then the one that cuts or joins it
(the *active* one, selected last) and choose **Tools → Mesh → Boolean:
Subtract / Union / Intersect** (also right-click in the hierarchy): a box
pushed into a wall and subtracted cuts a doorway. The result replaces the
first object as an editable mesh, the cutter goes, and both come back with
one **Undo**.

**Local view.** **Shift+H** (Edit → Local View, or **Local View (Isolate)**
in a hierarchy row's right-click menu) shows only the selected objects and
everything under them, framed, for lighting or modelling one prop without
the level in the way (Blender's Local View, Unity's Isolation). Every light,
the sky and exposure still act on them; only the drawing, picking and box
selection leave the rest out. It changes nothing in the scene: no undo step,
nothing saved, the hierarchy's eyes untouched. A chip in the view's top-left
corner says how many objects show; **Exit** there or **Shift+H** again brings
the whole scene back and the camera to where it was. Playing, opening another
scene or deleting what was isolated ends it too. Over RPC:
`viewport.local_view`.

**Quad view.** **Alt+Q** (the frame button left of the view name in the
toolbar, or the view name's menu) splits the Scene view into four panes:
perspective, **Top**, **Front** and **Right**, the three side views
orthographic. Each pane has its own camera. Click or scroll in a pane to work
in it (its name turns orange); the same click already selects. Everything
that moves the camera, from navigation and **F** to **Alt+J/H/K** axis views
and the saved views (**Ctrl+1..9** saves, **1..9** restores), acts on that
pane, so a pane can be set to any view and given its own bookmarks. In an
orthographic pane the wheel zooms and the right or middle button pans.
**Alt+Q** again shows the active pane alone at full size, like Unreal's
maximised viewport, and the next **Alt+Q** brings the other three back where
they were. The panes come back after a restart.

**Character collision.** **View → Character collision (playing)** draws, while
the game runs, every character controller's capsule: green when it stands on
walkable ground, orange when it slides down a slope too steep, red in the
air, with a yellow cross where the ground under it is (and that ground's
normal) and a magenta arrow for the wall it touches. When a player seems
stuck, this shows whether it hangs on an edge, stands on something you
cannot see, or is pressed into a wall; `play.characters` returns the same
over RPC.

**Paths, followers and patrols.** **Create → Navigation → Path** adds a
spline: a smooth curve through points drawn in the scene view (every path
shows as a faint line; the selected one brightly with numbered points).
Drag a point to move it over the ground at its height (**Shift**: up and
down, hold **S**: onto the surface under the cursor); **Ctrl+click** adds a
point where you click, after the selected one. Select a point to edit its
**shape** in the inspector: Smooth (automatic), Corner, or Mirrored / Free
handles you drag in the view. **Add point** and **Drop to ground** sit in the
Spline section (also in the command palette), and **Closed loop** joins the
ends. Give anything a **Path Follower** (Add Component, or **New Path for
Selection** from the palette, which draws a path ahead of it) to move it along the
curve while playing: speed, Once / Loop / Back and forth, waiting and easing
at the ends, facing the way it goes; a kinematic platform carries the player,
a character walks through its controller (its animator sees it walk). A
**Patrol** walks a nav agent between waypoints (Ctrl+click them in the view
like path points, or point it at a route object whose spline or child
markers are the waypoints); one waypoint with Once is a Move To. The section
says what is missing (a Nav Agent, a NavMesh Surface, waypoints). Over RPC:
`spline.*`, `path.*`, `patrol.*` and `play.path_state`.

## Mesh painting

**Tools → Paint Mesh** (or the command palette, "vertex paint"; **Paint…** on the
Vertex colours row of a mesh renderer) paints the selected objects with a brush, like
Unreal's mesh paint mode. Click an object to select what to paint (clicks off the
selection still select), then drag over it: the ring on the surface shows the brush in
the colour it paints, the dashed inner ring where its falloff starts. **Shift+drag**
paints the erase colour, **Ctrl+click** picks the colour under the cursor (the
eyedropper), **Esc** stops. Each stroke is one **Undo**.

* **Vertex colours** paint the object's own colours (they replace the mesh's and are
  saved with the scene, per object: two copies of one rock carry different moss). Use
  them as masks for layered materials (the **Vertex blend** shader, a material graph's
  Vertex Color node driving a Layer Blend), tints or dirt. **Clear** (in the panel or
  on the inspector's Vertex colours row) gives the mesh its own colours back. Skinned
  meshes cannot be painted; the detail follows the mesh's vertices.
* **Texture** paints into a PNG the object's material uses, through its UVs (the
  brush is a sphere, so seams and UV islands paint continuously). The list shows the
  material's paintable textures; **New** makes one for a slot (base colour,
  occlusion, metallic/roughness, or a shader's texture parameter such as a material
  graph's mask), sized 256 to 4096, and assigns it (to the material asset when the
  object has one, so every object using that material shows it). A stroke shows live
  and saves the PNG when you let go; undo restores the file.

The panel holds the brush: **Colour** and **Erase** colour (swap them with the arrows),
**Channels** (R, G, B, A: paint a mask into one channel and leave the others alone),
**Radius** in metres, **Strength** (how far one dab moves towards the colour),
**Falloff** (Smooth, Linear, Hard) and **Front faces only** (on: surfaces facing away,
such as the far side of a wall, are left alone). **Fill** fills the whole target.
Colours are stored as picked: 50% grey is a 0.5 mask. Over RPC: `paint.*`.

## Retargeting animations

**Tools → Retarget Animations…** (palette: "retarget", "mixamo") plays one model's
clips on another model's skeleton side by side: pick the **Source** (the clips) and the
**Target** (it opens on the selected object's model). The source plays on the left, the
target the same clip retargeted on the right, in lockstep; pick the clip, scrub, show
the bones. The **Bone map** below is the import settings' (bones match by name; pick a
source bone where they do not), and every pick shows at once. **Use on <target>** saves
the source in the target's import settings; **Bake clips** writes the retargeted clips to
a `.glb` of their own that plays without the source (one undo step), and **Use baked
clips** switches the target to it. See Retargeting in `docs/animation.md`. Over
RPC: `retarget.*`.

## The script editor

In a script, **Ctrl+F** finds, **Ctrl+H** replaces and **Ctrl+W** closes the
tab; typing `.` after a value lists what that value has (`len` on arrays,
`get` on maps, the fields of your structs, …). In the suggestion list
**Tab** always takes the highlighted entry; **Enter** takes it when you have
typed the start of a longer name (`ret` → `return`) or picked it with the
arrow keys, and is a plain new line when the word is already complete.
A new line starts at the indentation of the one above (one step further
after `{`); if you type your own indentation there (spaces or Tab) it
replaces that, so code typed from the tutorial keeps its shape, and a `}`
on such a line moves back a step. Pasted code keeps its indentation, moved
as a block to where you paste it. **Tab** and **Shift+Tab** indent or
outdent the selected lines.

The line keys of VS Code work too: **Ctrl+/** comments or uncomments the
selected lines, **Ctrl+Shift+K** deletes them, **Alt+Up** / **Alt+Down**
move them, **Shift+Alt+Up** / **Shift+Alt+Down** copy them above or below,
and **Ctrl+L** selects the line (again: the next one too). **Ctrl+D**
selects the word at the caret; pressed again it adds the next occurrence as
a second cursor, and what you type, paste, Backspace or Delete then edits at
every cursor (**Esc**, an arrow key or a click goes back to one). Each is a
command you can find in the palette and give other keys in **Help →
Keyboard Shortcuts**; each edit is one **Ctrl+Z**.

Code blocks in the documentation have a
**Copy** button, and Spark examples a **New script** button that puts the
example in a new script and opens it.

The editor's **⋮** menu (top right of a script) turns on **Soft wrap**
(**Alt+Z**, as in VS Code): long lines continue on the next row instead of
running off the edge. **Font ligatures** draws `->`, `!=`, `>=` … as joined
symbols in code; they are off by default (every character shows as typed,
like VS Code and the JetBrains IDEs) and never apply inside strings or
comments, so `print("a -> b")` always shows the `->` you typed. Both are
also in **File → Preferences → Script editor**.

Prefer VS Code, Rider or another editor? **File → Preferences → External
script editor** opens scripts there instead (double-click in Assets, console
errors, the inspector's script button). Editors installed on your computer
(VS Code, Zed, Sublime Text, Kate, Neovim in a terminal, …) are listed first.
When that editor saves a script, Ember checks it and reports the result in
the console; a tab of the same script with unsaved edits here asks which
version to keep.

Your editor can show the same errors, quick fixes, completion, go to
definition, rename and formatting as the built-in one: for VS Code, VSCodium
and Cursor, **Install the Spark extension** in the same Preferences section
does it in one click; for Neovim, Helix, JetBrains IDEs, Sublime Text and
Emacs, **Setup guide** opens [editor-setup.md](editor-setup.md).

**Problems in a script.** If you make a mistake, the code is underlined with
a red wavy line and the problem is listed below the code; click it to jump
there (drag the handle above the list to show more problems or more code;
double-click it for the default size). A script without problems keeps just
one line there, so the code gets the room. Hover the underlined code to read the message. Misspell a name — say
`self.positon` — and Spark suggests the one you meant ("did you mean
`position`?"): click **Change to position** under the code to fix it. Yellow
underlines are warnings: the script still runs, but something looks wrong,
such as a hook named `on_fixed_updat` that the engine would never call, a
`world.find("Player")` for a name no entity has, or a script field read by
name that no script of the project exports: `rules.get_int("scroe")` gets
"did you mean "score"?" with a **Change to** fix, and `get_bool` on a
`float` field names the accessor to use instead. A
variable that is never used is drawn faded; its problem line offers
**Change to _name** (keep it, on purpose) or **Remove** (delete the
statement, offered when that changes nothing else).

## Debugging scripts

To see what a script does while it runs, click a line number in the script
editor (or press **F9** on a line): a red dot marks a breakpoint. Press
**Play**; when the game reaches that line it stops, the line is highlighted
and the **Debug** panel shows the call stack, the local variables and the
script's variables. Hover a name in the paused script to see its value;
click a long value in the Debug panel to read all of it. Step with **F10**
(over), **F11** (into) and **Shift+F11** (out), continue with **F5** (the
Debug panel's buttons are labelled; hover a button, also the glyphs in the
title bar, for its shortcut and what it does). A step
past the end of a hook stops at the next line the game runs, and the Debug
panel says where that is ("Now in camera.spk · on_update of Camera");
stepping *out* of a hook simply continues. A function another script
calls through a script handle (`self.script(health).damage(2.0)`) is
entered like any other: its breakpoints stop the game, **Step Into** on the
calling line stops at its first line, the call stack shows its frames
above the caller's (each with its script; click one for its locals) and
**Step Out** (or stepping past its end) stops on the calling line, right
after the call returned, as in Rider and Visual Studio (Step Over then
finishes that line, using the call's result). Signals and messages are
delivered after the code that emitted or sent them returns, so a function
connected to a signal, or an `on_message` handler, has no caller on the
stack: stopped in one, the call stack shows below a link line *where it
came from* ("signal `opened` emitted by Door", "message `combat.Hit` sent
by Player") and the sender's frames as they were at the emit or send
(dimmed; click one to open its line; they are recorded while breakpoints
are set). Stepping past the end of such a function goes on to the next
function connected to the same emission (or the next receiver of the
same broadcast); otherwise the game continues, and the console says why,
instead of stopping in an unrelated script. Right-click a line number for
**Add Conditional Breakpoint…** (stop only when an expression such as
`hp <= 0` is true, or only on some hits) and **Add Logpoint…** (write a
message such as `hit by {other.name}, hp {hp}` to the console instead of
stopping); the Breakpoints list edits them too. Add expressions such as `score`,
`items[i].hp`, `hp < MAX_HP`, `other.name` or `h.health` (a public variable
through a script handle) to the watch list (expressions
as you write them in the script: variables, constants, enum variants,
operators and builtins that only read; calls that could change the game and
array or struct literals are not evaluated), click a frame of the call stack to look at
its caller, and use **Copy stack** to paste the stack into a bug report.
A watch over a name the paused line cannot see (a local of another
function) shows a grey "not in scope" rather than an error. Watches are
also **live while the game runs**: they read the script variables of the
selected entity (or, with nothing selected, of the entity the debugger last
stopped in) every frame, marked "Live · Enemy (12)" above the list;
evaluation only reads, so watching never changes the game. In the script
editor, right-click a name (or select an expression) and choose **Add to
Watch** to add it without typing.
Tick **Pause on errors** to stop at a script's runtime error instead of
only logging it (it also stops right after a `target.send(...)` whose
target is not set, which would otherwise only warn); errors in the console
link to their line. While the game runs, a red banner along the top of the
scene view keeps runtime errors in sight: how many the game has raised
(every occurrence, also those the console collapses), the latest message,
a link to its line and which hook it cut short (an error in `on_update`
skips the rest of that `on_update` every frame, so a HUD drawn after it
disappears). **Console** shows the console; closing the banner hides it
until the next error. An entity field (`export var target: entity`) that the
script uses but that has no entity assigned shows a yellow "not set" note in
the inspector.

**Saves Inspector** (View → Saves, Play → Saves Inspector, or "save
inspector" / "playerprefs" in the command palette) shows what the game has
saved with `save.*` and `prefs.*`: every save slot of the play-mode store
(newest first, with its display name, age, size, schema version and
metadata) and the stored preferences, decoded into keys and values (lists,
maps and structs unfold), with a filter. While the game runs it also shows
the **working save** (what scripts have set but not committed yet) and the
live preferences, refreshed every second. **Delete** removes a slot (click
twice) and **Delete all saves…** starts fresh; the **Store** box picks where
play mode keeps saves (in memory, the project's `.ember` folder, or the
exported game's real player data folder).

**Test Runner** (View → Test Runner; Play → **Run All Tests** and **Run
Tests in This Script**; "unit tests" in the command palette) lists the
`test "name" { ... }` blocks of every game script, grouped by file, with a
mark for passed, failed or not run. **Run All**, the ▶ beside a file and
the ▶ beside a test run them, each in a fresh, empty game against the
saved files (scripts with unsaved edits are named above the list). The
first failure is selected: its message (`assert_eq` shows both values),
the call stack and its `print` output; click the test or a stack line to
open the script there (double-click a test row). A file whose tests do not
compile is marked under its name. The same runs from a terminal with
`ember-editor test --project <dir> [script [test]] [--filter text]` and
over RPC (`test.run`); see "Testing" in `docs/scripting-api.md`.

An enum field (`export var mode = Mode.Patrol`) is a dropdown
of its variants, and an asset field (`export var enemy: prefab`, also
`scene`, `material`, `sound`, `texture`, `model`, `data`) a file picker offering
only that kind of file, which also takes files dragged from Assets; a saved
choice that no longer exists (a deleted prefab, a renamed variant) is
flagged in yellow (`script.exports` lists the fields with their choices
over RPC). While the game runs, the inspector shows each script's
fields live (editable) and, under **Variables**, every other variable of
the script (`pub var`, private `var`s and `let`s) live and read-only, so
watching `health` or `state` change needs no breakpoint (`script.variables`
over RPC). While the game runs, the Debug panel's **Signals** list shows
the latest signals delivered (`Switch.turned_on → Door.open_door()`), newest
first; an entity destroyed since keeps the name it had, marked
"(destroyed)". A script's state machines (`ember/state_machine.spk`)
are drawn live too: its inspector card and the Debug panel's **State
Machines** list show each machine's current state and time in it
(`brain   Chase   2.4 s`) and its latest transitions, newest first
(`Idle → Chase  after 1.0 s`); click an entity's name in the list to
select it (`debug.state_machines` over RPC). Long watch expressions are cut to half the row so their
value stays visible (hover for the whole text), and errors wrap below
them.

## Several scripts and Events

An entity can run several scripts: **Add Script** under the Script section
adds a project script (or a new one; editor plugins and their libraries under
`editor/` and `addons/` are not offered, they run in the editor, never on an
entity), and dropping a script from Assets on an
entity that already runs others adds it too. The Inspector itself is a drop
target as well: drag a script, material, sound or (onto a character) a model
from Assets or Starter Content anywhere over it and the panel lights up and
says what releasing does (add the script, use the material on the mesh, play
the sound from the object, make the model its look); with several objects
selected, all of them get it in one undo step. A drop on a field that takes
the file (a prefab or material field) goes to that field. The list offers only scripts
that can run on an entity: modules (files of shared functions, constants
and types, which other scripts `import`) are left out and counted below it.
Type to filter, **Up**/**Down** to move, **Enter** to add the highlighted
script; file pickers such as the Script field work the same way, and a file
that no longer exists shows as *missing* in yellow. Each script has its own file,
**Enabled** switch and fields; the arrows change the order (scripts run top
to bottom) and **×** removes one. A script that declares signals
(`signal opened()`) shows an **Events** block: **Connect** adds a
connection, pick the entity that should react and one of its scripts'
`pub fn`s (the list only offers functions that fit the signal), and fill in
constant arguments if the function takes any. With several objects selected, the
Events block edits all of them while they are connected alike; when they are
connected differently (two plates, each wired to its own door), it lists each
object's connections per signal instead, with a note to select one to change
them (click an object's name to select it). A connection that stops
working (the function was renamed, the entity deleted) shows a yellow note
saying why, and the game warns about it once when it starts. The selected
entity draws purple arrows to the entities its signals reach. A connection
row names its target by hierarchy path and id (`PlateGate (2) / Door  #417`),
so two entities of the same name are told apart; the arrow button next to it
selects the target. **View → Connections** lists every connection of the open
scene and of every prefab in one place (emitter, signal, target, function and
whether it works), with a filter and **Problems only**; click an emitter or a
target to select it. Connections name script functions, so they are code
references too: **Find All References** (Shift+F12) lists the connections
that call a `pub fn` or listen to a signal, **Find in Files** lists the
connections whose signal or function matches, and **Rename** (F2) of a
`pub fn`, a signal or an `export var` updates the connections and field
values in every scene and prefab, as one undo step with the scripts (the
preview lists them).

**Where does the time go?** **View → Profiler** records frames (**Record**,
then play): a timeline of frame times split into scripts, physics,
animation and rendering; click a slow frame to read its call tree with total
and self times (each script hook is a row, `scripts/player.spk::on_update`),
or switch to **Hot spots** for the costliest scopes over all recorded frames.
Tick **Time every function** to also time each Spark function a hook calls
(scripts run slower meanwhile). **Export** saves a trace for
<https://ui.perfetto.dev>. Details: [profiling.md](profiling.md).

## Commands and shortcuts

Every command is in the menus and in the command palette, which also finds
files, entities and components to add to the selection. Keys depend on the
keymap preset (**Help → Keyboard Shortcuts**); this guide names the
**Ember** preset's. The palette opens with **Ctrl+K** or **F1** (Ember and
Unity), **Ctrl+Shift+P** or **F1** (Godot) and **Ctrl+P** or **Ctrl+K**
(Unreal); every menu shows the keys in use, and when they differ from the
guide's the documentation window lists yours above each page. It knows
the names other engines use: "profiler" finds the Profiler, "fps" the
statistics overlay, "outliner" the hierarchy, "build" the export, "toolbox" the Starter
Content. You can also ask it: "coin" or "how do I make a coin" lists
**Create › Gameplay › Coin** (Enter creates one) and the documentation
sections about coins (Enter opens the page at that section). Every
setting is in it too, wherever it lives: "gravity" lists **Scene Settings ›
Physics › Gravity**, "vsync" **Project Settings › Window › Vsync**, "fly
speed" the **Preferences** row, "fog" the Fog section. Enter opens the
panel or dialog at that row (unfolding its section, and showing it even in
the Simple view) and flashes it.
**Help → Keyboard Shortcuts** lists all shortcuts and lets you change them:
it opens with the cursor in its search field (type a command or a key),
click a key to record a new one, **+** adds a second key, and a key that
another command already uses asks before it moves. Recording waits only
for the key you press next: a click anywhere else (or Esc) stops it, so a
stray click never turns your next keystroke into a shortcut. Editor
plugins' menu items and commands are listed below the commands and take
keys the same way (see [Editor plugins](editor-plugins.md)). Presets make the editor
feel like **Unity** (Ctrl+P plays), **Godot** (F5 plays, F8 stops) or
**Unreal** (Alt+P plays, Ctrl+W duplicates, End drops to the floor); each
preset keeps its own changes, so trying another one loses nothing. Your
changes are saved with your preferences and every menu shows the keys you
chose. Ctrl+C, Ctrl+X and Ctrl+V are the system clipboard keys and cannot be
recorded (they run whatever is bound to them, Copy, Cut and Paste by
default); the hierarchy's arrow keys, the scene view's held V (vertex snap)
and S (drop onto a surface) and the script editor's Ctrl+Space (completion) are
fixed. A plain letter on **Pause Scripts (Break)** gets a warning: it works
while the game has the keyboard, so the game would never see that key. The camera views (Alt+J/H/K, Alt+G), saved views (Ctrl+1..9, 1..9),
the ruler (M), placing again (B) and the grid height (Page Up / Page Down)
are scene commands like the others and can be changed the same way. The **Help** menu also opens the tutorial, the
**Interactive Tutorial** (the guided tour; **Don't show again** on its first
card turns it off, this menu brings it back) and the other guides in a
**Documentation** panel beside the scene view, so you can read a step and do
it without one covering the other (a reading column of at most 480 px; the
scene keeps the rest). **Float** in the panel's toolbar moves
the page to a window of its own (**Dock** puts it back); the editor
remembers which you chose (also **Help → Documentation as a panel**).

## Which panel gets the keys

The panel you last clicked owns the keyboard, and an undocked panel is no
different. Scene commands — Select All, Delete, Duplicate, the W/E/R/T
tools, F to frame, H to hide — work while the Scene view or the Hierarchy
has it (or the mouse is over them), so a stray Ctrl+A after clicking next
to an inspector field, or inside a window floating over the scene, cannot
select the whole scene. When
Select All did select everything, the inspector says so in a yellow banner,
because an edit then changes every entity. **Delete** removes the selection;
**Backspace** does too, except within three seconds of typing in a text field
and while the Hierarchy's search box holds text (it was meant for the text;
the status bar says so). Deleting more than ten objects at once, or every
top-level object of the scene, asks first, and it is always one **Undo**.
Creating something from another
panel (a Create menu item, a prefab or model dropped from Assets) hands the
keyboard to the Hierarchy, and the hierarchy's arrow keys also work from the
Scene view, so after placing or creating an object **↑**/**↓** walk the list
from it. In the inspector, **Tab** goes through the Transform's fields as
they read: Position X, Y, Z, then Rotation, then Scale.

**Play** gives the game the keyboard and mouse at once (like Unity's Game
view); **Shift+Esc**, or a click on any other panel or a script tab, gives
them back to the editor, and a click on the Scene view hands them to the
game again. That click only hands the input over (it does not reach the
game or select anything), unless it lands on one of the game's own
buttons, sliders or fields: then it presses that too, so a title screen's
Play takes one click. The play controls' keys work from anywhere, the game
included, in every keymap preset: **Shift+F5** stops, **Ctrl+P** plays or
stops and **Ctrl+Shift+P** pauses whichever panel has the keys, and so do
the Godot preset's **F8** (stop) and **F7** (pause) and **F10** (step a
frame). Plain **F5** (Play / Stop) stays the game's while it has the
keyboard, since games quick-save with it; the status bar shows the stop key
while the game has the keyboard.

The globe button after Step (**Play with clients**) tries an online game:
with 1–3 clients chosen, Play hosts the game on a free port and that many
clients join it, headless inside the editor or (**Client windows**) as
player windows, optionally on a **Bad network**. See
[multiplayer.md](multiplayer.md#play-with-clients).

## Saving and recovery

* **Ctrl+S** saves the active document: the script in a script tab,
  otherwise the scene (or the prefab you are editing). **File → Save All**
  (**Ctrl+Alt+S**; Godot preset **Ctrl+Shift+Alt+S**, Unreal preset
  **Ctrl+Shift+S**, where Save As moves to Ctrl+Alt+S) saves every
  modified script and the scene. While a script tab is active and the
  scene has unsaved changes, the status bar says so. The editor asks
  before closing if you have unsaved changes. The dot after the scene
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

## Exporting in detail

**File → Export Game…** builds a standalone game that runs without the
editor: an executable plus a `.pak` file with your assets (on macOS, one
`.app` bundle). Each system gets its own output folder next to the project,
`<project>-build/linux`, `<project>-build/windows`, …, so exports for
different systems never mix. **File → Project Settings** sets the game's
name, version, company and copyright, what Escape does, how its window
opens (windowed, borderless or exclusive fullscreen, size, vsync, resizable,
run in background), its icon and an optional splash screen; the export
writes the icon and publisher details where each system looks for them (in
the Windows `.exe` itself, an `.icns` in the macOS app, a `.png` and
`.desktop` entry beside a Linux game). What happens after exporting —
sharing, itch.io, signing for Windows, Steam — is in
[shipping.md](shipping.md).

Every target needs an `ember-player` built for that system. Editors
downloaded as a package (built with `tools/build_dist.py`; the Windows
package is cross-built on Linux with `--os windows`) bring players
for Linux and Windows (and macOS, when built with `--mac-host`), each
with a Steam variant, in their `players/` folder, and the dialog finds them
automatically: choose a target and click **Export** — no Rust toolchain
needed. The dialog shows the player it will ship, what kind of build it is
and how big the game will be, or what is missing in plain words; the
commands for people who build Ember from source are under **Details for
developers**:

| Target | Player |
|--------|--------|
| Any target the editor package includes | Found in `players/<target>/` next to the editor. |
| The system the editor runs on, from the Ember sources | Found in cargo's target folder (`cargo build --profile dist -p ember-runtime --bin ember-player` builds it). |
| Windows, from Linux or macOS, from the Ember sources | Cross-compiled: `rustup target add x86_64-pc-windows-gnu`, install MinGW-w64 (`sudo apt install gcc-mingw-w64-x86-64`, `brew install mingw-w64`, …), then `cargo build --profile dist -p ember-runtime --bin ember-player --target x86_64-pc-windows-gnu`. The dialog finds the result and can copy the command for you. |
| macOS, from another system | Needs Apple's SDK, so the player is built on a Mac: `python3 tools/build_dist.py --mac-host <ssh host>` sends the checkout to a Mac over ssh, builds the players there (`--mac-jobs 3` on small Macs) and puts them in the package's `players/macos/`, so Linux and Windows editor packages export macOS apps too; `--extra-players <folder>` takes players built elsewhere. Or build `ember-player` on a Mac yourself and choose it in the **Player** field. Scripts of a macOS game exported elsewhere run in the interpreter and JIT (the report says so); the app is not code-signed until signed on a Mac (see [shipping.md](shipping.md)). |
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
runs on, **Play**, and **Done** (or Enter) to close it. **Create .zip**
packs the game, its `.pak` and, when scripts were compiled to native code,
its scripts library (`<game>_scripts.so`/`.dll`; or the whole macOS app)
into `<game>-<system>.zip` next to the system's folder (for
example `my_game-build/my-game-windows.zip`; inside the folder when you
typed another one), with the executable permission Linux and macOS need
recorded inside, whichever system you export on. The zip is made in the
background: you can close the result page meanwhile, the status bar says
when it is done, and exporting into the same folder waits until then. Once
made, the zip follows the game: exporting again (dialog, command line or
RPC) re-zips it ("Updating … to this export"), so the zip you send is
never the previous build. From
the command line:
`ember-editor export --project my_game --out dist/my_game --target windows --zip`.
Below it, **Upload to itch.io** pushes the export folder to your itch.io
project with butler when butler is installed and logged in (otherwise the
page says how to get there); see [shipping.md](shipping.md#sharing-the-game).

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
your script builds the name at run time, decide yourself in **File →
Project Settings**: untick **Escape opens the pause menu** (Escape always
goes to your scripts; `player: (escape_menu: Off)` in `ember.project.ron`)
or tick **Even when my scripts use Escape** (`player: (escape_menu:
Always)`). A click on **Quit game** quits at once; with the keyboard it
takes two steps (select **Quit game** with the arrow keys or Tab, then press
Enter), so a stray key never ends the game.
