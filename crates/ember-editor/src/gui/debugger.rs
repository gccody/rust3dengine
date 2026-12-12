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
//!
//! Breakpoints can be conditional, stop on some hits only, or log instead
//! of stopping (logpoints); [`edit_dialog`] edits that, opened from the
//! gutter's context menu or the Breakpoints list. While paused, hovering a
//! name in the paused script shows its value ([`hover_expression`]), and a
//! step that lands in another hook or entity says so above the call stack,
//! so a jump from `player.spk` into `camera.spk` is never a surprise.

use egui::{Color32, RichText, Ui};
use ember_runtime::core::EntityId;
use ember_runtime::scripts::{BreakpointRule, DebugPause, DebugVar, HitCount};

use super::commands::{self, Command};
use super::icons;
use super::script_editor;
use super::state::{Dialog, Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::debugger::LineShift;
use crate::core::state_machines::{MachineEntry, Transition};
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
    /// Where the previous pause was (to notice a step into another hook).
    pub last_stop: Option<StopPlace>,
    /// "Now in …" after a step that landed in another hook or entity.
    pub landed: Option<String>,
    /// The script was last resumed with a step (not Continue).
    pub stepped: bool,
}

/// Where a pause happened: the entity and the hook it was running (the
/// outermost frame).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopPlace {
    /// Entity id.
    pub entity: u64,
    /// The entity's script.
    pub script: String,
    /// The hook (`on_update`, `on_message`, ...).
    pub hook: String,
}

impl StopPlace {
    /// The place of a pause.
    pub fn of(p: &DebugPause) -> Self {
        StopPlace {
            entity: p.entity,
            script: p.script.clone(),
            hook: p
                .frames
                .last()
                .map(|f| f.function.clone())
                .unwrap_or_default(),
        }
    }
}

