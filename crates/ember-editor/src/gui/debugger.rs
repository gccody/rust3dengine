//! The Debug panel and the debugger's GUI glue: run controls, the paused
//! call stack (click a frame to open it, copy the whole stack), the locals
//! of the selected frame as an expandable tree, the watch list and the
//! project's breakpoints.
//!
//! Everything here is a view over [`EditorCore`]'s debugger API (the same
//! one the `debug.*` RPC methods use), so the GUI and automation can never
//! disagree. The script editor draws breakpoints and the execution line in
//! its gutter with [`exec_marks`]; [`frame_update`] reveals a new pause
//! location once and gives the keyboard back to the editor, so F5/F10/F11
//! reach the debugger even if the game had the input when it stopped.

use egui::{Color32, RichText, Ui};
use ember_runtime::scripts::{DebugPause, DebugVar};

use super::commands::{self, Command};
use super::icons;
use super::script_editor;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::{DebugAction, EditorCore, WatchResult};

/// Breakpoint marker colour.
pub const BREAKPOINT: Color32 = Color32::from_rgb(0xe5, 0x48, 0x4d);
/// Background of the line where execution is paused.
pub const EXEC_LINE: Color32 = Color32::from_rgba_premultiplied(0x4a, 0x40, 0x10, 0x50);
/// Arrow marking the paused line in the gutter.
pub const EXEC_ARROW: Color32 = Color32::from_rgb(0xf2, 0xc9, 0x4c);
/// Background of a caller frame's line selected in the call stack.
pub const FRAME_LINE: Color32 = Color32::from_rgba_premultiplied(0x18, 0x40, 0x28, 0x50);

/// GUI state of the debugger.
#[derive(Debug, Default)]
pub struct DebugUi {
    /// The pause counter last revealed (see [`EditorCore::debug_pause_count`]).
    pub seen_pauses: u64,
    /// Selected call-stack frame (0 = innermost).
    pub frame: usize,
    /// Text of the "add watch" field.
    pub new_watch: String,
    /// The script editor that last had the keyboard (F9 target when no
    /// script tab is focused).
    pub last_script: Option<String>,
    /// The game had the keyboard when the debugger took it: it gets it back
    /// once the script runs on.
    pub return_game_input: bool,
}

/// Lines of one script to mark in its gutter while paused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExecMarks {
    /// The line execution stopped at (innermost frame), if in this script.
    pub current: Option<u32>,
    /// The line of the selected caller frame, if in this script and not
    /// the innermost frame.
    pub selected: Option<u32>,
}

/// Which lines of `path` to mark for a pause with frame `selected` chosen
/// in the call stack.
pub fn exec_marks(pause: Option<&DebugPause>, selected: usize, path: &str) -> ExecMarks {
    let Some(p) = pause else {
        return ExecMarks::default();
    };
    let current = p.frames.first().filter(|f| f.path == path).map(|f| f.line);
    let selected = (selected > 0)
        .then(|| p.frames.get(selected))
        .flatten()
        .filter(|f| f.path == path)
        .map(|f| f.line);
    ExecMarks { current, selected }
}

/// One line describing a pause, e.g. `Paused at breakpoint · Player (12)`.
pub fn pause_summary(p: &DebugPause) -> String {
    let why = match p.reason.as_str() {
        "breakpoint" => "Paused at breakpoint".to_string(),
        "step" => "Paused after step".to_string(),
        "error" => format!(
            "Paused on error: {}",
            p.error.as_deref().unwrap_or("runtime error")
        ),
        "warning" => format!(
            "Paused on warning (Continue goes on): {}",
            p.error.as_deref().unwrap_or("a statement had no effect")
        ),
        _ => "Paused".to_string(),
    };
    format!("{why} · {} ({})", p.entity_name, p.entity)
}

/// `path:line` of a frame for display.
fn location(path: &str, line: u32) -> String {
    format!("{}:{line}", path.rsplit('/').next().unwrap_or(path))
}

/// Adds a watch expression to a list (trimmed; duplicates and blanks are
/// ignored). Returns `None` when nothing changes.
pub fn with_watch(list: &[String], expr: &str) -> Option<Vec<String>> {
    let expr = expr.trim();
    if expr.is_empty() || list.iter().any(|w| w == expr) {
        return None;
    }
    let mut out = list.to_vec();
    out.push(expr.to_string());
    Some(out)
}

