//! The shortcut editor (Help → Keyboard Shortcuts, Preferences → Keyboard).
//!
//! Lists every command with its effective bindings ([`super::keymap`]),
//! lets the user pick a preset, add, change or remove a binding by pressing
//! the keys, and reset one command or all of them. A key already used by
//! another command is never taken silently: the editor names the command
//! and asks before moving the key. Changes are saved to the preferences at
//! once, and menus, the command palette and tooltips show them on the next
//! frame because they all read the same keymap.
//!
//! The menu items and commands of the project's editor plugins are listed
//! below the commands (**Editor plugins**) and bound the same way; their
//! keys are kept with the preferences ([`KeymapPrefs::plugins`]) and run
//! the action like its Tools menu item.
//!
//! The window opens with the keyboard in its search field, so typing
//! searches (as in VS Code's and Rider's keymap editors). Recording a key
//! is only ever started by a click on a binding or its **+**, and any
//! other click ends it: a stray click can never leave the editor waiting
//! to turn the next key typed into a shortcut.

use egui::{KeyboardShortcut, RichText, Ui};

use super::commands::Command;
use super::icons;
use super::keymap::{self, Keymap, KeymapPrefs, KeymapPreset, MAX_BINDINGS};
use super::state::{Dialog, UiState};
use super::theme::PALETTE;
use super::widgets;

/// A binding being recorded: the command, and the binding it replaces
/// (`None`: a new one is added).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Capture {
    /// Command being bound.
    pub cmd: Command,
    /// Index of the binding being replaced.
    pub replace: Option<usize>,
}

/// A plugin action's binding being recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCapture {
    /// The action ([`keymap::plugin_action_id`]).
    pub id: String,
    /// Index of the binding being replaced (`None`: a new one is added).
    pub replace: Option<usize>,
}

/// What a recorded key is for.
#[derive(Clone, Debug, PartialEq)]
pub enum BindTarget {
    /// A command.
    Command(Capture),
    /// An editor plugin's action.
    Plugin(PluginCapture),
}

/// The commands and plugin actions that already use a key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyUsers {
    /// Commands bound to it.
    pub commands: Vec<Command>,
    /// Plugin actions bound to it ([`keymap::plugin_action_id`]).
    pub plugins: Vec<String>,
}

impl KeyUsers {
    /// Nobody uses the key.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.plugins.is_empty()
    }

    /// Their names, commands first (plugin actions by `label`).
    pub fn names(&self, label: impl Fn(&str) -> String) -> Vec<String> {
        self.commands
            .iter()
            .map(|c| c.label().to_string())
            .chain(self.plugins.iter().map(|id| label(id)))
            .collect()
    }
}

/// A recorded key that other commands already use, waiting for the user's
/// decision.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingConflict {
    /// What was being recorded.
    pub target: BindTarget,
    /// The pressed keys.
    pub shortcut: KeyboardShortcut,
    /// What would lose the key.
    pub users: KeyUsers,
}

/// Shortcut editor state.
#[derive(Clone, Debug, Default)]
pub struct KeymapEditState {
    /// Search text.
    pub filter: String,
    /// Recording a binding.
    pub capture: Option<Capture>,
    /// Recording a plugin action's binding.
    pub plugin_capture: Option<PluginCapture>,
    /// Names of the running plugins' actions by id (for messages), as
    /// the window last listed them.
    pub plugin_labels: std::collections::BTreeMap<String, String>,
    /// A recorded key that needs confirmation.
    pub pending: Option<PendingConflict>,
    /// "Reset all" asked for confirmation.
    pub confirm_reset: bool,
    /// Why the last recorded key was refused (a clipboard or fixed key).
    pub refused: Option<String>,
    /// The window was drawn since it opened (the search field took the
    /// keyboard on its first frame).
    pub shown: bool,
}

/// What a key press means while a binding is recorded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CaptureInput {
    /// Escape: stop recording.
    Cancel,
    /// The keys to bind.
    Keys(KeyboardShortcut),
    /// A clipboard chord (Ctrl+C, …): the window reports it as a clipboard
    /// event without the key, so it cannot be bound.
    Clipboard(keymap::ClipboardOp),
}

/// The first key press among `events`, as capture input.
pub fn captured_input(events: &[egui::Event]) -> Option<CaptureInput> {
    events.iter().find_map(|e| match e {
        e if keymap::ClipboardOp::of_event(e).is_some() => {
            keymap::ClipboardOp::of_event(e).map(CaptureInput::Clipboard)
        }
        egui::Event::Key {
            key,
            pressed: true,
            repeat: false,
            modifiers,
            ..
        } if !keymap::is_modifier_key(*key) => {
            Some(if *key == egui::Key::Escape && modifiers.is_none() {
                CaptureInput::Cancel
            } else {
                CaptureInput::Keys(keymap::shortcut_of(*modifiers, *key))
            })
        }
        _ => None,
    })
}

/// Binds `shortcut` as recorded by `capture`. When other commands (or
/// plugin actions) use the key, nothing changes unless `take` is set (then
/// the key moves: it is removed from them); the competitors are returned
/// as the error.
pub fn apply_binding(
    prefs: &mut KeymapPrefs,
    capture: Capture,
    shortcut: KeyboardShortcut,
    take: bool,
) -> Result<(), KeyUsers> {
    let map = Keymap::new(prefs);
    let users = KeyUsers {
        commands: map.users_of(&shortcut, capture.cmd),
        plugins: map.plugin_users_of(&shortcut, None),
    };
    if !users.is_empty() && !take {
        return Err(users);
    }
    take_key(prefs, &map, &users, shortcut);
    let list = with_binding(map.bindings(capture.cmd), capture.replace, shortcut);
    prefs.set(capture.cmd, &list);
    Ok(())
}

