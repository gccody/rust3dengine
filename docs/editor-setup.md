# Writing Spark in your own code editor

Ember's built-in script editor knows Spark, but many people prefer the editor they already
use. Ember ships a **language server** for Spark, so any editor that speaks the Language
Server Protocol (LSP) gets the same help as the built-in one:

* errors and warnings **as you type**, from the checker the engine uses (it knows the engine
  API, your project's scripts and their `import`s), with **quick fixes**;
* **completion** of keywords, your names, struct fields and methods and the engine API
  (`world.`, `input.`, `self.`) with signatures and documentation;
* **hover**, **go to definition** (into imported modules), **find references**, **rename**
  across the project (refused when the result would not compile), **document outline**,
  **workspace symbols**, **signature help** and **formatting**.

To open scripts in your editor from Ember (double-clicking a script in Assets, the
inspector's script button, a click on an error), choose it under
**Preferences → External script editor**.

## The server

The server is the Ember editor program started with `lsp`:

```sh
ember-editor lsp          # speaks LSP on stdin/stdout (--stdio is accepted and ignored)
```

Use the full path of the `ember-editor` program (`ember-editor.exe` on Windows) of your Ember
installation if it is not on your `PATH`. Each time the Ember editor starts it writes that path
into `language-server.json` in its settings folder
(`~/.config/ember/` on Linux, `~/Library/Application Support/Ember/` on macOS,
`%APPDATA%\Ember\` on Windows), so you can look it up there.

The server finds the project of a script by looking for `ember.project.ron` in the script's
folder and its parents; open the project folder (the one with `ember.project.ron`) as your
workspace so `import`s resolve like in the engine. A script outside any project is still
checked, with the default project settings. Scripts you have open but not saved are used in
place of the files on disk, so an edit to an imported module shows up in the scripts that
import it right away.

Formatting re-indents with four spaces per level and tidies blank lines and trailing spaces;
it never changes anything but whitespace, and it leaves a script with syntax errors alone.

## Visual Studio Code, VSCodium and Cursor

Install the **Ember Spark** extension; it brings highlighting, the language server and the
settings below.

* From Ember: **Preferences → External script editor**, pick your editor, then
  **Install the Spark extension**.
* From an Ember download: `editors/ember-spark-<version>.vsix`, installed with
  **Extensions → … → Install from VSIX…** or `code --install-extension <file>.vsix`.
* From a source checkout: `ember-editor vscode-extension --out <folder>` writes the `.vsix`
  (or run `python3 editors/vscode/package.py`).

The extension finds the server by itself once the Ember editor has run on this computer, or
when `ember-editor` is on your `PATH`; otherwise set **Ember › Server: Path**
(`ember.server.path`). See `editors/vscode/README.md`.

## Neovim (0.11 or newer)

In `init.lua`:

```lua
vim.filetype.add({ extension = { spk = "spark" } })

vim.lsp.config("spark", {
  cmd = { "ember-editor", "lsp" },
  filetypes = { "spark" },
  root_markers = { "ember.project.ron", ".git" },
})
vim.lsp.enable("spark")

-- Comments for gc and friends.
vim.api.nvim_create_autocmd("FileType", {
  pattern = "spark",
  callback = function() vim.bo.commentstring = "// %s" end,
})
```

Format with `vim.lsp.buf.format()`; quick fixes are code actions (`gra` by default).
With older Neovim and `nvim-lspconfig`, register the same command, filetype and root
markers through `require("lspconfig.configs")`.

## Helix

In `~/.config/helix/languages.toml`:

```toml
[language-server.ember-spark]
command = "ember-editor"
args = ["lsp"]

[[language]]
name = "spark"
scope = "source.spark"
file-types = ["spk"]
roots = ["ember.project.ron"]
comment-token = "//"
block-comment-tokens = { start = "/*", end = "*/" }
indent = { tab-width = 4, unit = "    " }
language-servers = ["ember-spark"]
```

Helix highlights with tree-sitter grammars and there is no Spark grammar yet, so scripts are
not coloured; every language feature above works.

## Zed

Zed adds languages and language servers only through Zed extensions, and there is no Ember
extension for Zed yet. Zed works as the external script editor (it is detected
automatically), without Spark language features.

## JetBrains IDEs (Rider, IntelliJ IDEA, CLion, …)

1. Install the **LSP4IJ** plugin (Settings → Plugins → Marketplace).
2. Settings → Languages & Frameworks → Language Servers → **+**:
   * Server: name `Ember Spark`, command `ember-editor lsp`;
   * Mappings → File name patterns: `*.spk`, language id `spark`.
3. For highlighting, Settings → Editor → TextMate Bundles → **+** and choose the
   `editors/vscode` folder of a source checkout (or the folder you unpack the `.vsix` into;
   the bundle is its `extension` folder).

## Sublime Text

1. Install the **LSP** package (Package Control).
2. Save this as `Packages/User/Spark.sublime-syntax` for the file type and basic colours:

   ```yaml
   %YAML 1.2
   ---
   name: Spark
   file_extensions: [spk]
   scope: source.spark
   contexts:
     main:
       - match: '//.*$'
         scope: comment.line.double-slash.spark
       - match: '/\*'
         push:
           - meta_scope: comment.block.spark
           - match: '\*/'
             pop: true
       - match: '"'
         push:
           - meta_scope: string.quoted.double.spark
           - match: '\\.'
             scope: constant.character.escape.spark
           - match: '"'
             pop: true
       - match: '\b(fn|let|var|const|export|if|else|while|for|in|match|return|break|continue|struct|enum|import|as)\b'
         scope: keyword.control.spark
       - match: '\b(and|or|not)\b'
         scope: keyword.operator.word.spark
       - match: '\b(true|false|self)\b'
         scope: constant.language.spark
       - match: '\b(int|float|bool|str|vec2|vec3|quat|entity)\b'
         scope: storage.type.spark
       - match: '\b[0-9][0-9_]*(\.[0-9_]+)?\b'
         scope: constant.numeric.spark
   ```

3. Preferences → Package Settings → LSP → Settings:

   ```json
   {
     "clients": {
       "ember-spark": {
         "enabled": true,
         "command": ["ember-editor", "lsp"],
         "selector": "source.spark"
       }
     }
   }
   ```

## Emacs (eglot, Emacs 29 or newer)

```elisp
(define-derived-mode spark-mode prog-mode "Spark"
  (setq-local comment-start "// ")
  (setq-local tab-width 4))
(add-to-list 'auto-mode-alist '("\\.spk\\'" . spark-mode))
(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs '(spark-mode . ("ember-editor" "lsp"))))
(add-hook 'spark-mode-hook #'eglot-ensure)
```

## Other editors

Any LSP client works: run `ember-editor lsp` over stdio for `*.spk` files with the language
id `spark` and `ember.project.ron` as the root marker. The server supports full and
incremental document sync and UTF-8 or UTF-16 positions.

## When something is off

* **No errors or completion at all**: the client cannot start the server. Run
  `ember-editor lsp` in a terminal; it should wait silently for input (Ctrl+C to quit).
  If the command is not found, use the full path from `language-server.json`.
* **Imports are not found**: open the project folder, not a single script, and check that
  `ember.project.ron` is in it.
* The server logs to standard error; most clients show it in their LSP log
  (VS Code: **Ember: Show Spark Language Server Output**).