/// Runs a debugger command (called by [`commands::run`]).
pub fn run(cmd: Command, ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let action = match cmd {
        Command::DebugContinue => Some(DebugAction::Continue),
        Command::DebugStepOver => Some(DebugAction::StepOver),
        Command::DebugStepInto => Some(DebugAction::StepInto),
        Command::DebugStepOut => Some(DebugAction::StepOut),
        _ => None,
    };
    if let Some(action) = action {
        let r = core.debug_resume(action);
        ui.report(r, |s| {
            if s.paused {
                String::new()
            } else {
                "Running".to_string()
            }
        });
        return;
    }
    match cmd {
        Command::DebugPause => {
            let r = core.debug_request_pause();
            ui.report(r, |()| "Pausing at the next script line…".to_string());
        }
        Command::DebugToggleBreakpoint => toggle_at_cursor(ctx, core, ui),
        Command::ShowDebug => ui.focus_tab(Tab::Debug),
        _ => {}
    }
}

/// The script F9 applies to: the focused script tab, else the script
/// editor that last had the keyboard.
fn target_script(ui: &mut UiState) -> Option<String> {
    if let Some((_, Tab::Script(p))) = ui.dock.find_active_focused() {
        return Some(p.clone());
    }
    ui.debug
        .last_script
        .clone()
        .filter(|p| ui.has_tab(&Tab::Script(p.clone())))
}

/// Toggles the breakpoint on the cursor's line of the target script.
fn toggle_at_cursor(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(path) = target_script(ui) else {
        ui.status("Open a script and place the cursor on a line to toggle a breakpoint");
        return;
    };
    let line = script_editor::cursor_line(ctx, ui, &path).unwrap_or(1);
    toggle(core, ui, &path, line);
}

/// Toggles a breakpoint at a line of the script as the editor shows it
/// (unsaved edits included) and reports it in the status bar.
pub fn toggle(core: &mut EditorCore, ui: &mut UiState, path: &str, line: usize) {
    let line = u32::try_from(line).unwrap_or(u32::MAX);
    let r = match ui.scripts.get_mut(path) {
        Some(doc) => {
            script_editor::refresh_doc(core, path, doc);
            core.toggle_buffer_breakpoint(path, &doc.saved, &doc.text, &doc.breakpoints, line)
                .map(|(shown, set, line)| {
                    doc.breakpoints = shown;
                    doc.bp_generation = Some(core.breakpoint_generation());
                    (set, line)
                })
        }
        None => core.toggle_breakpoint(path, line),
    };
    ui.report(r, |(set, line)| {
        let name = location(path, *line);
        if *set {
            format!("Breakpoint set at {name}")
        } else {
            format!("Breakpoint removed from {name}")
        }
    });
}

/// Per-frame bookkeeping (called before the panels are drawn): reveals a
/// new pause location once and keeps the keyboard with the editor while a
/// script is paused.
pub fn frame_update(core: &mut EditorCore, ui: &mut UiState) {
    let paused = core.is_debug_paused();
    if paused {
        if ui.game_input {
            // The game's held keys are released, as when the user takes
            // the keyboard back: a key let go while paused must not stay
            // down in the game after Continue.
            super::viewport::release_game_input(core, ui);
            ui.debug.return_game_input = true;
        }
    } else if std::mem::take(&mut ui.debug.return_game_input) && core.is_playing() {
        // The game gets the keyboard back, and is shown again if the
        // revealed script covers it (the game keeps the keyboard only
        // while it is visible; see `focus::game_keeps_input`).
        ui.game_input = true;
        if !super::focus::tab_visible(ui, &Tab::Scene) {
            ui.focus_tab(Tab::Scene);
        }
    }
    let count = core.debug_pause_count();
    if count == ui.debug.seen_pauses {
        if !paused {
            ui.debug.frame = 0;
        }
        return;
    }
    ui.debug.seen_pauses = count;
    ui.debug.frame = 0;
    let Some(pause) = core.debug_pause() else {
        return;
    };
    ui.focus_tab(Tab::Debug);
    // The script takes the keyboard: whatever is held (a game key, a
    // letter mid-typing elsewhere) must not type into it.
    ui.input_guard.swallow_held_keys();
    if let Some(f) = pause.frames.first() {
        script_editor::open_at(core, ui, &f.path, Some((f.line as usize, f.col as usize)));
    }
}