/// [`apply_binding`] for a plugin action: it competes with every command
/// and the other plugin actions bound to the key.
pub fn apply_plugin_binding(
    prefs: &mut KeymapPrefs,
    capture: &PluginCapture,
    shortcut: KeyboardShortcut,
    take: bool,
) -> Result<(), KeyUsers> {
    let map = Keymap::new(prefs);
    let users = KeyUsers {
        commands: map.commands_using(&shortcut),
        plugins: map.plugin_users_of(&shortcut, Some(&capture.id)),
    };
    if !users.is_empty() && !take {
        return Err(users);
    }
    take_key(prefs, &map, &users, shortcut);
    let list = with_binding(map.plugin_bindings(&capture.id), capture.replace, shortcut);
    prefs.set_plugin(&capture.id, &list);
    Ok(())
}

/// Removes `shortcut` from every command and plugin action in `users`.
fn take_key(prefs: &mut KeymapPrefs, map: &Keymap, users: &KeyUsers, shortcut: KeyboardShortcut) {
    let without = |list: &[KeyboardShortcut]| -> Vec<KeyboardShortcut> {
        list.iter().copied().filter(|s| *s != shortcut).collect()
    };
    for &other in &users.commands {
        prefs.set(other, &without(map.bindings(other)));
    }
    for id in &users.plugins {
        prefs.set_plugin(id, &without(map.plugin_bindings(id)));
    }
}

/// `list` with `shortcut` replacing entry `replace` (or added), without
/// duplicates.
fn with_binding(
    list: &[KeyboardShortcut],
    replace: Option<usize>,
    shortcut: KeyboardShortcut,
) -> Vec<KeyboardShortcut> {
    let mut list = list.to_vec();
    match replace {
        Some(i) if i < list.len() => list[i] = shortcut,
        _ => list.push(shortcut),
    }
    let mut unique: Vec<KeyboardShortcut> = Vec::new();
    for s in list {
        if !unique.contains(&s) {
            unique.push(s);
        }
    }
    unique
}

/// Binds `shortcut` for `target` ([`apply_binding`] or
/// [`apply_plugin_binding`]).
pub fn bind(
    prefs: &mut KeymapPrefs,
    target: &BindTarget,
    shortcut: KeyboardShortcut,
    take: bool,
) -> Result<(), KeyUsers> {
    match target {
        BindTarget::Command(c) => apply_binding(prefs, *c, shortcut, take),
        BindTarget::Plugin(p) => apply_plugin_binding(prefs, p, shortcut, take),
    }
}

/// The name of a plugin action in messages: its menu label, or its id
/// when the plugin is not running.
fn plugin_label(ui: &UiState, id: &str) -> String {
    ui.keymap_edit
        .plugin_labels
        .get(id)
        .cloned()
        .unwrap_or_else(|| id.to_string())
}

fn target_label(ui: &UiState, target: &BindTarget) -> String {
    match target {
        BindTarget::Command(c) => c.cmd.label().to_string(),
        BindTarget::Plugin(p) => plugin_label(ui, &p.id),
    }
}

/// Stops recording (a command's or a plugin action's binding).
fn stop_recording(ui: &mut UiState) {
    ui.keymap_edit.capture = None;
    ui.keymap_edit.plugin_capture = None;
}

/// Removes one binding of a command.
pub fn remove_binding(prefs: &mut KeymapPrefs, cmd: Command, index: usize) {
    let mut list = Keymap::new(prefs).bindings(cmd).to_vec();
    if index < list.len() {
        list.remove(index);
        prefs.set(cmd, &list);
    }
}

fn changed(ui: &mut UiState) {
    ui.prefs_dirty = true;
    ui.prefs_save_now = true;
}

/// Feeds this frame's key press to a running capture (before the dialog is
/// drawn, so Escape cancels the capture instead of closing the window, and
/// the keys reach no widget).
fn process_capture(ctx: &egui::Context, ui: &mut UiState) {
    let target = match (&ui.keymap_edit.capture, &ui.keymap_edit.plugin_capture) {
        (Some(c), _) => BindTarget::Command(*c),
        (None, Some(p)) => BindTarget::Plugin(p.clone()),
        (None, None) => return,
    };
    // A click anywhere ends the recording (a click on another binding then
    // starts that one); the click itself goes on to what it hit.
    if ctx.input(|i| {
        i.events
            .iter()
            .any(|e| matches!(e, egui::Event::PointerButton { pressed: true, .. }))
    }) {
        stop_recording(ui);
        ui.keymap_edit.refused = None;
        return;
    }
    let input = ctx.input_mut(|i| {
        let input = captured_input(&i.events);
        i.events.retain(|e| {
            !matches!(
                e,
                egui::Event::Key { .. }
                    | egui::Event::Text(_)
                    | egui::Event::Copy
                    | egui::Event::Cut
                    | egui::Event::Paste(_)
            )
        });
        input
    });
    match input {
        None => {}
        Some(CaptureInput::Cancel) => stop_recording(ui),
        Some(CaptureInput::Clipboard(op)) => {
            // Keep recording: the user picks another key.
            let s = op.chords()[0];
            ui.keymap_edit.refused = keymap::unbindable_reason(ctx, &s);
        }
        Some(CaptureInput::Keys(s)) if keymap::unbindable_reason(ctx, &s).is_some() => {
            ui.keymap_edit.refused = keymap::unbindable_reason(ctx, &s);
        }
        Some(CaptureInput::Keys(s)) => {
            ui.keymap_edit.refused = None;
            stop_recording(ui);
            match bind(&mut ui.prefs.keymap, &target, s, false) {
                Ok(()) => {
                    changed(ui);
                    let name = target_label(ui, &target);
                    ui.status(format!("{name} is now {}", ctx.format_shortcut(&s)));
                }
                Err(users) => {
                    ui.keymap_edit.pending = Some(PendingConflict {
                        target,
                        shortcut: s,
                        users,
                    })
                }
            }
        }
    }
}

