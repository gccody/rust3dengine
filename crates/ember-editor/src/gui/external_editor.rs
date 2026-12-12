//! Opening scripts in an external code editor (VS Code, Rider, …).
//!
//! Many developers keep their own editor for code. With the preference on,
//! the places where a person opens a script — double-clicking it in the
//! Assets panel, the inspector's script button, a click on an error in the
//! console or in the Play-with-errors list — launch that editor at the
//! right line instead of Ember's built-in one. The script debugger still
//! uses the built-in editor (breakpoints and the execution line live
//! there).
//!
//! Editors installed on the machine are found by looking for their
//! programs on `PATH` ([`detect`]) and offered first in Preferences; editors
//! that run in a terminal (Neovim, Vim, Helix, …) are offered inside the
//! first terminal emulator found. While a script is open in the external
//! editor, the editor notices when that program saves it
//! ([`ExternalWatch`]): the script is checked and the result reported in
//! the console, a clean built-in tab of it reloads, and a built-in tab with
//! unsaved edits shows its conflict banner (Reload from disk / Keep my
//! version) instead of losing either version.
//!
//! The editor is described by a command line template. It is split into a
//! program and arguments (quotes group words) *before* the placeholders
//! are filled in, and run directly without a shell, so a file name with
//! spaces or shell characters stays one argument and is never interpreted.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use egui::{RichText, Ui};
use serde::{Deserialize, Serialize};

use super::state::UiState;
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;

/// Longest command template accepted (the preferences file is editable).
const MAX_COMMAND_LEN: usize = 1024;

/// Ready-made command lines for common editors: (name, template).
pub const PRESETS: &[(&str, &str)] = &[
    ("Visual Studio Code", "code --goto {file}:{line}:{col}"),
    ("VSCodium", "codium --goto {file}:{line}:{col}"),
    ("Cursor", "cursor --goto {file}:{line}:{col}"),
    (
        "JetBrains Rider",
        "rider --line {line} --column {col} {file}",
    ),
    ("Sublime Text", "subl {file}:{line}:{col}"),
    ("Zed", "zed {file}:{line}:{col}"),
    ("Kate", "kate --line {line} --column {col} {file}"),
    ("Notepad++", "notepad++ -n{line} -c{col} {file}"),
];

/// An editor [`detect`] looks for.
#[derive(Clone, Copy, Debug)]
pub struct KnownEditor {
    /// Display name.
    pub name: &'static str,
    /// Program names to look for on `PATH`, in order of preference.
    pub programs: &'static [&'static str],
    /// The arguments after the program (see [`ExternalEditorPrefs::command`]).
    pub args: &'static str,
    /// It runs inside a terminal (opened in a terminal emulator).
    pub terminal: bool,
}

const fn gui(
    name: &'static str,
    programs: &'static [&'static str],
    args: &'static str,
) -> KnownEditor {
    KnownEditor {
        name,
        programs,
        args,
        terminal: false,
    }
}

const fn tui(
    name: &'static str,
    programs: &'static [&'static str],
    args: &'static str,
) -> KnownEditor {
    KnownEditor {
        name,
        programs,
        args,
        terminal: true,
    }
}

/// Code editors found by [`detect`], in the order they are offered.
pub const KNOWN_EDITORS: &[KnownEditor] = &[
    gui(
        "Visual Studio Code",
        &["code"],
        "--goto {file}:{line}:{col}",
    ),
    gui("VSCodium", &["codium"], "--goto {file}:{line}:{col}"),
    gui("Cursor", &["cursor"], "--goto {file}:{line}:{col}"),
    gui("Zed", &["zed", "zeditor", "zedit"], "{file}:{line}:{col}"),
    gui(
        "Sublime Text",
        &["subl", "sublime_text"],
        "{file}:{line}:{col}",
    ),
    gui(
        "JetBrains Rider",
        &["rider", "rider.sh"],
        "--line {line} --column {col} {file}",
    ),
    gui("Kate", &["kate"], "--line {line} --column {col} {file}"),
    gui("KWrite", &["kwrite"], "--line {line} --column {col} {file}"),
    gui("gedit", &["gedit"], "+{line}:{col} {file}"),
    gui("GVim", &["gvim"], "--remote-silent +{line} {file}"),
    gui("Emacs", &["emacs"], "+{line}:{col} {file}"),
    gui("Notepad++", &["notepad++"], "-n{line} -c{col} {file}"),
    tui("Neovim", &["nvim"], "+{line} {file}"),
    tui("Vim", &["vim"], "+{line} {file}"),
    tui("Helix", &["hx", "helix"], "{file}:{line}:{col}"),
    tui("Micro", &["micro"], "+{line}:{col} {file}"),
    tui("nano", &["nano"], "+{line},{col} {file}"),
];