/// Continue / step buttons for the play controls in the title bar (shown
/// while a script is paused).
pub fn play_controls(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    if !core.is_debug_paused() {
        return;
    }
    m.separator();
    for cmd in [
        Command::DebugContinue,
        Command::DebugStepOver,
        Command::DebugStepInto,
        Command::DebugStepOut,
    ] {
        let color = if cmd == Command::DebugContinue {
            EXEC_ARROW
        } else {
            PALETTE.text
        };
        let b = egui::Button::new(RichText::new(cmd.icon()).size(16.0).color(color))
            .min_size(egui::vec2(32.0, 24.0));
        let tip = format!("{} ({})", cmd.label(), cmd.shortcut_text(m.ctx()));
        if m.add(b).on_hover_text(tip).clicked() {
            let ctx = m.ctx().clone();
            commands::run(cmd, &ctx, core, ui);
        }
    }
}

/// Draws the Debug panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let ctx = u.ctx().clone();
    let pause = core.debug_pause();
    if let Some(p) = &pause
        && ui.debug.frame >= p.frames.len()
    {
        ui.debug.frame = 0;
    }
    toolbar(u, core, ui, &ctx);
    u.separator();
    egui::ScrollArea::vertical()
        .id_salt("debug_panel")
        .auto_shrink([false, false])
        .show(u, |u| {
            match &pause {
                Some(p) => {
                    let color = if p.reason == "error" {
                        PALETTE.error
                    } else if p.reason == "warning" {
                        PALETTE.warning
                    } else {
                        EXEC_ARROW
                    };
                    u.add(
                        egui::Label::new(RichText::new(pause_summary(p)).color(color)).wrap(),
                    );
                    call_stack(u, core, ui, p);
                    variables(u, core, ui);
                }
                None => {
                    let msg = if core.is_playing() {
                        "Running. Execution stops at breakpoints (red dots in the script editor's gutter) or when you press Pause."
                    } else {
                        "Not playing. Click a line number in the script editor (or press F9) to set a breakpoint, then press Play."
                    };
                    widgets::hint(u, msg);
                }
            }
            watches(u, core, ui);
            breakpoints(u, core, ui);
        });
}

fn toolbar(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, ctx: &egui::Context) {
    u.horizontal_wrapped(|u| {
        for cmd in [
            Command::DebugContinue,
            Command::DebugPause,
            Command::DebugStepOver,
            Command::DebugStepInto,
            Command::DebugStepOut,
        ] {
            let tip = match cmd.shortcut() {
                Some(_) => format!("{} ({})", cmd.label(), cmd.shortcut_text(ctx)),
                None => cmd.label().to_string(),
            };
            let enabled = cmd.enabled(core);
            let b = egui::Button::new(RichText::new(cmd.icon()).size(15.0))
                .min_size(egui::vec2(28.0, 24.0));
            if u.add_enabled(enabled, b)
                .on_hover_text(&tip)
                .on_disabled_hover_text(&tip)
                .clicked()
            {
                commands::run(cmd, ctx, core, ui);
            }
        }
        u.separator();
        let mut on = core.debug_settings().pause_on_error;
        if u.checkbox(&mut on, "Pause on errors")
            .on_hover_text(
                "Stop at a script's runtime error to inspect it (instead of only logging it), and right after a `send` to an entity that is not set",
            )
            .changed()
        {
            let r = core.set_pause_on_error(on);
            ui.report(r, |()| String::new());
        }
    });
}

fn section(u: &mut Ui, id: &str, title: &str, count: Option<usize>, body: impl FnOnce(&mut Ui)) {
    let title = match count {
        Some(n) => format!("{title}  ({n})"),
        None => title.to_string(),
    };
    egui::CollapsingHeader::new(RichText::new(title).strong())
        .id_salt(id)
        .default_open(true)
        .show(u, body);
}