/// The Keyboard Shortcuts window.
///
/// `plugins` are the running editor plugins' actions (see
/// [`super::plugins_ui::actions`]), listed below the commands.
pub fn dialog(ctx: &egui::Context, ui: &mut UiState, plugins: &[super::plugins_ui::ActionRow]) {
    // The first label of each action (its menu item before its command).
    ui.keymap_edit.plugin_labels.clear();
    for a in plugins {
        ui.keymap_edit
            .plugin_labels
            .entry(keymap::plugin_action_id(&a.plugin, &a.function))
            .or_insert_with(|| plugin_row_label(a));
    }
    process_capture(ctx, ui);
    // The keymap being edited (the context's one is installed per frame).
    let map = Keymap::new(&ui.prefs.keymap);
    let (done, esc) = super::dialogs::modal(
        ctx,
        "shortcuts",
        "Keyboard Shortcuts",
        icons::KEYBOARD,
        620.0,
        |u| {
            body(u, ui, &map, plugins);
            u.add_space(8.0);
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                widgets::primary_button(u, "Close").clicked()
            })
            .inner
        },
    );
    if done || esc {
        ui.dialog = None;
        ui.keymap_edit.shown = false;
        stop_recording(ui);
        ui.keymap_edit.pending = None;
        ui.keymap_edit.confirm_reset = false;
        ui.keymap_edit.refused = None;
    }
}

/// How a plugin action is named in the list: its menu path with `›`.
fn plugin_row_label(a: &super::plugins_ui::ActionRow) -> String {
    let path = a
        .label
        .split('/')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" › ");
    format!("{path}  ({})", crate::core::plugins::plugin_name(&a.plugin))
}