/// Terminal emulators a terminal editor is opened in: (program, words
/// before the editor's command).
pub const TERMINALS: &[(&str, &str)] = &[
    ("kitty", "kitty"),
    ("wezterm", "wezterm start --"),
    ("alacritty", "alacritty -e"),
    ("foot", "foot"),
    ("ghostty", "ghostty -e"),
    ("konsole", "konsole -e"),
    ("gnome-terminal", "gnome-terminal --"),
    ("xfce4-terminal", "xfce4-terminal -x"),
    ("x-terminal-emulator", "x-terminal-emulator -e"),
    ("xterm", "xterm -e"),
    ("wt", "wt"),
];

/// An installed editor and the command line that opens a file in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedEditor {
    /// Display name (`"Neovim (in kitty)"`).
    pub name: String,
    /// Command template (see [`ExternalEditorPrefs::command`]).
    pub command: String,
    /// Where the editor's program was found.
    pub program: PathBuf,
}

/// File name endings tried for a program name (`.exe` and friends on
/// Windows).
fn program_suffixes() -> &'static [&'static str] {
    if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    }
}

/// Is `path` a file this user can run?
fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    // Elsewhere every file can be run (Windows picks programs by suffix).
    #[cfg(not(unix))]
    let runnable = true;
    #[cfg(unix)]
    let runnable = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    };
    meta.is_file() && runnable
}

/// Where `program` is in the folders `dirs` (the first match).
pub fn find_program(program: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().find_map(|d| {
        program_suffixes()
            .iter()
            .map(|s| d.join(format!("{program}{s}")))
            .find(|p| is_executable(p))
    })
}

/// Most `PATH` folders searched (the variable could be anything).
const MAX_PATH_DIRS: usize = 128;

/// The code editors installed on this machine: every [`KNOWN_EDITORS`]
/// entry whose program is in a folder of `path_var` (the `PATH`
/// environment variable), terminal editors inside the first
/// [`TERMINALS`] entry found. Only file names are tested (no program is
/// started), so this is cheap enough to run when Preferences opens.
pub fn detect(path_var: Option<&OsStr>) -> Vec<DetectedEditor> {
    let dirs: Vec<PathBuf> = path_var
        .map(|p| {
            std::env::split_paths(p)
                .filter(|d| d.is_absolute())
                .take(MAX_PATH_DIRS)
                .collect()
        })
        .unwrap_or_default();
    let terminal = TERMINALS
        .iter()
        .find_map(|(prog, prefix)| find_program(prog, &dirs).map(|_| (*prog, *prefix)));
    let mut out = Vec::new();
    for e in KNOWN_EDITORS {
        let Some((prog, path)) = e
            .programs
            .iter()
            .find_map(|p| find_program(p, &dirs).map(|path| (*p, path)))
        else {
            continue;
        };
        let (name, command) = if e.terminal {
            let Some((term, prefix)) = terminal else {
                continue;
            };
            (
                format!("{} (in {term})", e.name),
                format!("{prefix} {prog} {}", e.args),
            )
        } else {
            (e.name.to_string(), format!("{prog} {}", e.args))
        };
        out.push(DetectedEditor {
            name,
            command,
            program: path,
        });
    }
    out
}

/// External editor preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalEditorPrefs {
    /// Open scripts in the external editor instead of the built-in one.
    pub enabled: bool,
    /// Command line: the program and its arguments, where `{file}`,
    /// `{line}`, `{col}` and `{project}` are replaced (the file is added at
    /// the end when the template does not mention it).
    pub command: String,
}

impl Default for ExternalEditorPrefs {
    fn default() -> Self {
        Self {
            enabled: false,
            command: PRESETS[0].1.to_string(),
        }
    }
}

impl ExternalEditorPrefs {
    /// Repairs a hand-edited value: control characters removed, length
    /// bounded, an empty command reset to the default.
    pub fn sanitize(&mut self) {
        let mut c: String = self.command.chars().filter(|c| !c.is_control()).collect();
        if c.len() > MAX_COMMAND_LEN {
            let mut cut = MAX_COMMAND_LEN;
            while !c.is_char_boundary(cut) {
                cut -= 1;
            }
            c.truncate(cut);
        }
        if c.trim().is_empty() {
            c = Self::default().command;
        }
        self.command = c;
    }
}

/// Splits a command line into words: whitespace separates, single or
/// double quotes group (a backslash escapes a quote or a backslash inside
/// double quotes).
pub fn split_command(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if matches!(chars.peek(), Some('"' | '\\')) => {
                            if let Some(n) = chars.next() {
                                cur.push(n);
                            }
                        }
                        Some(ch) => cur.push(ch),
                        None => return Err("a double quote is not closed".into()),
                    }
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(ch) => cur.push(ch),
                        None => return Err("a single quote is not closed".into()),
                    }
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