fn call_stack(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, p: &DebugPause) {
    let mut open: Option<(String, u32, u32)> = None;
    let mut select = None;
    section(u, "debug_stack", "Call Stack", Some(p.frames.len()), |u| {
        u.horizontal(|u| {
            if widgets::icon_text_button(u, icons::COPY, "Copy stack")
                .on_hover_text("Copy the call stack as text")
                .clicked()
            {
                u.ctx().copy_text(p.stack_text());
                ui.status("Call stack copied to the clipboard");
            }
        });
        for (i, f) in p.frames.iter().enumerate() {
            let selected = i == ui.debug.frame;
            let marker = if i == 0 { icons::ARROW_RIGHT } else { " " };
            let text = RichText::new(format!(
                "{marker} {}   {}",
                f.function,
                location(&f.path, f.line)
            ))
            .monospace();
            let r = u
                .selectable_label(selected, text)
                .on_hover_text(format!("{}:{}:{}", f.path, f.line, f.col));
            if r.clicked() {
                select = Some(i);
                open = Some((f.path.clone(), f.line, f.col));
            }
            r.context_menu(|m| {
                if m.button(format!("{}  Copy location", icons::COPY))
                    .clicked()
                {
                    m.ctx()
                        .copy_text(format!("{}:{}:{}", f.path, f.line, f.col));
                    m.close();
                }
                if m.button(format!("{}  Copy stack", icons::COPY)).clicked() {
                    m.ctx().copy_text(p.stack_text());
                    m.close();
                }
            });
        }
    });
    if let Some(i) = select {
        ui.debug.frame = i;
    }
    if let Some((path, line, col)) = open {
        script_editor::open_at(core, ui, &path, Some((line as usize, col as usize)));
    }
}

fn var_tree(u: &mut Ui, v: &DebugVar, id: egui::Id) {
    let row = |u: &mut Ui| {
        u.label(RichText::new(&v.name).monospace().color(PALETTE.text));
        u.label(RichText::new("=").color(PALETTE.text_faint));
        let r = u.add(
            egui::Label::new(RichText::new(&v.value).monospace().color(PALETTE.accent))
                .truncate()
                .sense(egui::Sense::click()),
        );
        u.label(RichText::new(&v.ty).small().color(PALETTE.text_faint));
        r.on_hover_text(format!("{}: {} = {}", v.name, v.ty, v.value))
            .context_menu(|m| {
                if m.button(format!("{}  Copy value", icons::COPY)).clicked() {
                    m.ctx().copy_text(v.value.clone());
                    m.close();
                }
            });
    };
    if v.children.is_empty() {
        u.horizontal(|u| {
            u.add_space(18.0);
            row(u);
        });
    } else {
        egui::collapsing_header::CollapsingState::load_with_default_open(u.ctx(), id, false)
            .show_header(u, row)
            .body(|u| {
                for (i, c) in v.children.iter().enumerate() {
                    var_tree(u, c, id.with(i));
                }
            });
    }
}

fn variables(u: &mut Ui, core: &EditorCore, ui: &UiState) {
    let frame = ui.debug.frame;
    match core.debug_scopes(frame) {
        Ok(scopes) => {
            let base = egui::Id::unique(("debug_vars", core.debug_pause_count(), frame));
            section(
                u,
                "debug_locals",
                "Locals",
                Some(scopes.locals.len()),
                |u| {
                    if scopes.locals.is_empty() {
                        widgets::hint(u, "No local variables in scope.");
                    }
                    for (i, v) in scopes.locals.iter().enumerate() {
                        var_tree(u, v, base.with(("l", i)));
                    }
                },
            );
            section(
                u,
                "debug_globals",
                "Script",
                Some(scopes.globals.len()),
                |u| {
                    for (i, v) in scopes.globals.iter().enumerate() {
                        var_tree(u, v, base.with(("g", i)));
                    }
                },
            );
        }
        Err(e) => widgets::hint(u, &e.to_string()),
    }
}