/// After a step (`stepped`: the call was resumed with one; it may also
/// end on a breakpoint), when execution is now in another hook or entity
/// than at the previous pause (the step ran off the end of a hook): a line
/// saying where, e.g. `Now in camera.spk · on_update of Camera (12)`.
pub fn landing_note(prev: Option<&StopPlace>, p: &DebugPause, stepped: bool) -> Option<String> {
    if p.reason != "step" && !stepped {
        return None;
    }
    let now = StopPlace::of(p);
    if prev? == &now {
        return None;
    }
    // The current (innermost) frame's file and function, of the entity
    // whose script runs it: a step into a function another entity's hook
    // called through a script handle names that function, not the hook
    // at the bottom of the stack.
    let (file, function) = p
        .frames
        .first()
        .map_or((p.script.as_str(), now.hook.as_str()), |f| {
            (f.path.as_str(), f.function.as_str())
        });
    Some(format!(
        "Now in {} · {} of {} ({})",
        file.rsplit('/').next().unwrap_or(file),
        function,
        p.entity_name,
        p.entity
    ))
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

/// Adds `expr` to the watch list (the script editor's "Add to Watch") and
/// shows the Debug panel with it.
pub fn add_watch(core: &mut EditorCore, ui: &mut UiState, expr: &str) {
    let list = core.debug_settings().watches.clone();
    match with_watch(&list, expr) {
        Some(next) => {
            let r = core.set_watches(next);
            ui.report(r, |()| {
                format!("Watching `{}` in the Debug panel", expr.trim())
            });
        }
        None => ui.status(format!("`{}` is already watched", expr.trim())),
    }
    ui.focus_tab(Tab::Debug);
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
        ui.debug.stepped = action != DebugAction::Continue;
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
    if !core.is_playing() {
        ui.debug.last_stop = None;
        ui.debug.landed = None;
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
    ui.debug.landed = landing_note(ui.debug.last_stop.as_ref(), &pause, ui.debug.stepped);
    ui.debug.last_stop = Some(StopPlace::of(&pause));
    if let Some(note) = &ui.debug.landed {
        ui.status(note.clone());
    }
    ui.focus_tab(Tab::Debug);
    // Whatever is held (a game key, a letter mid-typing elsewhere) must
    // not reach the editor's widgets.
    ui.input_guard.swallow_held_keys();
    if let Some(f) = pause.frames.first() {
        // Shown, not focused: the code takes the keyboard only when the
        // user clicks into it, so a game key can never type into it.
        script_editor::reveal_at(core, ui, &f.path, f.line as usize, f.col as usize);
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
        let tip = step_tooltip(cmd, m.ctx());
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
                    if let Some(note) = &ui.debug.landed {
                        u.add(
                            egui::Label::new(
                                RichText::new(format!("{}  {note}", icons::ARROW_RIGHT))
                                    .color(PALETTE.accent),
                            )
                            .wrap(),
                        )
                        .on_hover_text(
                            "The step ran past the end of the previous hook, so the debugger stopped at the next script line the game ran",
                        );
                    }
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
            state_machines(u, core);
            coroutines(u, core, ui);
            signals(u, core);
        });
}

/// Transitions a state machine card lists (newest first).
pub const SHOWN_TRANSITIONS: usize = 5;

/// A state machine's headline: `brain   Chase   2.4 s`.
pub fn machine_summary(m: &MachineEntry) -> String {
    format!("{}   {}   {:.1} s", m.variable, m.state, m.elapsed)
}

/// One transition as a card lists it: `Idle → Chase  after 1.0 s  (2.3 s
/// ago)`; several changes in one frame say how many.
pub fn transition_line(t: &Transition, now: f64) -> String {
    let arrow = if t.count > 1 {
        format!(
            "{} → … → {}  ({} changes in one frame)",
            t.from, t.to, t.count
        )
    } else {
        format!("{} → {}", t.from, t.to)
    };
    format!(
        "{arrow}  after {:.1} s  ({:.1} s ago)",
        t.after,
        (now - t.at).max(0.0)
    )
}

/// A state machine's live card: the current state and its clock, then the
/// latest transitions (newest first).
pub fn machine_card(u: &mut Ui, m: &MachineEntry, now: f64) {
    u.label(
        RichText::new(format!("{}  {}", icons::GRAPH, machine_summary(m)))
            .monospace()
            .color(PALETTE.accent),
    )
    .on_hover_text(format!(
        "`{}` in {}: an ember/state_machine.spk machine, in state {} for {:.2} s ({} changes so far)",
        m.variable, m.script, m.state, m.elapsed, m.changes
    ));
    if m.recent.is_empty() {
        u.label(
            RichText::new("    no change since Play")
                .small()
                .color(PALETTE.text_faint),
        );
    }
    for t in m.recent.iter().rev().take(SHOWN_TRANSITIONS) {
        u.label(
            RichText::new(format!("    {}", transition_line(t, now)))
                .monospace()
                .small()
                .color(PALETTE.text_dim),
        );
    }
}

/// Every state machine of the running game, by entity: a click selects
/// the entity (its inspector shows the same card under its script).
fn state_machines(u: &mut Ui, core: &mut EditorCore) {
    let Some(play) = &core.play else {
        return;
    };
    let now = play.sim.state.time.elapsed;
    let list: Vec<MachineEntry> = core.state_machines(None).into_iter().cloned().collect();
    if list.is_empty() {
        return;
    }
    let mut select = None;
    section(
        u,
        "debug_state_machines",
        "State Machines",
        Some(list.len()),
        |u| {
            for m in &list {
                let name = core.active_world().name(m.entity).to_string();
                if u.selectable_label(false, RichText::new(&name).strong())
                    .on_hover_text("Select this entity")
                    .clicked()
                {
                    select = Some(m.entity);
                }
                machine_card(u, m, now);
            }
        },
    );
    if let Some(e) = select {
        core.selection.set(Some(e));
    }
}

/// Longest list of coroutines the Debug panel draws (the rest are
/// counted; `debug.coroutines` over RPC lists them all).
pub const MAX_LISTED_COROUTINES: usize = 200;

/// One coroutine as the Coroutines list shows it:
/// `Door  open_slowly   wait 0.50 s   door.spk:12`.
pub fn coroutine_line(c: &ember_runtime::CoroutineEntry) -> String {
    let who = if c.entity_name.is_empty() {
        format!("#{}", c.entity)
    } else {
        c.entity_name.clone()
    };
    let what = if c.running {
        "running (paused here)".to_string()
    } else {
        c.wait.clone()
    };
    let inside = if c.at_function.is_empty() || c.at_function == c.function {
        String::new()
    } else {
        format!(" in {}", c.at_function)
    };
    if c.line == 0 {
        format!("{who}  {}{inside}   {what}", c.function)
    } else {
        format!(
            "{who}  {}{inside}   {what}   {}",
            c.function,
            location(&c.path, c.line)
        )
    }
}

/// The running game's suspended coroutines: what each waits for and where;
/// a click opens the line it waits at.
fn coroutines(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Ok(list) = core.debug_coroutines(None) else {
        return;
    };
    let mut open: Option<(String, u32)> = None;
    section(u, "debug_coroutines", "Coroutines", Some(list.len()), |u| {
        if list.is_empty() {
            widgets::hint(
                u,
                "No coroutine is running. Functions that `wait` (started with `start(f)`, or hooks such as `on_start` that wait) show here while they are suspended.",
            );
        }
        for c in list.iter().take(MAX_LISTED_COROUTINES) {
            let color = if c.running { EXEC_ARROW } else { PALETTE.text };
            let r = u
                .selectable_label(
                    false,
                    RichText::new(coroutine_line(c)).monospace().color(color),
                )
                .on_hover_text(format!(
                    "Coroutine {} of {} (entity {}), started as `{}`{}",
                    c.id,
                    c.script,
                    c.entity,
                    c.function,
                    if c.line == 0 {
                        ": it runs in this frame's coroutine pass".to_string()
                    } else {
                        format!(", waiting at {}:{}", c.path, c.line)
                    }
                ));
            if r.clicked() && c.line > 0 {
                open = Some((c.path.clone(), c.line));
            }
        }
        if list.len() > MAX_LISTED_COROUTINES {
            u.label(
                RichText::new(format!(
                    "{} more not shown",
                    list.len() - MAX_LISTED_COROUTINES
                ))
                .small()
                .color(PALETTE.text_dim),
            );
        }
    });
    if let Some((path, line)) = open {
        script_editor::open_at(core, ui, &path, Some((line as usize, 1)));
    }
}

/// One delivered signal as the Signals list shows it:
/// `Door.opened → Lamp.turn_on()`. `name` gives the current name of a live
/// entity (`None` once destroyed); destroyed entities keep the name they
/// had when the signal ran, marked "(destroyed)".
pub fn signal_line(
    r: &ember_runtime::signals::SignalRecord,
    name: impl Fn(EntityId) -> Option<String>,
) -> String {
    let shown = |id: EntityId, then: &str| match name(id) {
        Some(n) if !n.is_empty() => n,
        Some(_) => format!("#{}", id.0),
        None if then.is_empty() => format!("#{} (destroyed)", id.0),
        None => format!("{then} (destroyed)"),
    };
    format!(
        "{}.{} {} {}.{}()",
        shown(r.source, &r.source_name),
        r.signal,
        icons::ARROW_RIGHT,
        shown(r.target, &r.target_name),
        r.function
    )
}

/// The latest signal deliveries of the running game (newest first) and
/// the number of connections made in code.
fn signals(u: &mut Ui, core: &EditorCore) {
    let Some(play) = &core.play else {
        return;
    };
    let state = &play.sim.state;
    let recent = state.recent_signals();
    let in_code = state.code_connections().len();
    section(u, "debug_signals", "Signals", Some(recent.len()), |u| {
        if recent.is_empty() {
            widgets::hint(
                u,
                "No signal delivered yet. Connected signals (`emit opened()` with a connection in the inspector's Events or `connect` in code) show here as they run.",
            );
        }
        let name = |id: EntityId| state.world.contains(id).then(|| state.world.name(id));
        let plain = |id: EntityId, then: &str| match name(id) {
            Some(n) => n,
            None => format!("{then} (destroyed)"),
        };
        for r in recent.iter().rev() {
            let file = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
            u.horizontal(|u| {
                u.label(
                    RichText::new(format!("#{}", r.frame))
                        .small()
                        .color(PALETTE.text_faint),
                );
                u.label(RichText::new(signal_line(r, name)).monospace())
                    .on_hover_text(format!(
                        "{} emitted `{}`; {} ran `{}` ({}). Connected {}.",
                        file(&r.script),
                        r.signal,
                        plain(r.target, &r.target_name),
                        r.function,
                        file(&r.target_script),
                        if r.editor {
                            "in the inspector's Events"
                        } else {
                            "in code"
                        }
                    ));
            });
        }
        if in_code > 0 {
            u.label(
                RichText::new(format!("{in_code} connection(s) made in code are alive"))
                    .small()
                    .color(PALETTE.text_dim),
            );
        }
    });
}

/// Short button text of a debugger command ("Step Over").
pub fn step_label(cmd: Command) -> &'static str {
    match cmd {
        Command::DebugContinue => "Continue",
        Command::DebugPause => "Pause",
        Command::DebugStepOver => "Step Over",
        Command::DebugStepInto => "Step Into",
        Command::DebugStepOut => "Step Out",
        other => other.label(),
    }
}

