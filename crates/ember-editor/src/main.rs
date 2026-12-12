//! `ember-editor`: the Ember game editor.
//!
//! ```text
//! ember-editor [--project <dir>] [--new] [--headless] [--port <n>] [--no-auth] [--no-gpu]
//! ember-editor new <dir> [--name <name>] [--template empty|starter]
//! ember-editor check [--project <dir>]
//! ember-editor test [--project <dir>] [<script> [<test name>]] [--filter <text>]
//! ember-editor export [--project <dir>] --out <dir> [--target linux|windows|macos] [--player <path>] [--zip] [--no-native-scripts]
//! ember-editor lsp [--stdio]
//! ember-editor vscode-extension [--out <dir>]
//! ```
//!
//! `lsp` runs the Spark language server on stdin/stdout for other code
//! editors (`docs/editor-setup.md`).
//!
//! The editor always runs a JSON-RPC server on 127.0.0.1 (see `docs/rpc.md`);
//! `--headless` runs it without a window for automation.
//!
//! While a project is open, panics and native crashes leave reports (native
//! crashes also a minidump) in `<config dir>/crashes`, written by a monitor
//! process (the editor re-executed with `--ember-crash-monitor`;
//! `ember_runtime::crash::monitor`).

// Usage text and command results are the program's stdout output.
#![allow(clippy::print_stdout)]

use std::path::PathBuf;
use std::process::ExitCode;

use ember_editor::core::EditorCore;
use ember_editor::gui::launcher::{is_project, run_launcher};
use ember_editor::gui::run_gui;
use ember_editor::host::run_headless;
use ember_editor::templates::{apply_template, ensure_project, parse_template};
use ember_runtime::core::project::create_project;
use ember_runtime::crash::{self, CrashInfo};
use ember_runtime::display;
use ember_runtime::export::ExportTarget;
use ember_runtime::export_targets::{find_player, missing_player_help};

/// mimalloc: script structs, arrays and strings are many small,
/// short-lived allocations, several times cheaper than in the system
/// allocators (see "Memory" in `docs/architecture.md`).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const USAGE: &str = "\
Ember Editor

usage:
  ember-editor [--project <dir>] [--new] [--headless] [--launcher] [--port <n>] [--no-auth] [--no-gpu]
  ember-editor new <dir> [--name <name>] [--template empty|starter]
  ember-editor check [--project <dir>]
                      check every script: compile errors, warnings and the
                      project checks (unknown input actions, file paths,
                      entity names, tags, fields); fails on errors
  ember-editor test [--project <dir>] [<script> [<test name>]] [--filter <text>]
                      run the Spark tests (`test \"name\" { ... }` blocks) of
                      every game script, one script's (`scripts/player.spk`)
                      or one; fails when a test fails or does not compile
  ember-editor export [--project <dir>] --out <dir> [--target <os>] [--player <path>] [--zip]
                      [--no-native-scripts]
  ember-editor lsp [--stdio]
                      run the Spark language server on stdin/stdout, for
                      VS Code, Neovim, Helix, Zed, JetBrains, Sublime Text...
                      (see docs/editor-setup.md)
  ember-editor vscode-extension [--out <dir>]
                      write the VS Code extension (.vsix) into <dir>
                      (default: the current directory)

options:
  --project <dir>  project directory (default: current directory; without a
                   project there, the project launcher opens)
  --new            create a project in <dir> if it has none (from --template)
  --headless       run without a window (JSON-RPC only)
  --launcher       open the project launcher
  --port <n>       RPC port on 127.0.0.1 (default: 0 = any free port)
  --no-auth        do not require the session token
  --no-gpu         headless: disable GPU screenshots
  --filter <text>  test: only tests whose name or script path contains it
  --template <t>   new / --new: `starter` (default; a small finished game
                   to learn from) or `empty` (camera, sun, floor, cube)
  --target <os>    export: `linux`, `windows` or `macos` (default: this
                   system); needs a player built for it (see --player)
  --player <path>  export: the ember-player executable to ship (default:
                   found next to the editor or in cargo's target folder)
  --zip            export: also zip the game for sharing as <game>-<os>.zip
                   (executable permission recorded): next to --out when it
                   is named after the system (my-game-build/linux), else
                   inside it
  --no-native-scripts
                   export: do not compile the scripts to native code (by
                   default they are, with the C compiler found for the
                   target, and the library ships with the game)
";

#[derive(Debug, Default)]
struct Args {
    command: Option<String>,
    positional: Vec<String>,
    project: Option<PathBuf>,
    name: Option<String>,
    out: Option<PathBuf>,
    player: Option<PathBuf>,
    template: Option<String>,
    target: Option<String>,
    filter: Option<String>,
    port: u16,
    new: bool,
    headless: bool,
    launcher: bool,
    no_auth: bool,
    no_gpu: bool,
    zip: bool,
    no_native_scripts: bool,
    /// Hidden: crash on purpose after crash reporting started (tests).
    crash_test: Option<String>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--project" | "-p" => a.project = Some(PathBuf::from(value("--project")?)),
            "--name" => a.name = Some(value("--name")?),
            "--out" | "-o" => a.out = Some(PathBuf::from(value("--out")?)),
            "--player" => a.player = Some(PathBuf::from(value("--player")?)),
            "--template" => a.template = Some(value("--template")?),
            "--target" => a.target = Some(value("--target")?),
            "--filter" => a.filter = Some(value("--filter")?),
            "--port" => {
                let v = value("--port")?;
                a.port = v.parse().map_err(|_| format!("invalid port `{v}`"))?;
            }
            "--new" => a.new = true,
            "--headless" => a.headless = true,
            "--launcher" => a.launcher = true,
            "--no-auth" => a.no_auth = true,
            "--no-gpu" => a.no_gpu = true,
            "--zip" => a.zip = true,
            "--no-native-scripts" => a.no_native_scripts = true,
            // Language clients pass it; stdio is the only transport.
            "--stdio" => {}
            crash::monitor::TEST_CRASH_FLAG => {
                a.crash_test = Some(value(crash::monitor::TEST_CRASH_FLAG)?)
            }
            "--help" | "-h" => a.command = Some("help".into()),
            s if s.starts_with('-') => return Err(format!("unknown option `{s}`")),
            s if a.command.is_none()
                && [
                    "new",
                    "check",
                    "test",
                    "export",
                    "lsp",
                    "vscode-extension",
                    "help",
                ]
                .contains(&s) =>
            {
                a.command = Some(s.into())
            }
            s => a.positional.push(s.into()),
        }
    }
    Ok(a)
}