fn body(u: &mut Ui, ui: &mut UiState, map: &Keymap, plugins: &[super::plugins_ui::ActionRow]) {
    let ctx = u.ctx().clone();
    if preset_row(u, ui) {
        changed(ui);
    }
    u.horizontal(|u| {
        let n = ui.prefs.keymap.overrides.len();
        if ui.keymap_edit.confirm_reset {
            u.label(
                RichText::new(format!("Reset {n} changed command(s) to the preset?"))
                    .color(PALETTE.warning),
            );
            if u.button("Reset").clicked() {
                ui.prefs.keymap.overrides.clear();
                ui.keymap_edit.confirm_reset = false;
                changed(ui);
            }
            if u.button("Cancel").clicked() {
                ui.keymap_edit.confirm_reset = false;
            }
        } else if u
            .add_enabled(
                n > 0,
                egui::Button::new(format!("{}  Reset all", icons::ARROW_COUNTER_CLOCKWISE)),
            )
            .on_hover_text("Restore every command's keys from the preset")
            .clicked()
        {
            ui.keymap_edit.confirm_reset = true;
        }
    });
    if let Some(why) = ui.keymap_edit.refused.clone() {
        u.add(
            egui::Label::new(
                RichText::new(format!("{}  {why}", icons::WARNING)).color(PALETTE.warning),
            )
            .wrap(),
        );
    }
    let conflicts = map.conflicts();
    for (cmd, s, what) in map.fixed_conflicts() {
        u.label(
            RichText::new(format!(
                "{}  {} of {} is a fixed key ({what}); both would act. Change it.",
                icons::WARNING,
                ctx.format_shortcut(&s),
                cmd.label(),
            ))
            .color(PALETTE.error)
            .small(),
        );
    }
    for (_, _, warning) in map.game_key_warnings() {
        u.add(
            egui::Label::new(
                RichText::new(format!("{}  {warning}", icons::WARNING))
                    .color(PALETTE.warning)
                    .small(),
            )
            .wrap(),
        );
    }
    for c in &conflicts {
        u.label(
            RichText::new(format!(
                "{}  {} is bound to both {} and {}; only {} runs. Change one of them.",
                icons::WARNING,
                ctx.format_shortcut(&c.shortcut),
                c.first.label(),
                c.second.label(),
                c.first.label()
            ))
            .color(PALETTE.error)
            .small(),
        );
    }
    for (id, s) in map.plugin_conflicts() {
        u.label(
            RichText::new(format!(
                "{}  {} of {} is also another shortcut's key; the other one runs. Change it.",
                icons::WARNING,
                ctx.format_shortcut(&s),
                plugin_label(ui, &id),
            ))
            .color(PALETTE.error)
            .small(),
        );
    }
    if let Some(p) = ui.keymap_edit.pending.clone() {
        egui::Frame::new()
            .fill(PALETTE.warning.gamma_multiply(0.18))
            .stroke(egui::Stroke::new(1.0, PALETTE.warning))
            .corner_radius(4)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(u, |u| {
                let names = p.users.names(|id| plugin_label(ui, id));
                u.label(format!(
                    "{} is already used by {}.",
                    ctx.format_shortcut(&p.shortcut),
                    names.join(", ")
                ));
                u.horizontal(|u| {
                    if u.button(format!("Use it for {}", target_label(ui, &p.target)))
                        .on_hover_text("Moves the key: the other command loses it")
                        .clicked()
                    {
                        let _ = bind(&mut ui.prefs.keymap, &p.target, p.shortcut, true);
                        ui.keymap_edit.pending = None;
                        changed(ui);
                    }
                    if u.button("Cancel").clicked() {
                        ui.keymap_edit.pending = None;
                    }
                });
            });
    }
    u.add_space(4.0);
    let search = widgets::search_field(u, &mut ui.keymap_edit.filter, "Search commands or keys");
    if !std::mem::replace(&mut ui.keymap_edit.shown, true) {
        // Opened: typing searches at once.
        search.request_focus();
    }
    u.add_space(4.0);
    let filter = ui.keymap_edit.filter.trim().to_lowercase();
    egui::ScrollArea::vertical()
        .max_height((ui.screen.y * 0.55).max(200.0))
        .show(u, |u| {
            egui::Grid::new("keymap_grid")
                .num_columns(3)
                .striped(true)
                .spacing([16.0, 4.0])
                .show(u, |u| {
                    for &cmd in Command::ALL {
                        let keys = map.text(&ctx, cmd);
                        if !filter.is_empty()
                            && !cmd.label().to_lowercase().contains(&filter)
                            && !keys.to_lowercase().contains(&filter)
                        {
                            continue;
                        }
                        command_row(u, ui, map, cmd, &conflicts);
                        u.end_row();
                    }
                });
            u.add_space(10.0);
            u.label(RichText::new("Editor plugins").color(PALETTE.text_dim));
            if plugins.is_empty() {
                widgets::hint(
                    u,
                    "The menu items and commands of this project's editor plugins (Spark files in editor/ or addons/) are listed here to give them keys.",
                );
            }
            egui::Grid::new("keymap_plugin_grid")
                .num_columns(3)
                .striped(true)
                .spacing([16.0, 4.0])
                .show(u, |u| {
                    // A menu item and a command that run the same
                    // function are one action with one set of keys: one
                    // row (the menu item's, listed first).
                    let mut seen = std::collections::BTreeSet::new();
                    for a in plugins {
                        let id = keymap::plugin_action_id(&a.plugin, &a.function);
                        if !seen.insert(id.clone()) {
                            continue;
                        }
                        let label = plugin_row_label(a);
                        let keys = map
                            .plugin_bindings(&id)
                            .iter()
                            .map(|s| ctx.format_shortcut(s))
                            .collect::<Vec<_>>()
                            .join(", ");
                        if !filter.is_empty()
                            && !label.to_lowercase().contains(&filter)
                            && !keys.to_lowercase().contains(&filter)
                        {
                            continue;
                        }
                        plugin_row(u, ui, map, &id, &label);
                        u.end_row();
                    }
                });
            u.add_space(10.0);
            u.label(RichText::new("Mouse").color(PALETTE.text_dim));
            egui::Grid::new("mouse_grid")
                .num_columns(2)
                .striped(true)
                .spacing([24.0, 4.0])
                .show(u, |u| {
                    for (k, v) in mouse_bindings(ui.prefs.orbit_modifier) {
                        if !filter.is_empty()
                            && !k.to_lowercase().contains(&filter)
                            && !v.to_lowercase().contains(&filter)
                        {
                            continue;
                        }
                        u.label(v);
                        u.label(RichText::new(k).monospace().color(PALETTE.accent));
                        u.end_row();
                    }
                });
            widgets::hint(
                u,
                "Scene commands (Select All, Delete, Duplicate, tools, Frame, …) work while the Scene view or the Hierarchy has the keyboard: click there first.",
            );
        });
}

/// The mouse bindings the shortcut list shows, `(binding, what it does)`,
/// with the orbit and duplicate-drag modifiers in effect on this desktop
/// (Ctrl+Alt where the window manager takes Alt+drag, or the
/// Preferences choice).
pub fn mouse_bindings(orbit: super::view_tools::OrbitModifier) -> Vec<(String, String)> {
    let gesture = orbit.effective().label();
    let rows: [(&str, &str); 18] = [
        (
            "Right mouse + drag",
            "Look around (WASD / Q E to fly, Shift faster, scroll = speed)",
        ),
        (
            "Middle mouse + drag",
            "Pan (Shift: orbit, Ctrl: zoom; swap in Preferences → Middle drag)",
        ),
        (
            "{G} + left drag",
            "Orbit around the selection (Preferences → Scene View → Orbit modifier)",
        ),
        ("{G} + right drag", "Zoom"),
        (
            "Alt + middle drag",
            "Orbit (always, whatever the orbit modifier)",
        ),
        (
            "{G} + drag a gizmo handle",
            "Duplicate the selection and drag the copies (move, rotate, scale)",
        ),
        ("Right drag (orthographic view)", "Pan"),
        (
            "Hold V (move tool)",
            "Vertex snap: drag a vertex onto another",
        ),
        (
            "Hold S while moving",
            "Drop onto the surface under the cursor",
        ),
        ("Right click (ruler)", "End the measurement"),
        ("Mouse wheel", "Zoom"),
        ("Double-click (hierarchy)", "Frame the entity"),
        ("Ctrl / Shift + click", "Add to selection"),
        ("Left drag on empty space", "Box select"),
        ("Hold Ctrl while dragging", "Snap"),
        (
            "X / Y / Z (grab, rotate, scale)",
            "Lock to the axis; again: its local axis; again: free",
        ),
        (
            "Digits, - and Backspace (grab, rotate, scale)",
            "Type an exact distance, angle or factor",
        ),
        (
            "Enter or click / Esc or right click",
            "Apply / cancel the grab, rotate or scale",
        ),
    ];
    rows.iter()
        .map(|(k, v)| (k.replace("{G}", gesture), v.to_string()))
        .chain(std::iter::once((
            "Shift + Esc".to_string(),
            "Release the mouse from the game".to_string(),
        )))
        .collect()
}

