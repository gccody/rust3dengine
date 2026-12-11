# Ember Spark

Support for **Spark** (`.spk`), the scripting language of the Ember game engine:

* syntax highlighting, bracket matching, comment toggling and indentation;
* errors and warnings **as you type**, from the same checker the Ember editor uses (it knows
  the engine API, your project's scripts and their `import`s), with **quick fixes** ("Change to
  `speed`", "Remove the unused statement");
* **completion** of keywords, your names, struct fields and methods, and the whole engine API
  (`world.`, `input.`, `audio.`, `self.`) with signatures and documentation;
* **hover**, **go to definition** (F12, into imported modules), **find all references**
  (Shift+F12), **rename** across the project (F2; refused when the result would not compile),
  **outline** and breadcrumbs, **Go to Symbol in Workspace** (Ctrl+T), **signature help** and
  **Format Document**.

## Requirements

The language features run in the Ember editor's language server (`ember-editor lsp`). The
extension finds it by itself when:

* you have started the Ember editor on this computer at least once (it registers itself), or
* `ember-editor` is on your `PATH`.

Otherwise set **Ember › Server: Path** (`ember.server.path`) to the `ember-editor` program
(`ember-editor.exe` on Windows) of your Ember installation.

Open your project's folder (the one with `ember.project.ron`) so imports resolve like in the
engine. **Ember: Show Spark Language Server Output** shows the server's log;
**Ember: Restart Spark Language Server** restarts it.

To open scripts here from Ember, choose *Visual Studio Code* under *Preferences → External script
editor*.