fn run(a: Args) -> Result<(), String> {
    let project = a.project.clone().unwrap_or_else(|| PathBuf::from("."));
    match a.command.as_deref() {
        Some("help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some("new") => {
            let dir = a.positional.first().map(PathBuf::from).unwrap_or(project);
            let name = a
                .name
                .clone()
                .or_else(|| dir.file_name().and_then(|n| n.to_str()).map(String::from))
                .unwrap_or_else(|| "New Game".into());
            let template = parse_template(a.template.as_deref()).map_err(|e| e.to_string())?;
            create_project(&dir, &name).map_err(|e| e.to_string())?;
            apply_template(&dir, template).map_err(|e| e.to_string())?;
            println!(
                "created project `{name}` ({}) in {}",
                template.label(),
                dir.display()
            );
            Ok(())
        }
        Some("lsp") => match ember_editor::lsp::run_stdio() {
            Ok(0) => Ok(()),
            Ok(_) => Err("the language client exited without shutting the server down".into()),
            Err(e) => Err(e.to_string()),
        },
        Some("vscode-extension") => {
            let out = a.out.clone().unwrap_or_else(|| PathBuf::from("."));
            let path = ember_editor::lsp::vsix::write_vsix(&out)
                .map_err(|e| format!("cannot write the extension into {}: {e}", out.display()))?;
            println!("{}", path.display());
            Ok(())
        }
        Some("check") => {
            let core = EditorCore::open(&project, false).map_err(|e| e.to_string())?;
            let diags = core.lint_all_scripts();
            for d in &diags {
                println!("{}", d.rendered);
            }
            let errors = diags.iter().filter(|d| d.is_error()).count();
            let warnings = diags.len() - errors;
            match (errors, warnings) {
                (0, 0) => {
                    println!("all scripts compile");
                    Ok(())
                }
                (0, w) => {
                    println!("all scripts compile ({w} warning(s))");
                    Ok(())
                }
                (e, w) => Err(format!("{e} error(s), {w} warning(s)")),
            }
        }
        Some("test") => {
            let mut core = EditorCore::open(&project, false).map_err(|e| e.to_string())?;
            core.set_audio_enabled(false);
            let selection = ember_runtime::testing::TestSelection {
                path: a.positional.first().cloned(),
                name: a.positional.get(1).cloned(),
                filter: a.filter.clone(),
            };
            let report = core.run_script_tests(&selection);
            print!("{}", ember_runtime::testing::report_text(&report));
            if report.ok() {
                Ok(())
            } else {
                Err("tests failed".into())
            }
        }
        Some("export") => {
            let out = a.out.clone().ok_or("export needs --out <dir>")?;
            let target = match &a.target {
                Some(t) => ExportTarget::from_name(t).ok_or_else(|| {
                    format!(
                        "unknown target `{t}` (expected one of: {})",
                        ExportTarget::names().join(", ")
                    )
                })?,
                None => ExportTarget::host().ok_or("pass --target linux|windows|macos")?,
            };
            let player = match &a.player {
                Some(p) => p.clone(),
                None => find_player(target, None).ok_or_else(|| {
                    format!(
                        "no {} player found; pass --player <path>.\n{}",
                        target.label(),
                        missing_player_help(target)
                    )
                })?,
            };
            let mut core = EditorCore::open(&project, false).map_err(|e| e.to_string())?;
            let report = core
                .export(&out, &player, target, !a.no_native_scripts)
                .map_err(|e| e.to_string())?;
            if let Some(id) = &report.identifier_assigned {
                println!("{}", ember_editor::core::identifier_message(id));
            }
            println!("{}", ember_editor::core::export_summary(&report));
            println!("  game:   {}", report.executable.display());
            println!("  assets: {}", report.bundle.display());
            if let Some(n) = &report.native_scripts {
                println!("  scripts: {} (native code)", n.library.display());
            }
            println!("{}", report.escape);
            for note in &report.notes {
                println!("note: {note}");
            }
            // A zip an earlier export left is brought up to date too.
            if a.zip || ember_editor::core::EditorCore::existing_zip(&report, &out).is_some() {
                let z = core.zip_export(&report, &out).map_err(|e| e.to_string())?;
                println!(
                    "  zip:    {} (send this file to share the game)",
                    z.path.display()
                );
            }
            Ok(())
        }
        Some(other) => Err(format!("unknown command `{other}`")),
        None => {
            // No project given and none here: show the project launcher.
            if a.launcher || (a.project.is_none() && !a.new && !a.headless && !is_project(&project))
            {
                let start = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                return match run_launcher(start)? {
                    Some(dir) => {
                        // Start the editor for the chosen project in a fresh
                        // process (a process can only create one event loop).
                        // `current_exe` points at a deleted file if the
                        // binary was replaced (updated) while running.
                        let exe = std::env::current_exe()
                            .ok()
                            .filter(|p| p.exists())
                            .or_else(|| std::env::args_os().next().map(PathBuf::from))
                            .ok_or("cannot locate the editor executable")?;
                        std::process::Command::new(exe)
                            .arg("--project")
                            .arg(&dir)
                            .spawn()
                            .map_err(|e| format!("cannot start the editor: {e}"))?;
                        Ok(())
                    }
                    None => Ok(()),
                };
            }
            if a.new {
                let template = parse_template(a.template.as_deref()).map_err(|e| e.to_string())?;
                let name = project
                    .canonicalize()
                    .ok()
                    .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(String::from))
                    .or_else(|| {
                        project
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(String::from)
                    })
                    .unwrap_or_else(|| "New Game".into());
                ensure_project(&project, &name, template).map_err(|e| e.to_string())?;
            }
            start_crash_reports();
            if let Some(kind) = &a.crash_test {
                let args = [crash::monitor::TEST_CRASH_FLAG.to_string(), kind.clone()];
                if let Some(test) = crash::monitor::TestCrash::from_args(&args) {
                    test?.crash();
                }
            }
            let mut core = EditorCore::open(&project, false).map_err(|e| e.to_string())?;
            core.prefs_path = ember_editor::gui::prefs_path();
            if a.headless {
                core.set_audio_enabled(false);
                run_headless(core, a.port, !a.no_auth, !a.no_gpu).map_err(|e| e.to_string())
            } else {
                register_language_server();
                run_gui(core, a.port, !a.no_auth)
            }
        }
    }
}