fn preset_row(u: &mut Ui, ui: &mut UiState) -> bool {
    let mut changed = false;
    widgets::row(u, "Preset", |u| {
        let current = ui.prefs.keymap.preset;
        egui::ComboBox::from_id_salt("keymap_preset")
            .selected_text(current.label())
            .truncate()
            .show_ui(u, |u| {
                for p in KeymapPreset::ALL {
                    if u.selectable_label(p == current, p.label())
                        .on_hover_text(p.description())
                        .clicked()
                        && p != current
                    {
                        // The current overrides are kept for the old
                        // preset; the new one gets its own back.
                        ui.prefs.keymap.switch_preset(p);
                        changed = true;
                    }
                }
            });
    });
    widgets::hint(u, ui.prefs.keymap.preset.description());
    let map = Keymap::new(&ui.prefs.keymap);
    let n = map.conflicts().len() + map.fixed_conflicts().len();
    if n > 0 {
        u.label(
            RichText::new(format!(
                "{}  {n} conflicting shortcut(s): see Edit shortcuts…",
                icons::WARNING
            ))
            .color(PALETTE.error)
            .small(),
        );
    }
    changed
}

fn command_row(
    u: &mut Ui,
    ui: &mut UiState,
    map: &Keymap,
    cmd: Command,
    conflicts: &[keymap::Conflict],
) {
    let ctx = u.ctx().clone();
    let overridden = ui.prefs.keymap.is_overridden(cmd);
    let label = format!("{}  {}", cmd.icon(), cmd.label());
    u.label(if overridden {
        RichText::new(label).strong()
    } else {
        RichText::new(label)
    });
    let capture = ui.keymap_edit.capture;
    // Not wrapped: a grid cell starts with no width, so a wrapping layout
    // would break "Ctrl+S" into one letter per line.
    u.horizontal(|u| {
        let bindings = map.bindings(cmd);
        for (i, s) in bindings.iter().enumerate() {
            let recording = capture
                == Some(Capture {
                    cmd,
                    replace: Some(i),
                });
            let conflicted = conflicts
                .iter()
                .any(|c| c.shortcut == *s && (c.first == cmd || c.second == cmd));
            let text = if recording {
                RichText::new("Press keys… (Esc cancels)").color(PALETTE.warning)
            } else if conflicted {
                RichText::new(ctx.format_shortcut(s))
                    .monospace()
                    .color(PALETTE.error)
            } else {
                RichText::new(ctx.format_shortcut(s))
                    .monospace()
                    .color(PALETTE.accent)
            };
            if u.add(
                egui::Button::new(text)
                    .wrap_mode(egui::TextWrapMode::Extend)
                    .selected(recording),
            )
            .on_hover_text("Click, then press the new keys")
            .clicked()
            {
                ui.keymap_edit.plugin_capture = None;
                ui.keymap_edit.capture = Some(Capture {
                    cmd,
                    replace: Some(i),
                });
                ui.keymap_edit.pending = None;
                ui.keymap_edit.refused = None;
            }
            if widgets::icon_button(u, icons::X, "Remove this shortcut").clicked() {
                remove_binding(&mut ui.prefs.keymap, cmd, i);
                changed(ui);
            }
        }
        let adding = capture == Some(Capture { cmd, replace: None });
        if adding {
            u.add(
                egui::Label::new(RichText::new("Press keys… (Esc cancels)").color(PALETTE.warning))
                    .extend(),
            );
        }
        if bindings.is_empty() && !adding {
            u.label(RichText::new("—").color(PALETTE.text_faint));
        }
    });
    u.horizontal(|u| {
        let can_add = map.bindings(cmd).len() < MAX_BINDINGS;
        if u.add_enabled(can_add, egui::Button::new(icons::PLUS))
            .on_hover_text("Add a shortcut")
            .clicked()
        {
            ui.keymap_edit.plugin_capture = None;
            ui.keymap_edit.capture = Some(Capture { cmd, replace: None });
            ui.keymap_edit.pending = None;
            ui.keymap_edit.refused = None;
        }
        if u.add_enabled(
            overridden,
            egui::Button::new(icons::ARROW_COUNTER_CLOCKWISE),
        )
        .on_hover_text("Restore the preset's keys")
        .clicked()
        {
            ui.prefs.keymap.reset(cmd);
            changed(ui);
        }
    });
}