fn watches(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let results: Vec<WatchResult> = core.evaluate_watches(ui.debug.frame);
    let paused = core.is_debug_paused();
    let mut remove = None;
    let mut add = false;
    section(u, "debug_watch", "Watch", Some(results.len()), |u| {
        let base = egui::Id::unique(("debug_watch", core.debug_pause_count(), ui.debug.frame));
        for (i, w) in results.iter().enumerate() {
            u.horizontal(|u| {
                if widgets::icon_button(u, icons::X, "Remove this watch").clicked() {
                    remove = Some(i);
                }
                match (&w.value, &w.error) {
                    (Some(v), _) => {
                        u.vertical(|u| var_tree(u, v, base.with(i)));
                    }
                    (None, err) => {
                        u.label(RichText::new(&w.expr).monospace());
                        if paused {
                            u.label(
                                RichText::new(err.as_deref().unwrap_or("cannot evaluate"))
                                    .small()
                                    .color(PALETTE.error),
                            );
                        }
                    }
                }
            });
        }
        u.horizontal(|u| {
            let r = u.add(
                egui::TextEdit::singleline(&mut ui.debug.new_watch)
                    .hint_text("Add watch: score, items[i].hp, other.name …")
                    .desired_width(u.available_width() - 34.0)
                    .char_limit(spark::debug::MAX_WATCH_LEN),
            );
            if r.lost_focus() && u.input(|i| i.key_pressed(egui::Key::Enter)) {
                add = true;
            }
            if widgets::icon_button(u, icons::PLUS, "Add the watch expression").clicked() {
                add = true;
            }
        });
    });
    let list = core.debug_settings().watches.clone();
    let changed = match (remove, add) {
        (Some(i), _) if i < list.len() => {
            let mut l = list;
            l.remove(i);
            Some(l)
        }
        (_, true) => {
            let next = with_watch(&list, &ui.debug.new_watch);
            ui.debug.new_watch.clear();
            next
        }
        _ => None,
    };
    if let Some(l) = changed {
        let r = core.set_watches(l);
        ui.report(r, |()| String::new());
    }
}