/// The program and arguments that open `file` at `line`:`col` (1-based)
/// with the editor `template`.
pub fn build_command(
    template: &str,
    file: &Path,
    line: usize,
    col: usize,
    project: &Path,
) -> Result<(String, Vec<String>), String> {
    let words = split_command(template)?;
    let Some((program, args)) = words.split_first() else {
        return Err("the external editor command is empty".into());
    };
    if program.contains("{file}") {
        return Err("the command must start with the editor program".into());
    }
    let file_s = file.display().to_string();
    let project_s = project.display().to_string();
    let fill = |w: &str| {
        w.replace("{file}", &file_s)
            .replace("{line}", &line.max(1).to_string())
            .replace("{col}", &col.max(1).to_string())
            .replace("{project}", &project_s)
    };
    let mut out: Vec<String> = args.iter().map(|a| fill(a)).collect();
    if !args.iter().any(|a| a.contains("{file}")) {
        out.push(file_s.clone());
    }
    Ok((fill(program), out))
}

/// Waits for a started program on a background thread, so it does not stay
/// behind as a zombie process once it exits (dropping a `Child` never
/// collects its exit status). The editor does not wait for the program;
/// the returned handle finishes once it has been collected.
pub fn reap(mut child: std::process::Child) -> Option<std::thread::JoinHandle<()>> {
    let spawned = std::thread::Builder::new()
        .name("reap-child".into())
        .spawn(move || {
            let _ = child.wait();
        });
    match spawned {
        Ok(h) => Some(h),
        Err(e) => {
            log::warn!("cannot watch a started program: {e}");
            None
        }
    }
}

fn spawn(program: &str, args: &[String], dir: &Path) -> std::io::Result<()> {
    let run = |prog: &str| {
        std::process::Command::new(prog)
            .args(args)
            .current_dir(dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|child| {
                reap(child);
            })
    };
    match run(program) {
        // Windows editors often install a `code.cmd`-style launcher that
        // process creation does not find by its bare name.
        Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::NotFound => {
            run(&format!("{program}.cmd"))
        }
        r => r,
    }
}

/// Scripts open in the external editor at most (the oldest is forgotten).
const MAX_WATCHED: usize = 64;
/// Largest script read to check it after an external save.
const MAX_CHECK_BYTES: u64 = 4 * 1024 * 1024;

/// Scripts opened in the external editor this session and their
/// modification times, so the editor learns when that program saves one
/// (see the module docs). Checked with the other disk checks, about once a
/// second.
#[derive(Clone, Debug, Default)]
pub struct ExternalWatch {
    files: BTreeMap<String, Option<SystemTime>>,
    order: Vec<String>,
}

/// What [`ExternalWatch::poll`] found about one saved script.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalSave {
    /// Project-relative path.
    pub path: String,
    /// The script's errors and warnings after the save.
    pub diagnostics: Vec<ember_runtime::scripts::ScriptDiagnostic>,
}

impl ExternalWatch {
    /// Starts (or keeps) watching `path`, as it is on disk now.
    pub fn watch(&mut self, core: &EditorCore, path: &str) {
        let now = file_mtime(core, path);
        if self.files.insert(path.to_string(), now).is_none() {
            self.order.push(path.to_string());
            if self.order.len() > MAX_WATCHED {
                let old = self.order.remove(0);
                self.files.remove(&old);
            }
        }
    }

