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
//! The editor is described by a command line template. It is split into a
//! program and arguments (quotes group words) *before* the placeholders
//! are filled in, and run directly without a shell, so a file name with
//! spaces or shell characters stays one argument and is never interpreted.

use std::path::Path;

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
    ("Notepad++", "notepad++ -n{line} -c{col} {file}"),
];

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
        Ok(program) => ui.status(format!("Opened {rel} in {program}")),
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
    let p = &mut ui.prefs.external_editor;
    u.label(RichText::new("External script editor").color(PALETTE.text_dim));
    changed |= widgets::bool_row(u, "Open scripts externally", &mut p.enabled);
    u.add_enabled_ui(p.enabled, |u| {
        widgets::row(u, "Editor", |u| {
            let current = PRESETS
                .iter()
                .find(|(_, t)| *t == p.command)
                .map_or("Custom", |(n, _)| n);
            egui::ComboBox::from_id_salt("external_editor_preset")
                .selected_text(current)
                .show_ui(u, |u| {
                    for (name, template) in PRESETS {
                        if u.selectable_label(p.command == *template, *name).clicked() {
                            p.command = template.to_string();
                            changed = true;
                        }
                    }
                });
        });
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
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
