# Editor plugins and tool scripts

Ember's editor runs Spark too. A plugin is a `.spk` file that adds to the
editor: menu items and palette commands, one-off tools, sections in the
inspector with buttons and fields, lines drawn in the scene view, and
reactions to the selection or to scenes being opened and saved. Plugins
belong to the project, live next to its game scripts and are written in the
same language, with an editor API instead of the game API.

```spark
// editor/ring_tool.spk: Tools > Level > Spawn Ring
fn on_load() {
    editor.add_menu_item("Level/Spawn Ring", "spawn_ring")
}

fn spawn_ring() {
    let ring = scene.create("Ring")
    for i in 0..12 {
        let a = float(i) / 12.0 * math.pi() * 2.0
        let e = scene.create_primitive("cube", "Ring Cube", vec3(math.cos(a) * 4.0, 0.5, math.sin(a) * 4.0))
        e.parent = ring
    }
    editor.select(ring)
}
```

Save the file and the menu item appears; click it and the ring is there.
One Ctrl+Z removes all thirteen entities.

The sandbox project has two complete examples:
`projects/sandbox/editor/ring_tool.spk` (a tool with a menu item, a palette
command, inspector settings and a gizmo) and
`projects/sandbox/addons/door_tools/door_tools.spk` (an inspector section with
an Open/Close button for the sandbox's door, and a gizmo showing its swing).

## Where plugins live

| File | What it is |
|------|------------|
| `editor/<name>.spk` | A plugin of this project. |
| `addons/<addon>/<name>.spk` | A plugin of an addon: a folder you can copy between projects. |
| `editor/lib/*.spk`, `addons/<addon>/lib/*.spk` (any subfolder) | Modules plugins `import`; not plugins themselves. |

Plugins are named after their file (`ring_tool`), or their addon
(`door_tools` for `addons/door_tools/door_tools.spk`,
`door_tools/gizmos` for another file of that addon).

`editor/` and `addons/` belong to the editor: their scripts are not
checked against the game API, games cannot attach them, and exports leave
both folders out of the game.

## Hooks

A plugin defines any of these functions; the editor calls them.

| Hook | When |
|------|------|
| `fn on_load()` | The plugin starts: the project opened, the file changed (hot reload), or it was enabled or restarted. Register menu items and commands here. |
| `fn on_unload()` | Before a reload, or when the plugin is disabled. |
| `fn on_selection_changed()` | The selection changed (read it with `editor.selection()`). |
| `fn on_scene_opened(path: str)` | Another scene was opened. |
| `fn on_scene_saved(path: str)` | The scene was saved to `path`. |
| `fn on_inspector(e: entity)` | The inspector shows entity `e` (every frame while it does). Draw a section with `gui.*`. |
| `fn on_draw_gizmos()` | Once a frame in edit mode. Draw lines with `gizmo.*`. |
| `fn run()` | Makes the plugin a *tool script*: listed under Tools > Run Tool and in the palette. |

Plugins keep their variables between calls while the editor runs (a tool's
settings, a counter). A reload starts them afresh.

## Menu items, commands and tools

`editor.add_menu_item("Submenu/Item", "function")` adds an item under the
Tools menu (`/` makes submenus); `editor.add_command("Label", "function")`
adds a command to the palette (Ctrl+Shift+P) only. Menu items are in the
palette too. The function must exist and take no parameters; that is checked
when you register it, so a typo stops the plugin at load with a clear error
instead of failing on the first click.

Menu items, commands and tools can have keyboard shortcuts: **Help →
Keyboard Shortcuts** lists them under **Editor plugins** (search finds them
like any command), and a key is recorded, added, moved and conflict-checked
exactly like a built-in command's. The keys are saved with your preferences
by plugin file and function, so they survive editor restarts and plugin
reloads, and the Tools menu shows them next to the item. A key whose plugin
is not running (deleted, stopped by an error) says so in the status bar.

Every call a user starts (a menu item, a command, a tool, a dialog button) is
**one undo step**, labelled after the plugin and the item
(`ring_tool: Spawn Ring`), however many entities it creates or changes.

## Inspector sections

`on_inspector(e)` describes a section with immediate-mode widgets. The
editor draws them as a card below the entity's components, and what the
user does with them comes back in the next call:

```spark
// addons/door_tools/door_tools.spk (shortened)
fn on_inspector(e: entity) {
    if not e.has_script("scripts/door.spk") {
        return
    }
    gui.section("Door")
    let open = e.get_bool("open")
    var action = "Open door"
    if open {
        action = "Close door"
    }
    if gui.button(action) {
        e.set_bool("open", not open)
    }
    let angle = e.get_float("open_angle")
    let edited = gui.float_field("Open angle", angle)
    if edited != angle {
        e.set_float("open_angle", edited)
    }
}
```

| Widget | Returns |
|--------|---------|
| `gui.section(title)` | Starts a new card (without it, the plugin's name is the title). |
| `gui.label(text)` | — |
| `gui.separator()` | — |
| `gui.button(label) -> bool` | `true` in the call after a click. |
| `gui.checkbox(label, value) -> bool` | The new value after the user ticks it, else `value`. |
| `gui.float_field(label, value) -> float` | The edited value when an edit ends (a whole drag is one edit), else `value`. |
| `gui.int_field(label, value) -> int` | Same, for integers. |
| `gui.text_field(label, value) -> str` | The edited text when the field loses focus, else `value`. |

Widgets are matched by section, label and position, so they need no ids.
`on_inspector` may change the scene only in a call that delivers a click or
an edit (one undo step, labelled after the widget); a plain redraw that
tries is an error. After such a call the editor draws the section again so
it shows the new state.

## Gizmos

`on_draw_gizmos()` runs once a frame in edit mode; the lines it draws are
shown in the scene view on top of the scene. It can only draw.

| Function | Draws |
|----------|-------|
| `gizmo.line(a: vec3, b: vec3, color: vec3)` | A line. |
| `gizmo.box(center: vec3, size: vec3, color: vec3)` | An axis-aligned box. |
| `gizmo.circle(center: vec3, radius: float, color: vec3)` | A horizontal circle. |

```spark
fn on_draw_gizmos() {
    for e in editor.selection() {
        if e.has_tag("spawner") {
            gizmo.circle(e.world_position, 5.0, vec3(0.3, 0.8, 1.0))
        }
    }
}
```

## API reference

### `editor`

| Function | Does |
|----------|------|
| `editor.log(text)`, `editor.warn(text)`, `editor.error(text)` | Writes to the Console (source: the plugin's file). `print` works too. |
| `editor.status(text)` | Shows a message in the status bar. |
| `editor.add_menu_item(path, function)` | Adds `Tools > path` (see above). |
| `editor.add_command(label, function)` | Adds a palette command. |
| `editor.selection() -> [entity]` | The selected entities. |
| `editor.selected() -> entity` | The primary selection (invalid when nothing is selected). |
| `editor.select(e)`, `editor.set_selection(es)`, `editor.clear_selection()` | Changes the selection. |
| `editor.message(title, text)` | Shows a message window. |
| `editor.confirm(title, text, function)` | Asks OK/Cancel; OK runs `function` (one undo step). |
| `editor.is_playing() -> bool` | Play mode is on. |
| `editor.scene_path() -> str` | The open scene's file. |

### `scene`

| Function | Does |
|----------|------|
| `scene.create(name) -> entity` | A new entity at the origin. |
| `scene.create_primitive(kind, name, position) -> entity` | A mesh entity: `cube`, `sphere`, `plane`, `cylinder`, `capsule`, `cone` or `wedge`. |
| `scene.instantiate(prefab, position) -> entity` | A linked instance of a `.prefab.ron`. |
| `scene.delete(e)` | Deletes an entity and its children. |
| `scene.find(name) -> entity` | The first entity with that exact name (invalid if none). |
| `scene.find_tagged(tag) -> [entity]` | Entities with a tag. |
| `scene.entities() -> [entity]` | Every entity, in id order. |

### Entities

Properties (read and write unless noted): `name`, `position`, `rotation`,
`scale`, `world_position` (read-only), `parent` (assign an invalid entity to
unparent; the world transform is kept), `active`, `active_in_hierarchy`
(read-only), `color` (the mesh's base colour), `id` (read-only).

Methods: `e.valid()` (the entity exists in the edited scene), `e.children()`,
`e.has_tag(t)`, `e.add_tag(t)`, `e.remove_tag(t)`, `e.has_script(path)`,
`e.add_script(path)`, and the exported fields of the entity's scripts as the
inspector edits them: `e.get_float(name)`, `e.get_int`, `e.get_bool`,
`e.get_str`, `e.set_float(name, v)`, `e.set_int`, `e.set_bool`,
`e.set_str`. Field names and types are checked against the scripts'
`export var`s.

### `assets`

| Function | Does |
|----------|------|
| `assets.exists(path) -> bool` | A project file exists. |
| `assets.list(folder) -> [str]` | Project files under a folder (`""` for all), sorted. |
| `assets.read_text(path) -> str` | Reads a text file of the project. |
| `assets.write_text(path, text)` | Writes a text file of the project (atomically), from a menu item, command, tool, event hook or inspector widget. Not undoable. |

Paths are project paths (`data/waves.json`); `..`, absolute paths and hidden
folders are refused, and so are the open scene and `ember.project.ron`
(change the scene through `scene` and entities).

## Safety: what a plugin cannot do

Plugins run inside the editor, so the editor keeps them from damaging your
work:

* **Changes are undoable.** Everything a call changes in the scene is one
  undo step. Nothing else in the scene can change without going through the
  API.
* **Errors undo the call and stop the plugin.** A runtime error (an index
  out of range, an invalid entity, a wrong field type) rolls back what the
  call already changed, writes the error with its line to the Console and
  stops the plugin: its menu items, hooks and sections are gone until its
  file changes or you restart it in Project Settings. Other plugins go on.
* **Endless loops end.** Every call has an instruction budget (generous for
  menu items and tools, smaller for hooks that run every frame); a call that
  exceeds it fails like any error.
* **Edit mode only.** Plugins change the scene only in edit mode; in play
  mode menu items refuse, and hooks and inspector sections pause.
* **Draw-only calls.** `on_load`, `on_unload`, `on_draw_gizmos` and an
  `on_inspector` redraw cannot change the scene (opening a project never
  edits it).
* **Checked input.** Entities must exist, numbers must be finite, texts are
  bounded, files stay inside the project.
* **No coroutines.** `wait` and `start` are game features; the editor has no
  frames to resume them in, so plugins that use them do not load.

## Hot reload, enabling and disabling

Saving a plugin (in the script editor or any other program) reloads it:
`on_unload` runs on the old version, `on_load` on the new one. Changing a
module it imports reloads it too. New files start, deleted ones stop.
Errors show in the Console and next to the plugin in Project Settings, and
the script editor checks plugin files against the editor API.

**Project Settings > Plugins** lists every plugin with its state
(running, disabled, does not compile, stopped) and lets you turn each on or
off (remembered for this project in `.ember/plugins.json`) or restart it.
Tools > Reload Editor Plugins restarts them all.

## Automation

Everything above is reachable over JSON-RPC (`plugin.list`, `plugin.run`,
`plugin.inspector`, `plugin.set_enabled`, `plugin.reload`, `plugin.dialogs`,
`plugin.answer`; see [rpc.md](rpc.md#editor-plugins)), so agents and tests
can run tools and press inspector buttons exactly like a user.

## Limits

| Limit | Value |
|-------|-------|
| Plugins per project | 128 |
| Menu items and commands per plugin | 256 |
| Widgets per inspector call | 512 (32 sections) |
| Gizmo lines per plugin per frame | 20,000 |
| Entities created per call | 100,000 |
| Plugin file size | 1 MiB |
| Text read or written | 4 MiB |
| Open dialogs | 16 |