/// One plugin action's row: its name, its keys (click one to change it,
/// × removes it) and + to add one.
fn plugin_row(u: &mut Ui, ui: &mut UiState, map: &Keymap, id: &str, label: &str) {
    let ctx = u.ctx().clone();
    u.label(format!("{}  {label}", icons::PUZZLE_PIECE));
    let recording_now = ui.keymap_edit.plugin_capture.clone();
    let bindings = map.plugin_bindings(id).to_vec();
    let start = |ui: &mut UiState, replace: Option<usize>| {
        ui.keymap_edit.capture = None;
        ui.keymap_edit.plugin_capture = Some(PluginCapture {
            id: id.to_string(),
            replace,
        });
        ui.keymap_edit.pending = None;
        ui.keymap_edit.refused = None;
    };
    u.horizontal(|u| {
        for (i, s) in bindings.iter().enumerate() {
            let recording = recording_now
                .as_ref()
                .is_some_and(|c| c.id == id && c.replace == Some(i));
            let text = if recording {
                RichText::new("Press keys… (Esc cancels)").color(PALETTE.warning)
            } else {
                RichText::new(ctx.format_shortcut(s))
                    .monospace()
                    .color(PALETTE.accent)
            };
            if u.add(
                egui::Button::new(text)
                    .wrap_mode(egui::TextWrapMode::Extend)
                    .selected(recording),
            )
            .on_hover_text("Click, then press the new keys")
            .clicked()
            {
                start(ui, Some(i));
            }
            if widgets::icon_button(u, icons::X, "Remove this shortcut").clicked() {
                let mut rest = bindings.clone();
                rest.remove(i);
                ui.prefs.keymap.set_plugin(id, &rest);
                changed(ui);
            }
        }
        let adding = recording_now
            .as_ref()
            .is_some_and(|c| c.id == id && c.replace.is_none());
        if adding {
            u.add(
                egui::Label::new(RichText::new("Press keys… (Esc cancels)").color(PALETTE.warning))
                    .extend(),
            );
        }
        if bindings.is_empty() && !adding {
            u.label(RichText::new("—").color(PALETTE.text_faint));
        }
    });
    u.horizontal(|u| {
        if u.add_enabled(
            bindings.len() < MAX_BINDINGS,
            egui::Button::new(icons::PLUS),
        )
        .on_hover_text("Add a shortcut")
        .clicked()
        {
            start(ui, None);
        }
    });
}