    /// Is `path` watched?
    pub fn watches(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    /// The watched scripts that changed on disk since the last poll, each
    /// checked (compiled and linted) as it is now. A deleted script is
    /// forgotten.
    pub fn poll(&mut self, core: &EditorCore) -> Vec<ExternalSave> {
        let mut out = Vec::new();
        let mut gone = Vec::new();
        for (path, seen) in self.files.iter_mut() {
            let file = core.project_dir.join(path);
            let Ok(meta) = std::fs::metadata(&file) else {
                gone.push(path.clone());
                continue;
            };
            let now = meta.modified().ok();
            if now == *seen {
                continue;
            }
            *seen = now;
            if meta.len() > MAX_CHECK_BYTES {
                continue;
            }
            let Ok(source) = std::fs::read_to_string(&file) else {
                continue;
            };
            out.push(ExternalSave {
                diagnostics: core.lint_script_source(path, &source),
                path: path.clone(),
            });
        }
        for p in gone {
            self.files.remove(&p);
            self.order.retain(|o| o != &p);
        }
        out
    }
}

fn file_mtime(core: &EditorCore, path: &str) -> Option<SystemTime> {
    std::fs::metadata(core.project_dir.join(path))
        .and_then(|m| m.modified())
        .ok()
}

/// Reports scripts the external editor saved: one console line each with
/// the check's result (errors and warnings follow as clickable lines, see
/// [`EditorCore::report_script_problems`]: listed once, gone once fixed),
/// and the status bar. Built-in tabs of those scripts are handled by the
/// script editor's disk check (a clean tab reloads, an edited one shows
/// its conflict banner); the status says so for an edited one.
pub fn report_external_saves(core: &mut EditorCore, ui: &mut UiState) {
    let saves = ui.external_watch.poll(core);
    for save in saves {
        let path = &save.path;
        let summary = super::script_diagnostics::summary(&save.diagnostics);
        let errors = save.diagnostics.iter().any(|d| d.is_error());
        let msg = format!("{path} saved in the external editor: {summary}");
        // The event itself is news, not a problem: the problems follow as
        // their own lines and leave the console once fixed.
        core.log.info("editor", msg.clone());
        core.report_script_problems(path, &save.diagnostics);
        let edited = ui.scripts.get(path).is_some_and(|d| d.dirty());
        if edited {
            ui.toast(
                ember_runtime::LogLevel::Warn,
                format!(
                    "{path} was saved in the external editor while its tab here has unsaved edits: choose Reload from disk or Keep my version in the tab"
                ),
            );
        } else if errors {
            ui.error(msg);
        } else {
            ui.status(msg);
        }
    }
}

/// Opens a script for editing where the user wants it: the external editor
/// when one is configured (falling back to the built-in editor, with an
/// error, when it cannot be started), the built-in editor otherwise.
pub fn open_script(
    core: &mut EditorCore,
    ui: &mut UiState,
    path: &str,
    at: Option<(usize, usize)>,
) {
    if !ui.prefs.external_editor.enabled {
        super::script_editor::open_at(core, ui, path, at);
        return;
    }
    let rel = match ember_runtime::core::assets::normalize_path(path) {
        Ok(p) => p,
        Err(e) => {
            ui.error(format!("Cannot open {path}: {e}"));
            return;
        }
    };
    let file = core.project_dir.join(&rel);
    let (line, col) = at.unwrap_or((1, 1));
    let result = build_command(
        &ui.prefs.external_editor.command,
        &file,
        line,
        col,
        &core.project_dir,
    )
    .and_then(|(program, args)| {
        spawn(&program, &args, &core.project_dir)
            .map(|()| program.clone())
            .map_err(|e| format!("cannot start `{program}`: {e}"))
    });
    match result {
        Ok(program) => {
            ui.external_watch.watch(core, &rel);
            if ui.scripts.get(&rel).is_some_and(|d| d.dirty()) {
                ui.toast(
                    ember_runtime::LogLevel::Warn,
                    format!(
                        "{rel} has unsaved edits in the built-in editor. Save or discard them first: when {program} saves the file, the tab shows a conflict"
                    ),
                );
            }
            ui.status(format!("Opened {rel} in {program}"));
        }
        Err(e) => {
            ui.error(format!(
                "External editor: {e}. Opened {rel} in the built-in editor instead (Preferences → External script editor)."
            ));
            super::script_editor::open_at(core, ui, &rel, at);
        }
    }
}

/// The "External script editor" section of the Preferences window; returns
/// whether a preference changed.
pub fn prefs_section(u: &mut Ui, ui: &mut UiState) -> bool {
    let mut changed = false;
    let detected = ui
        .detected_editors
        .get_or_insert_with(|| detect(std::env::var_os("PATH").as_deref()))
        .clone();
    let p = &mut ui.prefs.external_editor;
    u.label(RichText::new("External script editor").color(PALETTE.text_dim));
    changed |= widgets::bool_row(u, "Open scripts externally", &mut p.enabled);
    let mut rescan = false;
    u.add_enabled_ui(p.enabled, |u| {
        widgets::row(u, "Editor", |u| {
            let current = choice_name(&p.command, &detected);
            egui::ComboBox::from_id_salt("external_editor_preset")
                .selected_text(current)
                .truncate()
                .show_ui(u, |u| {
                    if !detected.is_empty() {
                        u.label(RichText::new("Installed").small().color(PALETTE.text_dim));
                    }
                    for d in &detected {
                        if u
                            .selectable_label(p.command == d.command, &d.name)
                            .on_hover_text(d.program.display().to_string())
                            .clicked()
                        {
                            p.command = d.command.clone();
                            changed = true;
                        }
                    }
                    u.label(RichText::new("Presets").small().color(PALETTE.text_dim));
                    for (name, template) in PRESETS {
                        if u.selectable_label(p.command == *template, *name).clicked() {
                            p.command = template.to_string();
                            changed = true;
                        }
                    }
                });
            rescan = u
                .small_button("Rescan")
                .on_hover_text("Look for installed editors again")
                .clicked();
        });
        if detected.is_empty() {
            widgets::hint(
                u,
                "No known code editor was found on PATH; pick a preset or type the command.",
            );
        }
        widgets::row(u, "Command", |u| {
            if u.add(
                egui::TextEdit::singleline(&mut p.command)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY),
            )
            .changed()
            {
                changed = true;
            }
        });
        let problem = split_command(&p.command)
            .err()
            .or_else(|| p.command.trim().is_empty().then(|| "enter a command".to_string()));
        match problem {
            Some(e) => {
                u.label(RichText::new(e).small().color(PALETTE.error));
            }
            None => widgets::hint(
                u,
                "{file}, {line}, {col} and {project} are replaced. Assets double-click, the inspector's script button and console errors open here; the debugger keeps the built-in editor.",
            ),
        }
    });
    language_support(u, ui);
    if rescan {
        ui.detected_editors = None;
    }
    changed
}