/// Tooltip of a debugger button: name, shortcut and what it does, so the
/// glyph-only buttons of the title bar are learnable.
pub fn step_tooltip(cmd: Command, ctx: &egui::Context) -> String {
    let what = match cmd {
        Command::DebugContinue => "Run until the next breakpoint.",
        Command::DebugPause => "Stop the scripts at the next line they run.",
        Command::DebugStepOver => {
            "Run the current line and stop at the next one, without stopping inside the functions it calls."
        }
        Command::DebugStepInto => {
            "Run to the first line of the function the current line calls (also one in another script, called through a script handle), or to the next line."
        }
        Command::DebugStepOut => {
            "Finish the current function and stop in the code that called it, also in another script that called it through a script handle (a function a signal or message called has no caller there: the game goes on)."
        }
        _ => "",
    };
    let name = step_label(cmd);
    let head = match cmd.shortcut() {
        Some(_) => format!("{name} ({})", cmd.shortcut_text(ctx)),
        None => name.to_string(),
    };
    if what.is_empty() {
        head
    } else {
        format!("{head}\n{what}")
    }
}

/// The word of a debugger button in a narrow panel ("Over" for Step
/// Over): the toolbar keeps a word beside every icon down to about
/// 300 px, the width of a docked panel on a 1366 px laptop screen.
pub fn step_word(cmd: Command) -> &'static str {
    match cmd {
        Command::DebugStepOver => "Over",
        Command::DebugStepInto => "Into",
        Command::DebugStepOut => "Out",
        other => step_label(other),
    }
}

/// How much text the Debug panel's buttons carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarText {
    /// Icon and full name ("Step Over").
    Full,
    /// Icon and one word ("Over").
    Short,
    /// Icon only (the name is in the tooltip).
    Icons,
}

const DEBUG_BUTTONS: [Command; 5] = [
    Command::DebugContinue,
    Command::DebugPause,
    Command::DebugStepOver,
    Command::DebugStepInto,
    Command::DebugStepOut,
];

/// The most text that fits in `width` when the buttons' texts are
/// `measure`d (`measure` gives a text's width in points): full names on
/// one row when they fit, otherwise one word per button (wrapping to a
/// second row in a narrow dock rather than dropping the words), and icons
/// only when not even two short buttons fit on a row.
pub fn toolbar_text(width: f32, spacing: f32, measure: impl Fn(&str) -> f32) -> ToolbarText {
    let total = |word: fn(Command) -> &'static str| -> f32 {
        DEBUG_BUTTONS
            .iter()
            .map(|&c| measure(&format!("{}  {}", c.icon(), word(c))) + 2.0 * BUTTON_PAD + spacing)
            .sum()
    };
    let widest_two = 2.0
        * DEBUG_BUTTONS
            .iter()
            .map(|&c| {
                measure(&format!("{}  {}", c.icon(), step_word(c))) + 2.0 * BUTTON_PAD + spacing
            })
            .fold(0.0, f32::max);
    if total(step_label) <= width {
        ToolbarText::Full
    } else if widest_two <= width {
        ToolbarText::Short
    } else {
        ToolbarText::Icons
    }
}

/// Horizontal padding egui adds inside a button (each side).
const BUTTON_PAD: f32 = 4.0;