/// Records this editor as the Spark language server for code editors (the
/// VS Code extension reads it; see `lsp::register_server`).
fn register_language_server() {
    let (Some(dir), Ok(exe)) = (ember_editor::gui::config_dir(), std::env::current_exe()) else {
        return;
    };
    if let Err(e) = ember_editor::lsp::register_server(&dir, &exe) {
        log::debug!("could not register the language server: {e}");
    }
}

/// Panics and native crashes (a segfault in a graphics driver, an abort) of
/// the editor leave a report, and native crashes a minidump, in the
/// editor's configuration directory (`<config>/crashes`; see
/// `ember_runtime::crash`).
fn start_crash_reports() {
    let Some(dir) = ember_editor::gui::config_dir().map(|d| d.join("crashes")) else {
        log::warn!("no configuration directory: the editor writes no crash reports");
        return;
    };
    let info = CrashInfo {
        game: "Ember Editor".into(),
        game_version: crash::ENGINE_VERSION.into(),
    };
    crash::install_panic_hook(dir.clone(), info.clone());
    if let Err(e) = crash::monitor::start(&dir, &info) {
        log::warn!("no minidumps for native crashes in this session: {e}");
    }
}

/// Fills in desktop-session variables missing from the environment (the
/// display, `XDG_RUNTIME_DIR` for audio, the D-Bus address) when launched
/// from e.g. an IDE terminal, so end users never configure anything.
/// Must be the first call in `main`, before any thread is spawned.
#[allow(unsafe_code)]
fn configure_session_env() -> Vec<(&'static str, String)> {
    let vars = display::detect_session_env();
    // SAFETY: only called as the first statement of `main`, while the
    // process is still single-threaded (no logger, audio, GPU or RPC
    // threads exist yet), which is `apply_env`'s requirement.
    unsafe { display::apply_env(&vars) };
    vars
}

fn main() -> ExitCode {
    let session_env = configure_session_env();
    // The editor re-executed as its own crash monitor (`crash::monitor`).
    let argv: Vec<String> = std::env::args().collect();
    if let Some(code) = crash::monitor::run_if_requested(&argv) {
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        "info,wgpu_core=warn,wgpu_hal=warn,naga=warn,sctk_adwaita=error,arboard=error",
    ))
    .init();
    for (k, v) in &session_env {
        log::debug!("{k} was not set; using the desktop session's {k}={v}");
    }
    let args = match parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