/// Programs of the editors the Ember Spark VS Code extension installs into
/// (compared with the command's program file name, lowercase, without
/// `.exe`/`.cmd`).
pub const VSCODE_FAMILY: &[&str] = &["code", "code-insiders", "codium", "cursor", "windsurf"];

/// The program of `command` when it is an editor of [`VSCODE_FAMILY`]
/// (the extension can be installed into it), as written in the command.
pub fn vscode_program(command: &str) -> Option<String> {
    let words = split_command(command).ok()?;
    let program = words.first()?;
    let stem = Path::new(program)
        .file_stem()?
        .to_str()?
        .to_ascii_lowercase();
    VSCODE_FAMILY
        .contains(&stem.as_str())
        .then(|| program.clone())
}

/// Writes the Ember Spark extension into `dir` and installs it into the
/// VS Code-family editor `program` (`<program> --install-extension <vsix>
/// --force`). Blocks until the editor's command line finishes; returns
/// the message to show.
///
/// # Errors
/// The extension could not be written, the program could not be started,
/// or it reported a failure (its last error line is included).
pub fn install_extension(program: &str, dir: &Path) -> Result<String, String> {
    let vsix = crate::lsp::vsix::write_vsix(dir)
        .map_err(|e| format!("could not write the extension into {}: {e}", dir.display()))?;
    let run = |prog: &str| {
        std::process::Command::new(prog)
            .arg("--install-extension")
            .arg(&vsix)
            .arg("--force")
            .stdin(std::process::Stdio::null())
            .output()
    };
    let output = match run(program) {
        // `code.cmd`-style launchers on Windows (see `spawn`).
        Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::NotFound => {
            run(&format!("{program}.cmd"))
        }
        r => r,
    }
    .map_err(|e| format!("could not run {program}: {e}"))?;
    if output.status.success() {
        Ok(format!(
            "Installed the Ember Spark extension ({}) in {program}. Reload its window if it is open.",
            crate::lsp::vsix::version()
        ))
    } else {
        let err = String::from_utf8_lossy(&output.stderr);
        let out = String::from_utf8_lossy(&output.stdout);
        let line = err
            .lines()
            .chain(out.lines())
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .unwrap_or("no message")
            .chars()
            .take(300)
            .collect::<String>();
        Err(format!(
            "{program} could not install the extension ({}): {line}. Install {} by hand with Extensions → Install from VSIX…",
            output.status,
            vsix.display()
        ))
    }
}

/// An extension install running in the background (started from
/// Preferences), and the result of the last one.
#[derive(Debug, Default)]
pub struct ExtensionInstall {
    running: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// The last result (`Ok` message or error), shown under the button.
    pub last: Option<Result<String, String>>,
}

impl ExtensionInstall {
    /// Whether an install is running.
    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    /// Starts installing the extension into `program` on a background
    /// thread (the editor's command line takes seconds); the extension
    /// file is written into `dir`. Does nothing while one is running.
    pub fn start(&mut self, program: String, dir: PathBuf) {
        if self.running.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("install-extension".into())
            .spawn(move || {
                let _ = tx.send(install_extension(&program, &dir));
            });
        match spawned {
            Ok(_) => {
                self.running = Some(rx);
                self.last = None;
            }
            Err(e) => self.last = Some(Err(format!("could not start the install: {e}"))),
        }
    }

    /// Collects a finished install; returns its result once.
    pub fn poll(&mut self) -> Option<Result<String, String>> {
        let rx = self.running.as_ref()?;
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("the install stopped unexpectedly".to_string())
            }
        };
        self.running = None;
        self.last = Some(result.clone());
        Some(result)
    }
}

/// Where Preferences writes the extension before installing it: the
/// editor's settings folder, or the temporary folder without one.
fn extension_dir() -> PathBuf {
    super::config_dir()
        .map(|d| d.join("editors"))
        .unwrap_or_else(|| std::env::temp_dir().join("ember-editors"))
}

/// The command line of the Spark language server of this editor program
/// (shown in Preferences for editors set up by hand).
pub fn server_command_line() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "ember-editor".into());
    if exe.contains(' ') {
        format!("\"{exe}\" lsp")
    } else {
        format!("{exe} lsp")
    }
}