/// The "Keyboard" section of the Preferences window; returns whether a
/// preference changed.
pub fn prefs_section(u: &mut Ui, ui: &mut UiState) -> bool {
    u.label(RichText::new("Keyboard").color(PALETTE.text_dim));
    let changed = preset_row(u, ui);
    u.horizontal(|u| {
        let n = ui.prefs.keymap.overrides.len();
        if n > 0 {
            u.label(
                RichText::new(format!("{n} command(s) remapped"))
                    .small()
                    .color(PALETTE.text_dim),
            );
        }
        if u.button(format!("{}  Edit shortcuts…", icons::KEYBOARD))
            .clicked()
        {
            ui.dialog = Some(Dialog::Shortcuts);
        }
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Key, Modifiers};

    #[test]
    fn the_mouse_list_names_the_orbit_and_duplicate_keys_in_effect() {
        use super::super::view_tools::OrbitModifier;
        let find = |rows: &[(String, String)], what: &str| {
            rows.iter()
                .find(|(_, v)| v.starts_with(what))
                .map(|(k, _)| k.clone())
                .unwrap()
        };
        let rows = mouse_bindings(OrbitModifier::CtrlAlt);
        assert_eq!(find(&rows, "Orbit around"), "Ctrl+Alt + left drag");
        assert_eq!(find(&rows, "Duplicate"), "Ctrl+Alt + drag a gizmo handle");
        assert!(rows.iter().all(|(k, _)| !k.starts_with("Alt + left")));
        let rows = mouse_bindings(OrbitModifier::Alt);
        assert_eq!(find(&rows, "Orbit around"), "Alt + left drag");
        let rows = mouse_bindings(OrbitModifier::ShiftAlt);
        assert_eq!(find(&rows, "Duplicate"), "Shift+Alt + drag a gizmo handle");
        // Automatic follows the desktop.
        let auto = OrbitModifier::Auto.effective().label();
        let rows = mouse_bindings(OrbitModifier::Auto);
        assert_eq!(find(&rows, "Orbit around"), format!("{auto} + left drag"));
    }

    fn key(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn capture_reads_the_first_key_press() {
        assert_eq!(captured_input(&[]), None);
        assert_eq!(
            captured_input(&[
                egui::Event::Text("x".into()),
                key(Key::Escape, Modifiers::NONE)
            ]),
            Some(CaptureInput::Cancel)
        );
        assert_eq!(
            captured_input(&[key(Key::K, Modifiers::COMMAND | Modifiers::SHIFT)]),
            Some(CaptureInput::Keys(KeyboardShortcut::new(
                Modifiers::COMMAND | Modifiers::SHIFT,
                Key::K
            )))
        );
        // The modifiers going down first are skipped: the real key counts.
        assert_eq!(
            captured_input(&[
                key(Key::ControlLeft, Modifiers::COMMAND),
                key(Key::AltLeft, Modifiers::COMMAND | Modifiers::ALT),
                key(Key::J, Modifiers::COMMAND | Modifiers::ALT),
            ]),
            Some(CaptureInput::Keys(KeyboardShortcut::new(
                Modifiers::COMMAND | Modifiers::ALT,
                Key::J
            )))
        );
        assert_eq!(
            captured_input(&[key(Key::ShiftLeft, Modifiers::SHIFT)]),
            None
        );
        // Shift+Esc is a binding, not a cancel.
        assert!(matches!(
            captured_input(&[key(Key::Escape, Modifiers::SHIFT)]),
            Some(CaptureInput::Keys(_))
        ));
    }

    #[test]
    fn clipboard_and_fixed_keys_are_refused_while_recording() {
        assert_eq!(
            captured_input(&[egui::Event::Copy]),
            Some(CaptureInput::Clipboard(keymap::ClipboardOp::Copy))
        );
        assert_eq!(
            captured_input(&[egui::Event::Paste("x".into())]),
            Some(CaptureInput::Clipboard(keymap::ClipboardOp::Paste))
        );
        let ctx = egui::Context::default();
        let mut ui = UiState {
            dialog: Some(Dialog::Shortcuts),
            ..Default::default()
        };
        let frame = |ui: &mut UiState, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 800.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| dialog(root.ctx(), ui, &[]));
            out.textures_delta.clear();
        };
        let cap = Capture {
            cmd: Command::Frame,
            replace: Some(0),
        };
        ui.keymap_edit.capture = Some(cap);
        frame(&mut ui, vec![egui::Event::Copy]);
        assert_eq!(ui.keymap_edit.capture, Some(cap), "still recording");
        assert!(
            ui.keymap_edit
                .refused
                .as_deref()
                .unwrap()
                .contains("clipboard")
        );
        // A backend that does send the key press is refused the same way.
        frame(&mut ui, vec![key(Key::V, Modifiers::COMMAND)]);
        assert_eq!(ui.keymap_edit.capture, Some(cap));
        frame(&mut ui, vec![key(Key::ArrowUp, Modifiers::NONE)]);
        assert!(ui.keymap_edit.refused.as_deref().unwrap().contains("fixed"));
        assert!(!ui.prefs.keymap.is_overridden(Command::Frame));
        frame(&mut ui, vec![key(Key::J, Modifiers::NONE)]);
        assert!(ui.keymap_edit.capture.is_none());
        assert!(ui.keymap_edit.refused.is_none());
        assert_eq!(ui.prefs.keymap.overrides["frame"], vec!["J".to_string()]);
    }

    #[test]
    fn a_used_key_is_only_moved_on_request() {
        let mut prefs = KeymapPrefs::default();
        let ctrl_d = KeyboardShortcut::new(Modifiers::COMMAND, Key::D);
        let cap = Capture {
            cmd: Command::Frame,
            replace: Some(0),
        };
        assert_eq!(
            apply_binding(&mut prefs, cap, ctrl_d, false),
            Err(KeyUsers {
                commands: vec![Command::Duplicate],
                plugins: vec![]
            })
        );
        assert_eq!(prefs, KeymapPrefs::default(), "nothing changed");
        apply_binding(&mut prefs, cap, ctrl_d, true).unwrap();
        let map = Keymap::new(&prefs);
        assert_eq!(map.bindings(Command::Frame), &[ctrl_d]);
        assert!(map.bindings(Command::Duplicate).is_empty());
        assert!(map.conflicts().is_empty());
    }

    #[test]
    fn plugin_actions_are_bound_with_the_same_conflict_checks() {
        let mut prefs = KeymapPrefs::default();
        let ring = PluginCapture {
            id: keymap::plugin_action_id("editor/ring_tool.spk", "spawn_ring"),
            replace: None,
        };
        let ctrl_alt_r = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::ALT, Key::R);
        apply_plugin_binding(&mut prefs, &ring, ctrl_alt_r, false).unwrap();
        assert_eq!(Keymap::new(&prefs).plugin_bindings(&ring.id), &[ctrl_alt_r]);
        // A command's key is asked about first, then moved.
        let ctrl_d = KeyboardShortcut::new(Modifiers::COMMAND, Key::D);
        let err = apply_plugin_binding(&mut prefs, &ring, ctrl_d, false).unwrap_err();
        assert!(err.commands.contains(&Command::Duplicate), "{err:?}");
        apply_plugin_binding(&mut prefs, &ring, ctrl_d, true).unwrap();
        let map = Keymap::new(&prefs);
        assert!(map.bindings(Command::Duplicate).is_empty());
        assert_eq!(map.plugin_bindings(&ring.id), &[ctrl_alt_r, ctrl_d]);
        // A command recorded with the plugin's key asks too.
        let frame = Capture {
            cmd: Command::Frame,
            replace: Some(0),
        };
        let err = apply_binding(&mut prefs, frame, ctrl_alt_r, false).unwrap_err();
        assert_eq!(err.plugins, vec![ring.id.clone()]);
        assert!(err.commands.is_empty());
        apply_binding(&mut prefs, frame, ctrl_alt_r, true).unwrap();
        assert_eq!(Keymap::new(&prefs).plugin_bindings(&ring.id), &[ctrl_d]);
    }

    #[test]
    fn bindings_are_added_replaced_and_removed() {
        let mut prefs = KeymapPrefs::default();
        let f6 = KeyboardShortcut::new(Modifiers::NONE, Key::F6);
        let f7 = KeyboardShortcut::new(Modifiers::NONE, Key::F7);
        let add = Capture {
            cmd: Command::ToggleGrid,
            replace: None,
        };
        apply_binding(&mut prefs, add, f7, false).unwrap();
        // F6 is the debugger's Break key: it takes the key while a game
        // runs, so Toggle Grid may only have it by moving it.
        assert_eq!(
            apply_binding(&mut prefs, add, f6, false),
            Err(KeyUsers {
                commands: vec![Command::DebugPause],
                plugins: vec![]
            })
        );
        apply_binding(&mut prefs, add, f6, true).unwrap();
        assert!(Keymap::new(&prefs).bindings(Command::DebugPause).is_empty());
        assert_eq!(Keymap::new(&prefs).bindings(Command::ToggleGrid), &[f7, f6]);
        // Adding a key the command already has does not duplicate it.
        apply_binding(&mut prefs, add, f6, false).unwrap();
        assert_eq!(Keymap::new(&prefs).bindings(Command::ToggleGrid).len(), 2);
        let replace = Capture {
            cmd: Command::ToggleGrid,
            replace: Some(0),
        };
        apply_binding(&mut prefs, replace, f6, false).unwrap();
        assert_eq!(Keymap::new(&prefs).bindings(Command::ToggleGrid), &[f6]);
        remove_binding(&mut prefs, Command::ToggleGrid, 0);
        remove_binding(&mut prefs, Command::ToggleGrid, 5);
        assert!(Keymap::new(&prefs).bindings(Command::ToggleGrid).is_empty());
        assert!(
            !prefs.is_overridden(Command::ToggleGrid),
            "back to the preset (unbound)"
        );
    }

    #[test]
    fn a_menu_item_and_command_running_one_function_are_one_row() {
        let ctx = egui::Context::default();
        let mut ui = UiState {
            dialog: Some(Dialog::Shortcuts),
            ..Default::default()
        };
        let row = |label: &str, menu: bool| super::super::plugins_ui::ActionRow {
            plugin: "editor/ring_tool.spk".into(),
            function: "spawn_ring".into(),
            label: label.into(),
            menu,
        };
        let rows = [row("Level/Spawn Ring", true), row("Spawn ring now", false)];
        // Searched, so the rows are on screen.
        ui.keymap_edit.filter = "ring".into();
        let mut texts = Vec::new();
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 4000.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| dialog(root.ctx(), &mut ui, &rows));
            out.textures_delta.clear();
            texts = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                    _ => None,
                })
                .collect();
        }
        let listed: Vec<&String> = texts.iter().filter(|t| t.contains("(ring_tool)")).collect();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert!(listed[0].contains("Level › Spawn Ring"), "{listed:?}");
        assert_eq!(
            plugin_label(&ui, "editor/ring_tool.spk::spawn_ring"),
            plugin_row_label(&rows[0])
        );
    }

    #[test]
    fn the_dialog_records_keys_and_escape_cancels_without_closing() {
        let ctx = egui::Context::default();
        let mut ui = UiState {
            dialog: Some(Dialog::Shortcuts),
            ..Default::default()
        };
        let frame = |ui: &mut UiState, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 800.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| dialog(root.ctx(), ui, &[]));
            out.textures_delta.clear();
        };
        frame(&mut ui, vec![]);
        ui.keymap_edit.capture = Some(Capture {
            cmd: Command::Frame,
            replace: Some(0),
        });
        frame(&mut ui, vec![key(Key::Escape, Modifiers::NONE)]);
        assert_eq!(ui.dialog, Some(Dialog::Shortcuts), "still open");
        assert!(ui.keymap_edit.capture.is_none());
        ui.keymap_edit.capture = Some(Capture {
            cmd: Command::Frame,
            replace: Some(0),
        });
        frame(&mut ui, vec![key(Key::J, Modifiers::NONE)]);
        assert_eq!(ui.prefs.keymap.overrides["frame"], vec!["J".to_string()]);
        assert!(ui.prefs_save_now, "saved at once");
        // A used key asks first.
        ui.keymap_edit.capture = Some(Capture {
            cmd: Command::Frame,
            replace: Some(0),
        });
        frame(&mut ui, vec![key(Key::W, Modifiers::NONE)]);
        let p = ui.keymap_edit.pending.clone().unwrap();
        assert_eq!(p.users.commands, vec![Command::ToolMove]);
        assert_eq!(ui.prefs.keymap.overrides["frame"], vec!["J".to_string()]);
        // Escape without a capture closes the window.
        frame(&mut ui, vec![key(Key::Escape, Modifiers::NONE)]);
        assert_eq!(ui.dialog, None);
        assert!(ui.keymap_edit.pending.is_none());
        assert!(
            !ui.keymap_edit.shown,
            "the next open focuses the search again"
        );
    }

    #[test]
    fn the_search_has_the_keyboard_and_clicks_end_a_recording() {
        let ctx = egui::Context::default();
        let mut ui = UiState {
            dialog: Some(Dialog::Shortcuts),
            ..Default::default()
        };
        let frame = |ui: &mut UiState, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 800.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| dialog(root.ctx(), ui, &[]));
            out.textures_delta.clear();
        };
        frame(&mut ui, vec![]);
        frame(&mut ui, vec![egui::Event::Text("undo".into())]);
        assert_eq!(ui.keymap_edit.filter, "undo", "typing searches");

        // Recording, then a click somewhere else: no longer recording, and
        // the next key is not bound.
        ui.keymap_edit.capture = Some(Capture {
            cmd: Command::Frame,
            replace: Some(0),
        });
        let at = egui::pos2(5.0, 5.0);
        frame(
            &mut ui,
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        assert!(ui.keymap_edit.capture.is_none(), "the click ended it");
        frame(&mut ui, vec![key(Key::J, Modifiers::NONE)]);
        assert!(ui.prefs.keymap.overrides.is_empty(), "nothing bound");
    }
}