fn toolbar(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, ctx: &egui::Context) {
    let font = egui::TextStyle::Button.resolve(u.style());
    let spacing = u.spacing().item_spacing.x;
    let mode = toolbar_text(u.available_width(), spacing, |t| {
        u.painter()
            .layout_no_wrap(t.to_string(), font.clone(), PALETTE.text)
            .size()
            .x
    });
    u.horizontal_wrapped(|u| {
        for cmd in DEBUG_BUTTONS {
            let tip = step_tooltip(cmd, ctx);
            let enabled = cmd.enabled(core);
            let text = match mode {
                ToolbarText::Full => RichText::new(format!("{}  {}", cmd.icon(), step_label(cmd))),
                ToolbarText::Short => RichText::new(format!("{}  {}", cmd.icon(), step_word(cmd))),
                ToolbarText::Icons => RichText::new(cmd.icon()).size(15.0),
            };
            let b = egui::Button::new(text).min_size(egui::vec2(28.0, 24.0));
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

/// The line above the sender's frames of a paused signal receiver or
/// message handler.
pub fn origin_heading(o: &ember_runtime::scripts::DebugOrigin) -> String {
    let script = o.script.rsplit('/').next().unwrap_or(&o.script);
    let mut s = format!(
        "{}  {} by {} (#{}, {script})",
        icons::LINK,
        o.describe(),
        o.source_name,
        o.source
    );
    if o.frames.is_empty() {
        s.push_str(" — before breakpoints were set, so its lines were not recorded");
    }
    s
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
        // A connected function or message handler: the code that emitted
        // the signal or sent the message (it has returned already; its
        // lines open, its variables are gone).
        if let Some(o) = &p.origin {
            u.add_space(2.0);
            u.add(
                egui::Label::new(
                    RichText::new(origin_heading(o))
                        .small()
                        .color(PALETTE.text_dim),
                )
                .wrap(),
            )
            .on_hover_text(
                "Signals and messages are delivered after the call that sent them returns, so the sender's frames are shown as they were at the emit or send (click one to open its line).",
            );
            for f in &o.frames {
                let text = RichText::new(format!(
                    "  {}   {}",
                    if f.function.is_empty() {
                        "send"
                    } else {
                        &f.function
                    },
                    location(&f.path, f.line)
                ))
                .monospace()
                .color(PALETTE.text_dim);
                if u.selectable_label(false, text)
                    .on_hover_text(format!("{}:{}:{} (sent from here)", f.path, f.line, f.col))
                    .clicked()
                {
                    open = Some((f.path.clone(), f.line, f.col));
                }
            }
        }
    });
    if let Some(i) = select {
        ui.debug.frame = i;
    }
    if let Some((path, line, col)) = open {
        script_editor::open_at(core, ui, &path, Some((line as usize, col as usize)));
    }
}

/// One variable as an expandable tree row (name, type, value; arrays,
/// maps and structs open into their elements). Used by the Debug panel and
/// the inspector's live script variables.
pub(crate) fn var_tree(u: &mut Ui, v: &DebugVar, id: egui::Id) {
    // Name and type first, the value last: a long value is what gets cut
    // (with the full text on hover, and a click on a leaf's value shows it
    // wrapped below the row).
    let full_id = id.with("full");
    let mut full = u
        .ctx()
        .data(|d| d.get_temp::<bool>(full_id))
        .unwrap_or(false);
    let leaf = v.children.is_empty();
    let row = |u: &mut Ui, full: &mut bool| {
        // A long name (a watch expression) takes at most half the row, so
        // the value always shows; the whole name is on hover.
        let name_w = (u.available_width() * 0.5).max(48.0);
        u.scope(|u| {
            u.set_max_width(name_w);
            u.add(
                egui::Label::new(RichText::new(&v.name).monospace().color(PALETTE.text)).truncate(),
            );
        });
        u.label(RichText::new(&v.ty).small().color(PALETTE.text_faint));
        u.label(RichText::new("=").color(PALETTE.text_faint));
        let r = u.add(
            egui::Label::new(RichText::new(&v.value).monospace().color(PALETTE.accent))
                .truncate()
                .show_tooltip_when_elided(false)
                .sense(egui::Sense::click()),
        );
        let r = r.on_hover_ui(|t| {
            t.set_max_width(480.0);
            t.label(RichText::new(format!("{}: {}", v.name, v.ty)).small());
            t.add(egui::Label::new(RichText::new(&v.value).monospace()).wrap());
        });
        if leaf && r.clicked() {
            *full = !*full;
        }
        r.context_menu(|m| {
            if m.button(format!("{}  Copy value", icons::COPY)).clicked() {
                m.ctx().copy_text(v.value.clone());
                m.close();
            }
        });
    };
    if leaf {
        u.horizontal(|u| {
            u.add_space(18.0);
            row(u, &mut full);
        });
        if full {
            u.horizontal(|u| {
                u.add_space(26.0);
                u.add(
                    egui::Label::new(RichText::new(&v.value).monospace().color(PALETTE.accent))
                        .wrap()
                        .selectable(true),
                );
            });
        }
        u.ctx().data_mut(|d| d.insert_temp(full_id, full));
    } else {
        egui::collapsing_header::CollapsingState::load_with_default_open(u.ctx(), id, false)
            .show_header(u, |u| row(u, &mut full))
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
    let live = (!paused && core.is_playing()).then(|| core.live_watch_context());
    if live.is_some() && !results.is_empty() {
        // Live values follow the game frame by frame.
        u.ctx().request_repaint();
    }
    let mut remove = None;
    let mut add = false;
    section(u, "debug_watch", "Watch", Some(results.len()), |u| {
        match &live {
            Some(Some((id, name))) => {
                u.label(
                    RichText::new(format!("{}  Live · {name} ({})", icons::EYE, id.0))
                        .small()
                        .color(PALETTE.accent),
                )
                .on_hover_text("While the game runs, watches read the selected entity's script variables every frame (only reading: they cannot change the game). Select another entity to watch its scripts; when paused they show the selected stack frame.");
            }
            Some(None) if !results.is_empty() => {
                widgets::hint(
                    u,
                    "Select an entity that runs a script to watch its variables live.",
                );
            }
            _ => {}
        }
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
                    (None, _) if w.out_of_scope => {
                        // A local of another function, a variable declared
                        // further down: normal while stepping, not an error.
                        u.horizontal_wrapped(|u| {
                            u.add(
                                egui::Label::new(
                                    RichText::new(&w.expr).monospace().color(PALETTE.text_dim),
                                )
                                .wrap(),
                            );
                            u.label(
                                RichText::new("not in scope")
                                    .small()
                                    .italics()
                                    .color(PALETTE.text_faint),
                            )
                            .on_hover_text(w.error.as_deref().unwrap_or_default());
                        });
                    }
                    // A long expression wraps, and its error goes on the
                    // lines below it (never squeezed beside it).
                    (None, err) => {
                        u.vertical(|u| {
                            u.add(egui::Label::new(RichText::new(&w.expr).monospace()).wrap());
                            if paused || w.live {
                                u.add(
                                    egui::Label::new(
                                        RichText::new(err.as_deref().unwrap_or("cannot evaluate"))
                                            .small()
                                            .color(PALETTE.error),
                                    )
                                    .wrap(),
                                );
                            }
                        })
                        .inner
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
    let mut edit = None;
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
                let rule = core.breakpoint_rule(path, *line);
                u.horizontal(|u| {
                    if widgets::icon_button(u, icons::X, "Remove this breakpoint").clicked() {
                        remove = Some((path.clone(), *line));
                    }
                    if widgets::icon_button(
                        u,
                        icons::PENCIL_SIMPLE,
                        "Edit: condition, hit count, log message",
                    )
                    .clicked()
                    {
                        edit = Some((path.clone(), *line));
                    }
                    let marker = if rule.is_some_and(|r| r.log.is_some()) {
                        icons::DIAMOND
                    } else {
                        icons::RECORD
                    };
                    u.label(RichText::new(marker).color(BREAKPOINT));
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
                    if let Some(r) = rule {
                        u.add(
                            egui::Label::new(
                                RichText::new(r.describe()).small().color(PALETTE.text_dim),
                            )
                            .truncate(),
                        );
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
    if let Some((path, line)) = edit {
        let edit = BreakpointEdit::for_saved_line(core, ui, &path, line, false);
        ui.dialog = Some(Dialog::Breakpoint(Box::new(edit)));
    }
}

/// When a breakpoint being edited stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitKind {
    /// Every time (its condition holds).
    Always,
    /// Only on hit N.
    Equals,
    /// From hit N on.
    AtLeast,
    /// Every N-th hit.
    Every,
}

impl HitKind {
    const ALL: [HitKind; 4] = [
        HitKind::Always,
        HitKind::Equals,
        HitKind::AtLeast,
        HitKind::Every,
    ];

    fn label(self) -> &'static str {
        match self {
            HitKind::Always => "every time",
            HitKind::Equals => "only on hit",
            HitKind::AtLeast => "from hit",
            HitKind::Every => "every Nth hit, N =",
        }
    }
}

/// The breakpoint being edited in the Breakpoint dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BreakpointEdit {
    /// Script.
    pub path: String,
    /// Line in the saved script (what the game runs).
    pub line: u32,
    /// The line as the script editor shows it (unsaved edits included).
    pub shown: u32,
    /// Condition text.
    pub condition: String,
    /// When it stops.
    pub hit: HitKind,
    /// The hit count's N.
    pub hit_n: u64,
    /// Log instead of stopping.
    pub logpoint: bool,
    /// The logpoint's message.
    pub message: String,
}

impl BreakpointEdit {
    /// Edits the breakpoint at saved line `line` (its current rule, or a
    /// new one; `logpoint` starts a new rule as a logpoint).
    pub fn for_saved_line(
        core: &EditorCore,
        ui: &UiState,
        path: &str,
        line: u32,
        logpoint: bool,
    ) -> Self {
        let shown = ui
            .scripts
            .get(path)
            .filter(|d| d.dirty())
            .and_then(|d| LineShift::new(&d.saved, &d.text).map(line))
            .unwrap_or(line);
        let rule = core.breakpoint_rule(path, line).cloned();
        let (hit, hit_n) = match rule.as_ref().and_then(|r| r.hit_count) {
            None => (HitKind::Always, 2),
            Some(HitCount::Equals(n)) => (HitKind::Equals, n),
            Some(HitCount::AtLeast(n)) => (HitKind::AtLeast, n),
            Some(HitCount::Every(n)) => (HitKind::Every, n),
        };
        let rule = rule.unwrap_or_default();
        BreakpointEdit {
            path: path.to_string(),
            line,
            shown,
            condition: rule.condition.unwrap_or_default(),
            hit,
            hit_n,
            logpoint: rule.log.is_some() || logpoint,
            message: rule.log.unwrap_or_default(),
        }
    }

    /// Edits the breakpoint at line `shown` of the script as the editor
    /// shows it.
    pub fn for_shown_line(
        core: &EditorCore,
        ui: &UiState,
        path: &str,
        shown: u32,
        logpoint: bool,
    ) -> Self {
        let line = ui
            .scripts
            .get(path)
            .filter(|d| d.dirty())
            .and_then(|d| LineShift::new(&d.text, &d.saved).map(shown))
            .unwrap_or(shown);
        let line =
            crate::core::debugger::snap_line(line, core.breakable_lines(path, None).as_ref());
        let mut edit = Self::for_saved_line(core, ui, path, line, logpoint);
        if line == shown || !ui.scripts.get(path).is_some_and(|d| d.dirty()) {
            edit.shown = line;
        }
        edit
    }

    /// The rule as edited.
    pub fn rule(&self) -> BreakpointRule {
        let n = self.hit_n.max(1);
        BreakpointRule {
            condition: Some(self.condition.clone()),
            hit_count: match self.hit {
                HitKind::Always => None,
                HitKind::Equals => Some(HitCount::Equals(n)),
                HitKind::AtLeast => Some(HitCount::AtLeast(n)),
                HitKind::Every => Some(HitCount::Every(n)),
            },
            log: self.logpoint.then(|| self.message.clone()),
        }
        .normalized()
    }
}

/// The Breakpoint dialog: condition, hit count and logpoint message of one
/// breakpoint (saved and applied to the running game on OK).
pub fn edit_dialog(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    mut e: BreakpointEdit,
) {
    let title = format!("Breakpoint at {}", location(&e.path, e.shown));
    let mut remove = false;
    let ((ok, cancel), esc) = super::dialogs::modal(
        ctx,
        "breakpoint_rule",
        &title,
        icons::RECORD,
        440.0,
        |u| {
            widgets::row_with_tip(
                u,
                "Condition",
                Some(
                    "A Spark expression over the paused line's variables, like a watch: stop only when it is true. Empty: always.",
                ),
                |u| {
                    let r = u.add(
                        egui::TextEdit::singleline(&mut e.condition)
                            .hint_text("hp <= 0 and other.name == \"Boss\"")
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .char_limit(spark::debug::MAX_WATCH_LEN),
                    );
                    super::dialogs::autofocus(u, &r, None);
                },
            );
            widgets::row_with_tip(
                u,
                "Stop",
                Some(
                    "Counted while the condition holds, from the start of play or the last change of this breakpoint.",
                ),
                |u| {
                    egui::ComboBox::from_id_salt("bp_hit_kind")
                        .selected_text(e.hit.label())
                        .truncate()
                        .show_ui(u, |u| {
                            for k in HitKind::ALL {
                                u.selectable_value(&mut e.hit, k, k.label());
                            }
                        });
                    if e.hit != HitKind::Always {
                        u.add(egui::DragValue::new(&mut e.hit_n).range(1..=1_000_000_000));
                    }
                },
            );
            widgets::row_with_tip(
                u,
                "Logpoint",
                Some(
                    "Write a message to the console instead of stopping (the game keeps running).",
                ),
                |u| u.checkbox(&mut e.logpoint, "log a message instead of stopping"),
            );
            if e.logpoint {
                widgets::row_with_tip(
                    u,
                    "Message",
                    Some(
                        "Text with {expressions} replaced by their values ({{ and }} for braces).",
                    ),
                    |u| {
                        u.add(
                            egui::TextEdit::singleline(&mut e.message)
                                .hint_text("hit by {other.name}, hp {hp}")
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY)
                                .char_limit(ember_runtime::scripts::MAX_LOG_MESSAGE),
                        );
                    },
                );
            }
            let rule = e.rule();
            let summary = if rule.is_plain() {
                "A plain breakpoint: stops every time.".to_string()
            } else if rule.log.is_some() {
                format!("Logs, never stops: {}", rule.describe())
            } else {
                format!("Stops {}", rule.describe())
            };
            u.add_space(4.0);
            u.add(
                egui::Label::new(RichText::new(summary).small().color(PALETTE.text_faint)).wrap(),
            );
            let (ok, cancel) = super::dialogs::buttons(u, "OK", true);
            if u.button(format!("{}  Remove breakpoint", icons::TRASH))
                .clicked()
            {
                remove = true;
            }
            (ok, cancel)
        },
    );
    if remove {
        ui.dialog = None;
        let lines: Vec<u32> = core
            .breakpoints_in(&e.path)
            .into_iter()
            .filter(|l| *l != e.line)
            .collect();
        let r = core.set_breakpoints(&e.path, &lines);
        let name = location(&e.path, e.shown);
        ui.report(r, |_| format!("Breakpoint removed from {name}"));
    } else if cancel || esc {
        ui.dialog = None;
    } else if ok {
        ui.dialog = None;
        let rule = e.rule();
        let r = core.set_breakpoint_rule(&e.path, e.line, &rule);
        let name = location(&e.path, e.shown);
        ui.report(r, |_| {
            if rule.is_plain() {
                format!("Breakpoint at {name}")
            } else if rule.log.is_some() {
                format!("Logpoint at {name}: {}", rule.describe())
            } else {
                format!("Breakpoint at {name} stops {}", rule.describe())
            }
        });
    } else {
        ui.dialog = Some(Dialog::Breakpoint(Box::new(e)));
    }
}

/// The expression to show the value of when hovering byte `at` of a
/// script while paused: the name under the pointer with the `a.b.` path in
/// front of it (`player.hp` when hovering `hp`), or `None` off a name (or
/// on a keyword or number).
pub fn hover_expression(text: &str, at: usize) -> Option<&str> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    if at > text.len() || !text.is_char_boundary(at) {
        return None;
    }
    let end = at
        + text[at..]
            .find(|c: char| !ident(c))
            .unwrap_or(text.len() - at);
    let word_start = text[..at].rfind(|c: char| !ident(c)).map_or(0, |i| i + 1);
    if word_start == end {
        return None;
    }
    // Walk back over `name.` segments.
    let mut start = word_start;
    while start > 0 && text[..start].ends_with('.') {
        let before = &text[..start - 1];
        let s = before.rfind(|c: char| !ident(c)).map_or(0, |i| i + 1);
        if s == start - 1 {
            break;
        }
        start = s;
    }
    let expr = &text[start..end];
    let first = expr.split('.').next().unwrap_or("");
    let keyword = first != "self" && spark::lexer::TokenKind::keyword(first).is_some();
    if keyword || first.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    Some(expr)
}

/// The value tooltip shown while paused (see [`hover_expression`]).
pub fn value_tooltip(u: &Ui, v: &DebugVar) {
    egui::Tooltip::always_open(
        u.ctx().clone(),
        u.layer_id(),
        egui::Id::unique("debug_value_tip"),
        egui::PopupAnchor::Pointer,
    )
    .show(|t| {
        t.set_max_width(480.0);
        t.horizontal_wrapped(|t| {
            t.label(RichText::new(&v.name).monospace().color(PALETTE.text));
            t.label(RichText::new(&v.ty).small().color(PALETTE.text_faint));
            t.label(RichText::new("=").color(PALETTE.text_faint));
            t.label(RichText::new(&v.value).monospace().color(PALETTE.accent));
        });
        const SHOWN: usize = 12;
        for c in v.children.iter().take(SHOWN) {
            t.horizontal_wrapped(|t| {
                t.add_space(12.0);
                t.label(RichText::new(&c.name).monospace().color(PALETTE.text_dim));
                t.label(RichText::new("=").color(PALETTE.text_faint));
                t.label(RichText::new(&c.value).monospace().color(PALETTE.accent));
            });
        }
        if v.children.len() > SHOWN {
            t.label(
                RichText::new(format!(
                    "… {} more (add it as a watch to see all)",
                    v.children.len() - SHOWN
                ))
                .small()
                .color(PALETTE.text_faint),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn debug_buttons_say_what_they_do_and_keep_words_when_narrow() {
        use super::{ToolbarText, step_tooltip, toolbar_text};
        let ctx = egui::Context::default();
        let tip = step_tooltip(Command::DebugStepOut, &ctx);
        assert!(tip.starts_with("Step Out ("), "{tip}");
        assert!(tip.contains("called it"), "{tip}");
        assert!(tip.contains("script handle"), "{tip}");
        let tip = step_tooltip(Command::DebugStepInto, &ctx);
        assert!(tip.starts_with("Step Into ("), "{tip}");
        assert!(
            tip.contains("another script, called through a script handle"),
            "Step Into enters handle calls: {tip}"
        );
        assert!(!tip.contains("runs to its end"), "{tip}");
        // About 7 points per character, like the default button font.
        let measure = |t: &str| t.chars().count() as f32 * 7.0;
        assert_eq!(toolbar_text(700.0, 4.0, measure), ToolbarText::Full);
        assert_eq!(toolbar_text(350.0, 4.0, measure), ToolbarText::Short);
        assert_eq!(
            toolbar_text(290.0, 4.0, measure),
            ToolbarText::Short,
            "a docked panel at 1366 px keeps the words (on two rows)"
        );
        assert_eq!(toolbar_text(150.0, 4.0, measure), ToolbarText::Icons);
    }

    use super::*;
    use ember_runtime::scripts::DebugFrame;

    #[test]
    fn state_machine_lines_read_like_the_game() {
        let mut m = MachineEntry {
            entity: EntityId(2),
            index: 0,
            script: "scripts/guard.spk".into(),
            variable: "brain".into(),
            state: "Chase".into(),
            elapsed: 2.44,
            changes: 1,
            recent: Default::default(),
        };
        assert_eq!(machine_summary(&m), "brain   Chase   2.4 s");
        let t = Transition {
            from: "Idle".into(),
            to: "Chase".into(),
            at: 3.0,
            after: 1.0,
            count: 1,
        };
        assert_eq!(
            transition_line(&t, 5.3),
            "Idle → Chase  after 1.0 s  (2.3 s ago)"
        );
        let many = Transition { count: 3, ..t };
        assert_eq!(
            transition_line(&many, 3.0),
            "Idle → … → Chase  (3 changes in one frame)  after 1.0 s  (0.0 s ago)"
        );
        m.recent.push_back(many);
        assert_eq!(m.recent.len(), 1);
    }

    #[test]
    fn coroutine_lines_name_the_entity_the_wait_and_the_line() {
        let mut c = ember_runtime::CoroutineEntry {
            entity: 4,
            entity_name: "Door".into(),
            script: "scripts/door.spk".into(),
            id: 1,
            function: "open_slowly".into(),
            at_function: "open_slowly".into(),
            path: "scripts/door.spk".into(),
            line: 12,
            wait: "wait 0.50 s".into(),
            kind: "seconds",
            running: false,
        };
        assert_eq!(
            coroutine_line(&c),
            "Door  open_slowly   wait 0.50 s   door.spk:12"
        );
        c.at_function = "fade".into();
        c.path = "scripts/lib/fx.spk".into();
        c.line = 3;
        c.entity_name.clear();
        assert_eq!(
            coroutine_line(&c),
            "#4  open_slowly in fade   wait 0.50 s   fx.spk:3"
        );
        c.running = true;
        assert!(coroutine_line(&c).contains("running (paused here)"));
        c.running = false;
        c.line = 0;
        c.wait = "starting".into();
        assert_eq!(coroutine_line(&c), "#4  open_slowly in fade   starting");
    }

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
            origin: None,
        }
    }

    #[test]
    fn origin_headings_name_the_signal_or_message_and_its_sender() {
        use ember_runtime::scripts::{DebugOrigin, OriginKind};
        let mut o = DebugOrigin {
            kind: OriginKind::Signal,
            name: "opened".into(),
            source: 4,
            source_name: "Door".into(),
            script: "scripts/door.spk".into(),
            frames: pause().frames,
        };
        let h = origin_heading(&o);
        assert!(
            h.ends_with("signal `opened` emitted by Door (#4, door.spk)"),
            "{h}"
        );
        o.kind = OriginKind::Message;
        o.name = "combat.Hit".into();
        o.frames.clear();
        let h = origin_heading(&o);
        assert!(
            h.contains("message `combat.Hit` sent by Door (#4, door.spk)")
                && h.contains("not recorded"),
            "{h}"
        );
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
    fn a_step_into_another_hook_says_where_it_landed() {
        let mut p = pause();
        let prev = StopPlace::of(&p);
        assert_eq!(prev.hook, "on_update2");
        p.reason = "step".into();
        assert_eq!(landing_note(Some(&prev), &p, true), None, "same hook");
        assert_eq!(landing_note(None, &p, true), None, "first pause");
        let mut other = p.clone();
        other.entity = 9;
        other.entity_name = "Camera".into();
        other.script = "scripts/camera.spk".into();
        other.frames = vec![DebugFrame {
            function: "on_late_update".into(),
            path: "scripts/camera.spk".into(),
            line: 4,
            col: 5,
        }];
        assert_eq!(
            landing_note(Some(&prev), &other, false).as_deref(),
            Some("Now in camera.spk · on_late_update of Camera (9)")
        );
        other.reason = "breakpoint".into();
        assert!(
            landing_note(Some(&prev), &other, true).is_some(),
            "a step that ends on a breakpoint elsewhere"
        );
        assert_eq!(
            landing_note(Some(&prev), &other, false),
            None,
            "after Continue the breakpoint says where"
        );
        // A step into `hurt` of the Player's health script, called through
        // a handle by the Enemy's `on_update`: the current frame's function
        // and entity, not the hook at the bottom of the stack.
        let mut nested = p.clone();
        nested.entity = 4;
        nested.entity_name = "Player".into();
        nested.script = "scripts/health.spk".into();
        nested.frames = vec![
            DebugFrame {
                function: "hurt".into(),
                path: "scripts/health.spk".into(),
                line: 32,
                col: 5,
            },
            DebugFrame {
                function: "on_update".into(),
                path: "scripts/enemy.spk".into(),
                line: 60,
                col: 9,
            },
        ];
        assert_eq!(
            landing_note(Some(&prev), &nested, true).as_deref(),
            Some("Now in health.spk · hurt of Player (4)")
        );
    }

    #[test]
    fn hover_expressions_take_the_path_up_to_the_hovered_name() {
        let text = "let d = other.pos.x + hp * 2 if self.alive";
        let at = |needle: &str, k: usize| text.find(needle).unwrap() + k;
        assert_eq!(hover_expression(text, at("other", 2)), Some("other"));
        assert_eq!(hover_expression(text, at("pos", 1)), Some("other.pos"));
        assert_eq!(hover_expression(text, at(".x", 1)), Some("other.pos.x"));
        assert_eq!(hover_expression(text, at("hp", 0)), Some("hp"));
        assert_eq!(hover_expression(text, at("alive", 0)), Some("self.alive"));
        assert_eq!(hover_expression(text, at("let", 1)), None, "keyword");
        assert_eq!(hover_expression(text, at("2", 0)), None, "number");
        assert_eq!(hover_expression(text, at("+", 0)), None, "operator");
        assert_eq!(hover_expression(text, text.len() + 1), None);
    }

    #[test]
    fn the_breakpoint_dialog_builds_rules() {
        let mut e = BreakpointEdit {
            path: "scripts/p.spk".into(),
            line: 4,
            shown: 4,
            condition: "  ".into(),
            hit: HitKind::Always,
            hit_n: 0,
            logpoint: false,
            message: "ignored".into(),
        };
        assert!(e.rule().is_plain());
        e.hit = HitKind::Every;
        e.condition = " hp < 3 ".into();
        assert_eq!(
            e.rule(),
            BreakpointRule {
                condition: Some("hp < 3".into()),
                hit_count: Some(HitCount::Every(1)),
                log: None,
            }
        );
        e.logpoint = true;
        assert_eq!(e.rule().log.as_deref(), Some("ignored"));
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

    #[test]
    fn long_watches_keep_their_value_and_errors_inside_the_panel() {
        let mut h = crate::gui::harness::Harness::new();
        h.core.write_script("scripts/c.spk", SCRIPT, false).unwrap();
        let id = h.core.create_entity("Counter", None, None).unwrap();
        h.core
            .edit("script", |w, _| {
                w.insert(id, ember_runtime::core::Script::new("scripts/c.spk"))
                    .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
            })
            .unwrap();
        toggle(&mut h.core, &mut h.ui, "scripts/c.spk", 3);
        let long = format!("n{}", " + n".repeat(40));
        let bad = format!("n{} + n.nope", " + n".repeat(40));
        h.core.set_watches(vec![long, bad]).unwrap();
        h.core.start_play().unwrap();
        h.core.tick(1.0 / 60.0);
        assert!(h.core.is_debug_paused());
        h.ui.focus_tab(Tab::Debug);
        h.idle();
        h.idle();
        let panel = h.panel(&Tab::Debug);
        let value = h
            .texts()
            .iter()
            .find(|(t, _)| t == "0")
            .map(|(_, r)| *r)
            .expect("the long watch's value is drawn");
        assert!(
            panel.contains(value.center()),
            "value {value:?} inside the panel {panel:?}"
        );
        let err = h
            .find_containing("has no member `nope`")
            .expect("the error is drawn");
        assert!(
            err.max.x <= panel.max.x + 1.0,
            "the error wraps inside the panel: {err:?} / {panel:?}"
        );
    }

    #[test]
    fn state_machines_are_shown_in_the_debug_panel_and_the_inspector() {
        let mut h = crate::gui::harness::Harness::new();
        h.core
            .write_script(
                "scripts/guard.spk",
                "import \"ember/state_machine.spk\" as fsm\nenum Mode { Idle, Chase }\nvar brain = fsm.start(Mode.Idle)\nvar ticks = 0\nfn on_update(dt: float) {\n    ticks += 1\n    brain.update(dt)\n    if ticks == 3 { brain.go(Mode.Chase) }\n}\n",
                false,
            )
            .unwrap();
        let id = h.core.create_entity("Guard", None, None).unwrap();
        h.core
            .edit("script", |w, _| {
                w.insert(id, ember_runtime::core::Script::new("scripts/guard.spk"))
                    .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
            })
            .unwrap();
        h.core.selection.set(None);
        h.core.start_play().unwrap();
        h.core.set_paused(true).unwrap();
        h.core.step(5, 1.0 / 60.0).unwrap();
        h.ui.focus_tab(Tab::Debug);
        h.idle();
        h.idle();
        let panel = h.panel(&Tab::Debug);
        assert!(
            h.find_in("State Machines  (1)", panel).is_some(),
            "section title: {:?}",
            h.texts_containing("State")
        );
        let card = h
            .find_containing("brain   Chase")
            .expect("the machine's state is drawn");
        assert!(panel.contains(card.center()));
        assert!(
            h.find_containing("Idle → Chase  after 0.0 s").is_some(),
            "the transition is listed: {:?}",
            h.texts_containing("→")
        );
        // The entity's name selects it, and its inspector shows the same card
        // under the script.
        let name = h.find_in("Guard", panel).expect("the entity is named");
        h.click(name.center());
        h.idle();
        assert_eq!(h.core.selection.primary(), Some(id));
        h.ui.focus_tab(Tab::Inspector);
        h.idle();
        h.idle();
        let inspector = h.panel(&Tab::Inspector);
        let cards: Vec<egui::Rect> = h
            .texts()
            .iter()
            .filter(|(t, _)| t.contains("brain   Chase"))
            .map(|(_, r)| *r)
            .collect();
        assert!(
            cards.iter().any(|r| inspector.contains(r.center())),
            "the inspector shows the machine: {cards:?} / {inspector:?}"
        );
    }

    #[test]
    fn signal_rows_keep_the_names_of_destroyed_entities() {
        let r = ember_runtime::signals::SignalRecord {
            frame: 3,
            source: EntityId(1),
            source_name: "Plate".into(),
            script: "scripts/plate.spk".into(),
            signal: "pressed".into(),
            target: EntityId(2),
            target_name: "Gate".into(),
            target_script: "scripts/gate.spk".into(),
            function: "open".into(),
            editor: true,
        };
        let arrow = icons::ARROW_RIGHT;
        assert_eq!(
            signal_line(&r, |id| Some(format!("E{}", id.0))),
            format!("E1.pressed {arrow} E2.open()"),
            "live entities show their current names"
        );
        assert_eq!(
            signal_line(&r, |id| (id.0 == 1).then(|| "Plate".to_string())),
            format!("Plate.pressed {arrow} Gate (destroyed).open()")
        );
        let unnamed = ember_runtime::signals::SignalRecord {
            target_name: String::new(),
            ..r
        };
        assert_eq!(
            signal_line(&unnamed, |id| (id.0 == 1).then(String::new)),
            format!("#1.pressed {arrow} #2 (destroyed).open()")
        );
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