/// The "Language support" rows of the external editor preferences: an
/// install button for VS Code-family editors, the setup guide and the
/// server command for the others.
fn language_support(u: &mut Ui, ui: &mut UiState) {
    if let Some(result) = ui.extension_install.poll() {
        match result {
            Ok(m) => ui.status(m),
            Err(e) => ui.error(e),
        }
    }
    let command = ui.prefs.external_editor.command.clone();
    let program = vscode_program(&command);
    widgets::row(u, "Language support", |u| {
        if let Some(program) = &program {
            let running = ui.extension_install.running();
            let label = if running {
                "Installing…"
            } else {
                "Install the Spark extension"
            };
            if u.add_enabled(!running, egui::Button::new(label))
                .on_hover_text(format!(
                    "Installs Ember Spark (errors as you type, completion, go to definition, rename, formatting) into {program}"
                ))
                .clicked()
            {
                ui.extension_install.start(program.clone(), extension_dir());
            }
            if running {
                u.spinner();
                u.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(200));
            }
        }
        if u.button("Setup guide")
            .on_hover_text("How to get Spark errors, completion and navigation in VS Code, Neovim, Helix, JetBrains IDEs, Sublime Text and Emacs")
            .clicked()
        {
            super::doc_viewer::open(ui, "editor-setup.md");
            // The guide opens in its own window; the modal Preferences
            // would cover it (closing saves like Done).
            if ui.dialog == Some(super::state::Dialog::Preferences) {
                ui.dialog = None;
                ui.prefs_save_now |= ui.prefs_dirty;
            }
        }
    });
    match &ui.extension_install.last {
        Some(Ok(m)) => {
            u.label(RichText::new(m).small().color(PALETTE.text_dim));
        }
        Some(Err(e)) => {
            u.label(RichText::new(e).small().color(PALETTE.error));
        }
        None if program.is_some() => widgets::hint(
            u,
            "The extension gives this editor the built-in editor's errors, completion and navigation for Spark.",
        ),
        None => {
            widgets::hint(
                u,
                "Editors that speak the Language Server Protocol get Spark errors, completion and navigation from this server:",
            );
            let line = server_command_line();
            u.add(
                egui::TextEdit::singleline(&mut line.as_str())
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY),
            );
        }
    }
}