fn breakpoints(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let all: Vec<(String, u32)> = core
        .debug_settings()
        .breakpoints
        .iter()
        .flat_map(|(p, lines)| lines.iter().map(move |l| (p.clone(), *l)))
        .collect();
    let mut open = None;
    let mut remove = None;
    let mut clear = false;
    section(
        u,
        "debug_breakpoints",
        "Breakpoints",
        Some(all.len()),
        |u| {
            if all.is_empty() {
                widgets::hint(
                    u,
                    "No breakpoints. Click a line number in the script editor or press F9.",
                );
                return;
            }
            for (path, line) in &all {
                u.horizontal(|u| {
                    if widgets::icon_button(u, icons::X, "Remove this breakpoint").clicked() {
                        remove = Some((path.clone(), *line));
                    }
                    u.label(RichText::new(icons::RECORD).color(BREAKPOINT));
                    if u.add(
                        egui::Label::new(RichText::new(location(path, *line)).monospace())
                            .sense(egui::Sense::click()),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("{path}:{line}"))
                    .clicked()
                    {
                        open = Some((path.clone(), *line));
                    }
                });
            }
            if widgets::icon_text_button(u, icons::TRASH, "Remove all").clicked() {
                clear = true;
            }
        },
    );
    if let Some((path, line)) = remove {
        toggle(core, ui, &path, line as usize);
    }
    if clear {
        let r = core.clear_breakpoints(None);
        ui.report(r, |()| "Removed every breakpoint".to_string());
    }
    if let Some((path, line)) = open {
        script_editor::open_at(core, ui, &path, Some((line as usize, 1)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::scripts::DebugFrame;

    fn pause() -> DebugPause {
        let f = |function: &str, path: &str, line| DebugFrame {
            function: function.into(),
            path: path.into(),
            line,
            col: 5,
        };
        DebugPause {
            entity: 7,
            entity_name: "Player".into(),
            script: "scripts/p.spk".into(),
            reason: "breakpoint".into(),
            error: None,
            frames: vec![
                f("util.lerp", "scripts/util.spk", 3),
                f("on_update", "scripts/p.spk", 12),
                f("on_update2", "scripts/p.spk", 20),
            ],
        }
    }

    #[test]
    fn exec_marks_follow_the_selected_frame() {
        let p = pause();
        assert_eq!(exec_marks(None, 0, "scripts/p.spk"), ExecMarks::default());
        assert_eq!(
            exec_marks(Some(&p), 0, "scripts/util.spk"),
            ExecMarks {
                current: Some(3),
                selected: None
            }
        );
        assert_eq!(
            exec_marks(Some(&p), 1, "scripts/p.spk"),
            ExecMarks {
                current: None,
                selected: Some(12)
            }
        );
        assert_eq!(
            exec_marks(Some(&p), 9, "scripts/p.spk"),
            ExecMarks::default()
        );
    }

    #[test]
    fn summaries_and_watch_lists() {
        let mut p = pause();
        assert_eq!(pause_summary(&p), "Paused at breakpoint · Player (7)");
        p.reason = "error".into();
        p.error = Some("index 3 out of range".into());
        assert!(pause_summary(&p).contains("index 3 out of range"));
        assert_eq!(location("scripts/a/b.spk", 4), "b.spk:4");
        let list = vec!["n".to_string()];
        assert_eq!(
            with_watch(&list, "  hp "),
            Some(vec!["n".into(), "hp".into()])
        );
        assert_eq!(with_watch(&list, "n"), None);
        assert_eq!(with_watch(&list, "   "), None);
    }

    const SCRIPT: &str = "export var n: int = 0
fn on_update(dt: float) {
    n += 1
    n += 1
}
";

    /// Presses one key (with modifiers) and lets the editor's shortcut
    /// handler see it.
    fn press(
        ctx: &egui::Context,
        core: &mut EditorCore,
        ui: &mut UiState,
        key: egui::Key,
        modifiers: egui::Modifiers,
    ) {
        let raw = egui::RawInput {
            events: vec![
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |root| {
            commands::handle_shortcuts(root.ctx(), core, ui, false);
        });
        out.textures_delta.clear();
    }

    fn playing_core(dir: &std::path::Path) -> EditorCore {
        let mut core = EditorCore::open(dir, true).unwrap();
        core.set_audio_enabled(false);
        core.write_script("scripts/c.spk", SCRIPT, false).unwrap();
        let id = core.create_entity("Counter", None, None).unwrap();
        core.edit("script", |w, _| {
            w.insert(id, ember_runtime::core::Script::new("scripts/c.spk"))
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        core
    }

    #[test]
    fn function_keys_reach_the_debugger_only_while_paused() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = playing_core(dir.path());
        let ctx = egui::Context::default();
        let mut ui = UiState::default();
        let none = egui::Modifiers::NONE;
        // F9 without a script tab only explains itself.
        press(&ctx, &mut core, &mut ui, egui::Key::F9, none);
        assert!(core.breakpoints_in("scripts/c.spk").is_empty());
        core.toggle_breakpoint("scripts/c.spk", 3).unwrap();
        core.start_play().unwrap();
        let frame = |core: &EditorCore| core.play.as_ref().unwrap().sim.state.time.frame;
        // F10 while running steps one frame (the frame stops at line 3).
        press(&ctx, &mut core, &mut ui, egui::Key::F10, none);
        assert_eq!(frame(&core), 1);
        assert_eq!(core.debug_pause().unwrap().frames[0].line, 3);
        // Paused: F10 steps over a line, Shift+F11 steps out, F5 continues.
        press(&ctx, &mut core, &mut ui, egui::Key::F10, none);
        assert_eq!(core.debug_pause().unwrap().frames[0].line, 4);
        press(
            &ctx,
            &mut core,
            &mut ui,
            egui::Key::F11,
            egui::Modifiers::SHIFT,
        );
        assert!(
            !core.is_debug_paused(),
            "stepping out of the hook ends the frame"
        );
        assert_eq!(frame(&core), 1);
        press(&ctx, &mut core, &mut ui, egui::Key::F10, none);
        // The pending step stops on the first line of the next frame.
        assert_eq!(core.debug_pause().unwrap().frames[0].line, 3);
        press(&ctx, &mut core, &mut ui, egui::Key::F5, none);
        assert!(!core.is_debug_paused());
        assert!(core.is_playing(), "F5 continued instead of stopping play");
        // Not paused: F5 is Play/Stop again.
        press(&ctx, &mut core, &mut ui, egui::Key::F5, none);
        assert!(!core.is_playing());
    }

    #[test]
    fn break_reaches_the_debugger_while_the_game_has_the_keyboard() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = playing_core(dir.path());
        let ctx = egui::Context::default();
        let mut ui = UiState::default();
        core.start_play().unwrap();
        ui.game_input = true;
        let none = egui::Modifiers::NONE;
        // Other editor keys stay with the game (F5 would stop play).
        press(&ctx, &mut core, &mut ui, egui::Key::F5, none);
        assert!(core.is_playing());
        press(&ctx, &mut core, &mut ui, egui::Key::F6, none);
        core.tick(1.0 / 60.0);
        assert_eq!(core.debug_pause().unwrap().reason, "pause");
        // Asking again while paused is refused with a reason.
        assert!(core.debug_request_pause().is_err());
    }

    #[test]
    fn debug_commands_precede_the_commands_sharing_their_keys() {
        // Shortcuts are matched in `shortcut_order`: most modifiers first,
        // then palette order, so F5/F10 reach the debugger first (and fall
        // through to Play/Step while it is disabled).
        let order = commands::shortcut_order();
        let pos = |c: Command, alternate: bool| {
            order
                .iter()
                .position(|(x, _, alt)| *x == c && *alt == alternate)
                .unwrap()
        };
        assert!(pos(Command::DebugContinue, false) < pos(Command::PlayToggle, true));
        assert!(pos(Command::DebugStepOver, false) < pos(Command::Step, true));
        // egui matches F11 shortcuts with Shift held too.
        assert!(pos(Command::DebugStepOut, false) < pos(Command::DebugStepInto, false));
        assert!(Command::ALL.contains(&Command::ShowDebug));
    }

    #[test]
    fn commands_drive_a_paused_game_and_reveal_the_location() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = playing_core(dir.path());
        let ctx = egui::Context::default();
        let mut ui = UiState::default();
        toggle(&mut core, &mut ui, "scripts/c.spk", 3);
        assert_eq!(core.breakpoints_in("scripts/c.spk").len(), 1);
        assert!(!Command::DebugContinue.enabled(&core));
        assert!(!Command::DebugPause.enabled(&core));

        core.start_play().unwrap();
        ui.game_input = true;
        assert!(Command::DebugPause.enabled(&core));
        core.tick(1.0 / 60.0);
        assert!(core.is_debug_paused());
        assert!(Command::DebugContinue.enabled(&core));
        assert!(!Command::DebugPause.enabled(&core));

        // The new pause is revealed once: the script opens at the line, the
        // Debug panel is requested and the game loses the keyboard.
        frame_update(&mut core, &mut ui);
        assert!(!ui.game_input);
        assert!(ui.tab_requests.contains(&Tab::Debug));
        assert!(
            ui.tab_requests
                .contains(&Tab::Script("scripts/c.spk".into()))
        );
        assert_eq!(ui.scripts["scripts/c.spk"].goto.map(|g| g.0), Some(3));
        ui.tab_requests.clear();
        frame_update(&mut core, &mut ui);
        assert!(ui.tab_requests.is_empty());

        commands::run(Command::DebugStepOver, &ctx, &mut core, &mut ui);
        let p = core.debug_pause().unwrap();
        assert_eq!((p.reason.as_str(), p.frames[0].line), ("step", 4));
        frame_update(&mut core, &mut ui);
        assert_eq!(ui.scripts["scripts/c.spk"].goto.map(|g| g.0), Some(4));

        commands::run(Command::DebugContinue, &ctx, &mut core, &mut ui);
        assert!(!core.is_debug_paused());
        frame_update(&mut core, &mut ui);
        assert!(ui.game_input, "the game gets the keyboard back");
        ui.game_input = false;
        // Breakpoint removed from the Debug panel: the game runs on.
        toggle(&mut core, &mut ui, "scripts/c.spk", 3);
        core.tick(1.0 / 60.0);
        assert!(!core.is_debug_paused());
        commands::run(Command::DebugPause, &ctx, &mut core, &mut ui);
        core.tick(1.0 / 60.0);
        assert_eq!(core.debug_pause().unwrap().reason, "pause");
        commands::run(Command::ShowDebug, &ctx, &mut core, &mut ui);
        assert!(ui.tab_requests.contains(&Tab::Debug));
    }
}