/// The name shown for a command: an installed editor's, a preset's, or
/// "Custom".
pub fn choice_name<'a>(command: &str, detected: &'a [DetectedEditor]) -> &'a str {
    detected
        .iter()
        .find(|d| d.command == command)
        .map(|d| d.name.as_str())
        .or_else(|| PRESETS.iter().find(|(_, t)| *t == command).map(|(n, _)| *n))
        .unwrap_or("Custom")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake program in `dir` (executable on Unix).
    fn fake_program(dir: &Path, name: &str) {
        let file = dir.join(if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        });
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn installed_editors_are_found_on_path() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fake_program(a.path(), "zeditor");
        fake_program(b.path(), "code");
        fake_program(b.path(), "nvim");
        let path = std::env::join_paths([a.path(), b.path()]).unwrap();
        let found = detect(Some(&path));
        let names: Vec<_> = found.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Visual Studio Code", "Zed"],
            "nvim needs a terminal"
        );
        assert_eq!(found[1].command, "zeditor {file}:{line}:{col}");
        assert_eq!(
            found[1].program,
            a.path().join(if cfg!(windows) {
                "zeditor.exe"
            } else {
                "zeditor"
            })
        );
        // With a terminal emulator the terminal editors are offered in it.
        fake_program(a.path(), "konsole");
        let found = detect(Some(&path));
        let nvim = found
            .iter()
            .find(|d| d.name == "Neovim (in konsole)")
            .unwrap();
        assert_eq!(nvim.command, "konsole -e nvim +{line} {file}");
        let (prog, args) =
            build_command(&nvim.command, Path::new("/p/a.spk"), 7, 1, Path::new("/p")).unwrap();
        assert_eq!(
            (prog.as_str(), args),
            (
                "konsole",
                vec![
                    "-e".to_string(),
                    "nvim".into(),
                    "+7".into(),
                    "/p/a.spk".into()
                ]
            )
        );
        assert_eq!(choice_name(&nvim.command, &found), "Neovim (in konsole)");
        assert_eq!(choice_name(PRESETS[0].1, &[]), "Visual Studio Code");
        assert_eq!(choice_name("my-ed {file}", &found), "Custom");
        // Relative PATH entries and a missing PATH find nothing.
        assert!(detect(Some(OsStr::new("relative/dir"))).is_empty());
        assert!(detect(None).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn files_that_cannot_run_are_not_editors() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("code"), "").unwrap();
        std::fs::create_dir(dir.path().join("subl")).unwrap();
        assert!(detect(Some(dir.path().as_os_str())).is_empty());
    }

    #[test]
    fn external_saves_are_noticed_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script("scripts/a.spk", "let x = 1\n", false)
            .unwrap();
        let mut ui = UiState::default();
        ui.external_watch.watch(&core, "scripts/a.spk");
        assert!(ui.external_watch.watches("scripts/a.spk"));
        assert!(
            ui.external_watch.poll(&core).is_empty(),
            "nothing saved yet"
        );
        // The built-in tab has unsaved edits when the other program saves.
        super::super::script_editor::open_at(&mut core, &mut ui, "scripts/a.spk", None);
        ui.scripts
            .get_mut("scripts/a.spk")
            .unwrap()
            .text
            .push_str("let y = 2\n");
        let file = dir.path().join("scripts/a.spk");
        std::fs::write(&file, "let x = \n").unwrap();
        let later = SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let before = core.log.len();
        report_external_saves(&mut core, &mut ui);
        let logged: Vec<String> = core
            .log
            .entries()
            .skip(before)
            .map(|e| e.message.clone())
            .collect();
        assert!(
            logged[0].contains("scripts/a.spk saved in the external editor: 1 error"),
            "{logged:?}"
        );
        assert!(
            super::super::console::find_location(&logged[1]).is_some(),
            "clickable location: {logged:?}"
        );
        assert!(
            ui.toasts.iter().any(|t| t.text.contains("unsaved edits")),
            "conflict explained"
        );
        // The tab itself raises its banner with the script editor's check.
        super::super::script_editor::sync_with_disk(&mut core, &mut ui);
        assert!(ui.scripts["scripts/a.spk"].conflict);
        // Saved once, reported once; a deleted file is forgotten.
        report_external_saves(&mut core, &mut ui);
        assert_eq!(core.log.len(), before + logged.len());
        std::fs::remove_file(&file).unwrap();
        assert!(ui.external_watch.poll(&core).is_empty());
        assert!(!ui.external_watch.watches("scripts/a.spk"));
    }

    #[cfg(unix)]
    #[test]
    fn started_programs_are_collected() {
        let child = std::process::Command::new("true").spawn().unwrap();
        // The watcher finishes only after `wait` collected the exit status
        // (which is what removes the zombie).
        reap(child).unwrap().join().unwrap();
    }

    #[test]
    fn command_lines_split_like_a_shell() {
        assert_eq!(
            split_command(r#"code --goto "{file}":{line}"#).unwrap(),
            vec!["code", "--goto", "{file}:{line}"]
        );
        assert_eq!(
            split_command(r#"  'C:\Program Files\Ed\ed.exe'  -n{line} "a \"b\" \\c" "#).unwrap(),
            vec![r"C:\Program Files\Ed\ed.exe", "-n{line}", r#"a "b" \c"#]
        );
        assert_eq!(split_command("").unwrap(), Vec::<String>::new());
        assert_eq!(split_command(r#""""#).unwrap(), vec![""]);
        assert!(split_command("code \"oops").is_err());
        assert!(split_command("code 'oops").is_err());
    }

    #[test]
    fn placeholders_fill_whole_arguments() {
        let file = Path::new("/p/my game/scripts/a b.spk");
        let (prog, args) = build_command(
            "code --goto {file}:{line}:{col}",
            file,
            12,
            0,
            Path::new("/p"),
        )
        .unwrap();
        assert_eq!(prog, "code");
        assert_eq!(args, vec!["--goto", "/p/my game/scripts/a b.spk:12:1"]);
        // No {file}: the file goes last, as one argument.
        let (_, args) = build_command("subl -w", file, 1, 1, Path::new("/p")).unwrap();
        assert_eq!(args, vec!["-w", "/p/my game/scripts/a b.spk"]);
        // Shell syntax is just text.
        let (_, args) = build_command("ed $(rm) ; {line}", file, 3, 1, Path::new("/p")).unwrap();
        assert_eq!(args, vec!["$(rm)", ";", "3", "/p/my game/scripts/a b.spk"]);
        assert!(build_command("   ", file, 1, 1, Path::new("/p")).is_err());
        assert!(build_command("{file}", file, 1, 1, Path::new("/p")).is_err());
    }

    #[test]
    fn sanitize_repairs_hand_edits() {
        let mut p = ExternalEditorPrefs {
            enabled: true,
            command: "code\n--goto\u{7}".into(),
        };
        p.sanitize();
        assert_eq!(p.command, "code--goto");
        p.command = "   ".into();
        p.sanitize();
        assert_eq!(p.command, ExternalEditorPrefs::default().command);
        p.command = "é".repeat(MAX_COMMAND_LEN);
        p.sanitize();
        assert!(p.command.len() <= MAX_COMMAND_LEN);
    }

    #[test]
    fn scripts_open_internally_unless_an_editor_is_set_and_fall_back_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script("scripts/a.spk", "let x = 1\n", false)
            .unwrap();
        let mut ui = UiState::default();
        open_script(&mut core, &mut ui, "scripts/a.spk", Some((1, 1)));
        assert!(ui.scripts.contains_key("scripts/a.spk"), "built-in editor");
        ui.scripts.clear();

        ui.prefs.external_editor = ExternalEditorPrefs {
            enabled: true,
            command: "ember-no-such-editor-program {file}".into(),
        };
        open_script(&mut core, &mut ui, "scripts/a.spk", None);
        assert!(
            ui.scripts.contains_key("scripts/a.spk"),
            "falls back to the built-in editor"
        );
        let (msg, is_err, _) = ui.status.clone().unwrap();
        assert!(
            is_err && msg.contains("ember-no-such-editor-program"),
            "{msg}"
        );

        ui.scripts.clear();
        open_script(&mut core, &mut ui, "../outside.spk", None);
        assert!(
            ui.scripts.is_empty(),
            "paths outside the project are refused"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_working_editor_is_started_instead_of_the_built_in_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script("scripts/a.spk", "let x = 1\n", false)
            .unwrap();
        let mut ui = UiState::default();
        ui.prefs.external_editor = ExternalEditorPrefs {
            enabled: true,
            command: "true {file}:{line}".into(),
        };
        open_script(&mut core, &mut ui, "scripts/a.spk", Some((3, 2)));
        assert!(ui.scripts.is_empty());
        let (msg, is_err, _) = ui.status.clone().unwrap();
        assert!(
            !is_err && msg.contains("Opened scripts/a.spk in true"),
            "{msg}"
        );
    }

    #[test]
    fn the_extension_is_offered_for_vs_code_family_editors_only() {
        for (command, program) in [
            ("code --goto {file}:{line}:{col}", Some("code")),
            ("codium --goto {file}", Some("codium")),
            (
                "\"/opt/My Apps/Cursor.exe\" {file}",
                Some("/opt/My Apps/Cursor.exe"),
            ),
            ("code-insiders {file}", Some("code-insiders")),
            ("C:/VS/Code.cmd --goto {file}", Some("C:/VS/Code.cmd")),
            ("zed {file}:{line}", None),
            ("kitty nvim +{line} {file}", None),
            ("\"unterminated", None),
            ("", None),
        ] {
            assert_eq!(vscode_program(command).as_deref(), program, "{command}");
        }
    }

    /// A fake editor command line that logs its arguments into `log` and
    /// exits with `status` (printing `message` to stderr).
    #[cfg(unix)]
    fn fake_code(dir: &Path, log: &Path, status: i32, message: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let file = dir.join("code");
        std::fs::write(
            &file,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho '{message}' >&2\nexit {status}\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    #[cfg(unix)]
    #[test]
    fn installing_the_extension_writes_the_vsix_and_runs_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("args.txt");
        let code = fake_code(dir.path(), &log, 0, "");
        let out = dir.path().join("out");
        let msg = install_extension(code.to_str().unwrap(), &out).unwrap();
        assert!(msg.contains("Installed the Ember Spark extension"), "{msg}");
        let vsix = out.join(crate::lsp::vsix::file_name());
        assert!(vsix.is_file());
        let args = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            ["--install-extension", vsix.to_str().unwrap(), "--force"]
        );

        // The editor's own error is passed on, with the file to install by hand.
        let bad = fake_code(dir.path(), &log, 3, "Extension is not compatible");
        let err = install_extension(bad.to_str().unwrap(), &out).unwrap_err();
        assert!(err.contains("Extension is not compatible"), "{err}");
        assert!(err.contains("Install from VSIX"), "{err}");
        // A missing program is an error, not a panic.
        let err = install_extension(dir.path().join("nope").to_str().unwrap(), &out).unwrap_err();
        assert!(err.contains("could not run"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn installs_run_in_the_background_and_report_once() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("args.txt");
        let code = fake_code(dir.path(), &log, 0, "");
        let mut install = ExtensionInstall::default();
        install.start(code.display().to_string(), dir.path().join("out"));
        assert!(install.running());
        // A second start while running is ignored.
        install.start("not-a-program".into(), dir.path().join("out"));
        let result = loop {
            if let Some(r) = install.poll() {
                break r;
            }
            std::thread::yield_now();
        };
        assert!(result.is_ok(), "{result:?}");
        assert!(!install.running());
        assert_eq!(install.last, Some(result));
        assert_eq!(install.poll(), None, "reported once");
    }

    /// Scrolls the Preferences window to its end (the external editor
    /// section is last).
    fn scroll_preferences_down(h: &mut crate::gui::harness::Harness) {
        let over = h
            .find("Interface")
            .or_else(|| h.find("Command"))
            .unwrap()
            .center();
        for _ in 0..10 {
            h.frame(vec![
                egui::Event::PointerMoved(over),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -400.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        for _ in 0..30 {
            h.idle();
        }
    }

    #[test]
    fn preferences_point_to_the_extension_or_the_setup_guide() {
        let mut h = crate::gui::harness::Harness::new();
        h.ui.prefs.external_editor.command = "code --goto {file}:{line}:{col}".into();
        h.ui.dialog = Some(crate::gui::state::Dialog::Preferences);
        h.idle();
        h.idle();
        scroll_preferences_down(&mut h);
        assert!(h.find("Install the Spark extension").is_some());
        assert!(h.find("Setup guide").is_some());

        // Another editor: the guide and the server's command line.
        h.ui.prefs.external_editor.command = "kitty nvim +{line} {file}".into();
        h.idle();
        scroll_preferences_down(&mut h);
        assert!(h.find("Install the Spark extension").is_none());
        assert!(
            !h.texts_containing(" lsp").is_empty(),
            "server command shown"
        );
        let guide = h.find("Setup guide").unwrap();
        h.click(guide.center());
        h.idle();
        let viewer = h.ui.doc_viewer.as_ref().expect("the setup guide opens");
        assert_eq!(viewer.page, "editor-setup.md");
        assert_eq!(h.ui.dialog, None, "Preferences make way for the guide");
    }
}
