//! The effective keyboard bindings of the editor's commands.
//!
//! Every shortcut — the global shortcut handler, menu entries, the command
//! palette, tooltips and the shortcut editor — reads its keys from one
//! [`Keymap`], so remapping a command in Preferences changes it everywhere at
//! once. A keymap is a *preset* (Ember's own defaults, or the bindings Unity,
//! Godot and Unreal users have in their fingers) plus the user's per-command
//! overrides, stored in the editor preferences as readable text
//! (`"Ctrl+Shift+S"`) under a stable command id (`"save_as"`).
//!
//! Editor plugins' menu items and commands are bindable too
//! ([`KeymapPrefs::plugins`]): they have no preset keys, are stored by
//! [`plugin_action_id`] (`"editor/ring_tool.spk::spawn_ring"`) and take
//! part in the same conflict checks as the commands, so a key never
//! silently does two things.
//!
//! The keymap the GUI uses is installed into the egui context each frame
//! ([`install`]); code that only has the context (menus, tooltips) reads it
//! with [`current`], which falls back to Ember's defaults (unit tests, the
//! first frame).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use egui::{Key, KeyboardShortcut, Modifiers};
use serde::{Deserialize, Serialize};

use super::commands::Command;

/// Most bindings one command can have.
pub const MAX_BINDINGS: usize = 4;
/// Most overrides kept from a preferences file (it is user-editable).
const MAX_OVERRIDES: usize = 512;
/// Longest binding text accepted from a preferences file.
const MAX_BINDING_TEXT: usize = 48;

/// A starting set of bindings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum KeymapPreset {
    /// Ember's defaults (Unity-style editing keys plus F5 / F10 play and
    /// step, like Godot and Visual Studio).
    #[default]
    Ember,
    /// Unity: Ctrl+P plays, no function-key play or step.
    Unity,
    /// Godot: F5 plays, F7 pauses, F8 stops, T toggles local space, Y snap,
    /// Ctrl+Shift+P opens the command palette.
    Godot,
    /// Unreal: Alt+P plays, Ctrl+W (and Ctrl+D) duplicates, End drops to
    /// the floor, Ctrl+` toggles local space, Ctrl+P searches commands.
    Unreal,
}

impl KeymapPreset {
    /// Every preset, in menu order.
    pub const ALL: [KeymapPreset; 4] = [
        KeymapPreset::Ember,
        KeymapPreset::Unity,
        KeymapPreset::Godot,
        KeymapPreset::Unreal,
    ];

    /// The preset with this stored name (any case); `None` for a name this
    /// version does not know (a newer editor's preset, a typo).
    pub fn from_name(name: &str) -> Option<KeymapPreset> {
        Self::ALL
            .into_iter()
            .find(|p| format!("{p:?}").eq_ignore_ascii_case(name.trim()))
    }

    /// The stored name (`"Godot"`).
    pub fn name(self) -> String {
        format!("{self:?}")
    }

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            KeymapPreset::Ember => "Ember (default)",
            KeymapPreset::Unity => "Unity",
            KeymapPreset::Godot => "Godot",
            KeymapPreset::Unreal => "Unreal",
        }
    }

    /// One-line description for the preset picker.
    pub fn description(self) -> &'static str {
        match self {
            KeymapPreset::Ember => {
                "Ctrl+P or F5 plays, W/E/R/T tools, F frames, Ctrl+K opens the command palette"
            }
            KeymapPreset::Unity => {
                "Ctrl+P plays, Ctrl+Shift+P pauses, W/E/R/T tools, X toggles local space"
            }
            KeymapPreset::Godot => {
                "F5 plays, F7 pauses, F8 stops, T toggles local space, Y snaps, Ctrl+Shift+P palette"
            }
            KeymapPreset::Unreal => {
                "Alt+P plays, W/E/R tools, F focuses, End drops to the floor, Ctrl+W duplicates, Alt+drag a gizmo copies"
            }
        }
    }
}

/// Overrides by command id (binding texts; an empty list unbinds).
pub type Overrides = BTreeMap<String, Vec<String>>;

/// The keymap as stored in the preferences: a preset plus per-command
/// overrides (command id → binding texts; an empty list unbinds).
///
/// Reading is lenient, field by field: the preferences file is edited by
/// hand and by other versions of the editor, and one value this version
/// cannot read (a preset name in another case, a newer preset, a binding
/// written as a string instead of a list) must never cost the user the
/// rest of their settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeymapPrefs {
    /// Base bindings.
    #[serde(deserialize_with = "lenient_preset")]
    pub preset: KeymapPreset,
    /// Commands whose bindings differ from the preset.
    #[serde(deserialize_with = "lenient_overrides")]
    pub overrides: Overrides,
    /// The overrides made for the other presets, by preset name: switching
    /// presets puts the current overrides aside and brings back the new
    /// preset's own, so trying another preset loses nothing and old
    /// overrides never clash with the new preset's keys.
    #[serde(
        deserialize_with = "lenient_other_presets",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub other_presets: BTreeMap<String, Overrides>,
    /// Keys of editor plugins' actions, by [`plugin_action_id`] (the same
    /// in every preset: plugins have no preset keys).
    #[serde(
        deserialize_with = "lenient_overrides",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub plugins: Overrides,
}

/// The id a plugin action's keys are stored under: its plugin file and
/// function (`"editor/ring_tool.spk::spawn_ring"`).
pub fn plugin_action_id(plugin: &str, function: &str) -> String {
    format!("{plugin}::{function}")
}

/// Reads bindings from preference texts: readable, distinct, at most
/// [`MAX_BINDINGS`].
fn parse_list(texts: &[String]) -> Vec<KeyboardShortcut> {
    let mut list: Vec<KeyboardShortcut> = Vec::new();
    for s in texts.iter().filter_map(|t| parse_binding(t)) {
        if !list.contains(&s) && list.len() < MAX_BINDINGS {
            list.push(s);
        }
    }
    list
}

fn lenient_preset<'de, D: serde::Deserializer<'de>>(d: D) -> Result<KeymapPreset, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_str()
        .and_then(KeymapPreset::from_name)
        .unwrap_or_default())
}

fn overrides_from_value(v: serde_json::Value) -> Overrides {
    let serde_json::Value::Object(map) = v else {
        return Overrides::new();
    };
    map.into_iter()
        .filter_map(|(id, v)| {
            let list = match v {
                serde_json::Value::String(s) => vec![s],
                serde_json::Value::Array(items) => items
                    .into_iter()
                    .filter_map(|i| i.as_str().map(str::to_owned))
                    .collect(),
                _ => return None,
            };
            Some((id, list))
        })
        .collect()
}

fn lenient_overrides<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Overrides, D::Error> {
    Ok(overrides_from_value(serde_json::Value::deserialize(d)?))
}

fn lenient_other_presets<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, Overrides>, D::Error> {
    let serde_json::Value::Object(map) = serde_json::Value::deserialize(d)? else {
        return Ok(BTreeMap::new());
    };
    Ok(map
        .into_iter()
        .map(|(k, v)| (k, overrides_from_value(v)))
        .collect())
}

/// Drops what a hand edit got wrong in one preset's overrides.
fn sanitize_overrides(preset: KeymapPreset, overrides: Overrides) -> Overrides {
    let mut clean = BTreeMap::new();
    for (id, texts) in overrides {
        if clean.len() >= MAX_OVERRIDES {
            break;
        }
        let Some(cmd) = command_by_id(&id) else {
            continue;
        };
        let mut list: Vec<KeyboardShortcut> = Vec::new();
        for t in &texts {
            if let Some(s) = parse_binding(t)
                && !list.contains(&s)
                && list.len() < MAX_BINDINGS
            {
                list.push(s);
            }
        }
        // A list that lost entries it could not read is kept as what
        // remains; one that matches the preset needs no override.
        if list != preset_bindings(preset, cmd) {
            clean.insert(id, list.iter().map(format_binding).collect());
        }
    }
    clean
}

impl KeymapPrefs {
    /// Drops what a hand-edited preferences file got wrong: unknown command
    /// ids, unreadable bindings, duplicates, too many entries, overrides
    /// that equal the preset, and the put-aside overrides of presets this
    /// version does not know.
    pub fn sanitize(&mut self) {
        self.overrides = sanitize_overrides(self.preset, std::mem::take(&mut self.overrides));
        let current = self.preset.name();
        let others = std::mem::take(&mut self.other_presets);
        for (name, o) in others {
            if let Some(p) = KeymapPreset::from_name(&name)
                && p.name() != current
            {
                let o = sanitize_overrides(p, o);
                if !o.is_empty() {
                    self.other_presets.insert(p.name(), o);
                }
            }
        }
        let plugins = std::mem::take(&mut self.plugins);
        for (id, texts) in plugins {
            if self.plugins.len() >= MAX_OVERRIDES {
                break;
            }
            let list = parse_list(&texts);
            if id.contains("::") && id.len() <= 512 && !list.is_empty() {
                self.plugins
                    .insert(id, list.iter().map(format_binding).collect());
            }
        }
    }

    /// Sets the keys of a plugin action ([`plugin_action_id`]); none
    /// removes its entry.
    pub fn set_plugin(&mut self, id: &str, bindings: &[KeyboardShortcut]) {
        let mut list: Vec<KeyboardShortcut> = Vec::new();
        for s in bindings {
            if !list.contains(s) && list.len() < MAX_BINDINGS {
                list.push(*s);
            }
        }
        if list.is_empty() {
            self.plugins.remove(id);
        } else {
            self.plugins
                .insert(id.to_string(), list.iter().map(format_binding).collect());
        }
    }

    /// Switches to `preset`: the current overrides are put aside for the
    /// old preset and the new preset's own overrides come back.
    pub fn switch_preset(&mut self, preset: KeymapPreset) {
        if preset == self.preset {
            return;
        }
        let old = std::mem::take(&mut self.overrides);
        if !old.is_empty() {
            self.other_presets.insert(self.preset.name(), old);
        }
        self.overrides = self
            .other_presets
            .remove(&preset.name())
            .unwrap_or_default();
        self.preset = preset;
        self.sanitize();
    }

    /// Sets a command's bindings (removing the override when they equal the
    /// preset's).
    pub fn set(&mut self, cmd: Command, bindings: &[KeyboardShortcut]) {
        let mut list: Vec<KeyboardShortcut> = Vec::new();
        for s in bindings {
            if !list.contains(s) && list.len() < MAX_BINDINGS {
                list.push(*s);
            }
        }
        let id = command_id(cmd);
        if list == preset_bindings(self.preset, cmd) {
            self.overrides.remove(&id);
        } else {
            self.overrides
                .insert(id, list.iter().map(format_binding).collect());
        }
    }

    /// Restores a command's preset bindings.
    pub fn reset(&mut self, cmd: Command) {
        self.overrides.remove(&command_id(cmd));
    }

    /// Does the user's keymap change this command?
    pub fn is_overridden(&self, cmd: Command) -> bool {
        self.overrides.contains_key(&command_id(cmd))
    }
}

/// The stable id of a command in the preferences (`SaveAs` → `"save_as"`).
/// Derived from the variant name, so new commands get one automatically;
/// scene-view commands carry their own ([`super::view_tools::ViewCmd::id`]).
pub fn command_id(cmd: Command) -> String {
    if let Command::View(v) = cmd {
        return v.id();
    }
    if let Command::Mesh(m) = cmd {
        return m.id();
    }
    let name = format!("{cmd:?}");
    let name = name.split('(').next().unwrap_or(&name);
    let mut out = String::with_capacity(name.len() + 4);
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The command with this id, among the commands that can be bound.
pub fn command_by_id(id: &str) -> Option<Command> {
    Command::ALL.iter().copied().find(|c| command_id(*c) == id)
}

/// Parses a binding text such as `"Ctrl+Shift+S"`, `"F5"` or `"Alt+["`.
/// `Ctrl` (or `Cmd`) means the platform's command key.
pub fn parse_binding(text: &str) -> Option<KeyboardShortcut> {
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_BINDING_TEXT {
        return None;
    }
    // The key may itself be "+" ("Ctrl++", "+").
    if text == "+" {
        return Some(KeyboardShortcut::new(Modifiers::NONE, Key::Plus));
    }
    let (mods_part, key_part) = match text.strip_suffix("++") {
        Some(rest) => (rest, "+"),
        None => match text.rsplit_once('+') {
            Some((m, k)) => (m, k),
            None => ("", text),
        },
    };
    let mut modifiers = Modifiers::NONE;
    if !mods_part.is_empty() {
        for m in mods_part.split('+') {
            match m.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "cmd" | "command" => modifiers.command = true,
                "shift" => modifiers.shift = true,
                "alt" | "option" => modifiers.alt = true,
                _ => return None,
            }
        }
    }
    let key = parse_key(key_part.trim())?;
    Some(KeyboardShortcut::new(modifiers, key))
}

fn parse_key(name: &str) -> Option<Key> {
    Key::from_name(name)
        .or_else(|| {
            let mut chars = name.chars();
            let first = chars.next()?.to_ascii_uppercase();
            Key::from_name(&format!("{first}{}", chars.as_str()))
        })
        .filter(|k| !is_modifier_key(*k))
}

/// Is `key` a modifier on its own (Ctrl, Shift, Alt, Super)? egui reports
/// these as key presses too, but a shortcut needs a real key: pressing
/// Ctrl+Alt+J while recording must record J, not the Ctrl that went down
/// first.
pub fn is_modifier_key(key: Key) -> bool {
    matches!(
        key,
        Key::ShiftLeft
            | Key::ShiftRight
            | Key::ControlLeft
            | Key::ControlRight
            | Key::AltLeft
            | Key::AltRight
            | Key::SuperLeft
            | Key::SuperRight
    )
}

/// The stored text of a binding (`"Ctrl+Shift+S"`), readable back by
/// [`parse_binding`].
pub fn format_binding(s: &KeyboardShortcut) -> String {
    let m = s.modifiers;
    let mut out = String::new();
    if m.command || m.ctrl || m.mac_cmd {
        out.push_str("Ctrl+");
    }
    if m.shift {
        out.push_str("Shift+");
    }
    if m.alt {
        out.push_str("Alt+");
    }
    out.push_str(s.logical_key.name());
    out
}

/// The shortcut a key event makes, normalised so it compares equal to the
/// bindings (Ctrl and the macOS command key are both "command").
pub fn shortcut_of(modifiers: Modifiers, key: Key) -> KeyboardShortcut {
    let m = Modifiers {
        alt: modifiers.alt,
        ctrl: false,
        shift: modifiers.shift,
        mac_cmd: false,
        command: modifiers.command || modifiers.ctrl || modifiers.mac_cmd,
    };
    KeyboardShortcut::new(m, key)
}

/// Is this a function key (F1–F35)? Function keys type no text, so global
/// commands bound to them also work while a text field has focus.
pub fn is_function_key(key: Key) -> bool {
    let name = key.name();
    name.len() >= 2 && name.starts_with('F') && name[1..].bytes().all(|b| b.is_ascii_digit())
}

fn ember_bindings(cmd: Command) -> Vec<KeyboardShortcut> {
    let mut out: Vec<KeyboardShortcut> = cmd.shortcut().into_iter().collect();
    for &(m, k) in cmd.alt_shortcuts() {
        let s = KeyboardShortcut::new(m, k);
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// A command's bindings in a preset.
pub fn preset_bindings(preset: KeymapPreset, cmd: Command) -> Vec<KeyboardShortcut> {
    let k = |m: Modifiers, key: Key| KeyboardShortcut::new(m, key);
    let none = Modifiers::NONE;
    let ctrl = Modifiers::COMMAND;
    match preset {
        KeymapPreset::Ember => ember_bindings(cmd),
        KeymapPreset::Unity => match cmd {
            // Unity has no function-key play or step (F5/F10 stay the
            // script debugger's, like Visual Studio and Rider).
            Command::PlayToggle => vec![k(ctrl, Key::P)],
            Command::Step => vec![k(ctrl | Modifiers::ALT, Key::P)],
            _ => ember_bindings(cmd),
        },
        KeymapPreset::Godot => match cmd {
            Command::PlayToggle => vec![k(none, Key::F5)],
            Command::PlayFromHere => vec![k(none, Key::F6)],
            Command::Pause => vec![k(none, Key::F7)],
            Command::Stop => vec![k(none, Key::F8)],
            Command::Step => vec![k(ctrl | Modifiers::ALT, Key::P)],
            // Godot continues with F12; F5 continues too while a script
            // is paused (it plays otherwise), so "continue with F5" holds
            // in every preset.
            Command::DebugContinue => vec![k(none, Key::F12), k(none, Key::F5)],
            Command::DebugPause => Vec::new(),
            Command::Palette => vec![k(ctrl | Modifiers::SHIFT, Key::P), k(none, Key::F1)],
            // Godot's "Save All Scenes".
            Command::SaveAll => vec![k(ctrl | Modifiers::SHIFT | Modifiers::ALT, Key::S)],
            Command::ToggleSpace => vec![k(none, Key::T)],
            Command::ToolResize => Vec::new(),
            Command::ToggleSnap => vec![k(none, Key::Y)],
            _ => ember_bindings(cmd),
        },
        KeymapPreset::Unreal => match cmd {
            // Play In Editor. Esc (Unreal's stop) stays the game's: games
            // open their pause menus with it.
            Command::PlayToggle => vec![k(Modifiers::ALT, Key::P)],
            Command::Duplicate => vec![k(ctrl, Key::W), k(ctrl, Key::D)],
            // Ctrl+W duplicates; tabs close with Ctrl+F4 as in Unreal.
            Command::CloseTab => vec![k(ctrl, Key::F4)],
            Command::ToggleSpace => vec![k(ctrl, Key::Backtick)],
            // Unreal's Ctrl+P finds assets; the palette finds those too.
            Command::Palette => vec![k(ctrl, Key::P), k(ctrl, Key::K)],
            // Unreal's Save All and Save Current As.
            Command::SaveAll => vec![k(ctrl | Modifiers::SHIFT, Key::S)],
            Command::SaveAs => vec![k(ctrl | Modifiers::ALT, Key::S)],
            _ => ember_bindings(cmd),
        },
    }
}

/// Debugger commands that only take their keys while a script is paused
/// at a breakpoint (and leave them to the others otherwise).
pub fn paused_only(cmd: Command) -> bool {
    matches!(
        cmd,
        Command::DebugContinue
            | Command::DebugStepOver
            | Command::DebugStepInto
            | Command::DebugStepOut
    )
}

/// Commands that take their key while the running game has the keyboard
/// (every other editor key goes to the game then): Debug Pause and Toggle
/// Breakpoint. Continue and the Step commands also act, but only while the
/// game is stopped at a breakpoint.
pub fn acts_during_game(cmd: Command) -> bool {
    cmd.is_debug() && !paused_only(cmd)
}

/// Is `s` a key a game is likely to use itself: no Ctrl, Alt or Cmd and not
/// a function key (a letter, a digit, Space, an arrow, Shift+letter…)?
pub fn is_game_key(s: &KeyboardShortcut) -> bool {
    let m = s.modifiers;
    !(m.ctrl || m.alt || m.command || m.mac_cmd) && !is_function_key(s.logical_key)
}

/// Why binding `cmd` to `s` takes a key from the running game (`None`
/// when it does not).
pub fn game_key_warning(cmd: Command, s: &KeyboardShortcut) -> Option<String> {
    (acts_during_game(cmd) && is_game_key(s)).then(|| {
        format!(
            "{} of {} is a key games use: while the game has the keyboard, pressing it {} instead of reaching the game. Use a function key or add Ctrl or Alt.",
            format_binding(s),
            cmd.label(),
            if cmd == Command::DebugPause {
                "pauses the scripts"
            } else {
                "toggles a breakpoint"
            }
        )
    })
}

/// Two commands may share a key when they never want it at the same time:
/// Continue and the three Step commands work only while a script is
/// paused, the other commands only while it is not (F5 continues or plays,
/// F10 steps a line or a frame). Debug Pause (while the game runs) and
/// Toggle Breakpoint (any time) compete with every other command.
pub fn may_share(a: Command, b: Command) -> bool {
    use super::commands::CommandScope;
    let scopes = (a.scope(), b.scope());
    paused_only(a) != paused_only(b)
        // Scene and script commands never compete: one works in the scene
        // panels, the other in the script editor (Ctrl+G, F2).
        || scopes == (CommandScope::Scene, CommandScope::Script)
        || scopes == (CommandScope::Script, CommandScope::Scene)
}

/// The clipboard operation the windowing layer turns a chord into. egui's
/// desktop backend reports Ctrl+C / Ctrl+X / Ctrl+V (and Windows'
/// Ctrl+Insert / Shift+Delete / Shift+Insert, and the Copy/Cut/Paste
/// keys) as clipboard events instead of key presses, so these chords
/// cannot be recorded as shortcuts; their events run whatever the keymap
/// binds to the matching Ctrl chord ([`Keymap::clipboard_command`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardOp {
    /// `Event::Copy`.
    Copy,
    /// `Event::Cut`.
    Cut,
    /// `Event::Paste`.
    Paste,
}

impl ClipboardOp {
    /// The chords that produce the operation's event, the Ctrl one first.
    pub fn chords(self) -> [KeyboardShortcut; 3] {
        let k = KeyboardShortcut::new;
        let (c, s) = (Modifiers::COMMAND, Modifiers::SHIFT);
        match self {
            ClipboardOp::Copy => [
                k(c, Key::C),
                k(c, Key::Insert),
                k(Modifiers::NONE, Key::Copy),
            ],
            ClipboardOp::Cut => [
                k(c, Key::X),
                k(s, Key::Delete),
                k(Modifiers::NONE, Key::Cut),
            ],
            ClipboardOp::Paste => [
                k(c, Key::V),
                k(s, Key::Insert),
                k(Modifiers::NONE, Key::Paste),
            ],
        }
    }

    /// The operation of a clipboard event.
    pub fn of_event(e: &egui::Event) -> Option<ClipboardOp> {
        match e {
            egui::Event::Copy => Some(ClipboardOp::Copy),
            egui::Event::Cut => Some(ClipboardOp::Cut),
            egui::Event::Paste(_) => Some(ClipboardOp::Paste),
            _ => None,
        }
    }
}

/// Is `s` a chord the windowing layer reserves for the clipboard?
pub fn clipboard_chord(s: &KeyboardShortcut) -> Option<ClipboardOp> {
    [ClipboardOp::Copy, ClipboardOp::Cut, ClipboardOp::Paste]
        .into_iter()
        .find(|op| op.chords().contains(s))
}

/// Keys with a fixed meaning in a panel, outside the keymap: binding a
/// command to one of them would make one key press do two things.
pub const FIXED_KEYS: &[(Modifiers, Key, &str)] = &[
    (
        Modifiers::NONE,
        Key::V,
        "Scene view: hold to snap to vertices",
    ),
    (
        Modifiers::NONE,
        Key::S,
        "Scene view: hold while moving to drop onto surfaces",
    ),
    (Modifiers::NONE, Key::ArrowUp, "Hierarchy: previous entity"),
    (Modifiers::NONE, Key::ArrowDown, "Hierarchy: next entity"),
    (
        Modifiers::NONE,
        Key::ArrowLeft,
        "Hierarchy: collapse / parent",
    ),
    (Modifiers::NONE, Key::ArrowRight, "Hierarchy: expand"),
    (
        Modifiers::SHIFT,
        Key::ArrowUp,
        "Hierarchy: extend the selection up",
    ),
    (
        Modifiers::SHIFT,
        Key::ArrowDown,
        "Hierarchy: extend the selection down",
    ),
    (
        Modifiers::COMMAND,
        Key::Space,
        "Script editor: show completions",
    ),
    (Modifiers::NONE, Key::F3, "Script editor: find next"),
    (Modifiers::SHIFT, Key::F3, "Script editor: find previous"),
];

/// What a fixed key does (`None` when `s` is free for the keymap).
pub fn fixed_key(s: &KeyboardShortcut) -> Option<&'static str> {
    FIXED_KEYS
        .iter()
        .find(|(m, k, _)| KeyboardShortcut::new(*m, *k) == *s)
        .map(|(_, _, what)| *what)
}

/// Why `s` cannot be bound by pressing it (`None`: it can).
pub fn unbindable_reason(ctx: &egui::Context, s: &KeyboardShortcut) -> Option<String> {
    if let Some(op) = clipboard_chord(s) {
        let owner = match current(ctx).clipboard_command(op) {
            Some(cmd) => format!("It stays with {}.", cmd.label()),
            None => "It does nothing while no command has it.".to_string(),
        };
        return Some(format!(
            "{} is a system clipboard key: the window reports it as {op:?}, never as a key press, so it cannot be recorded. {owner}",
            ctx.format_shortcut(s),
        ));
    }
    fixed_key(s).map(|what| {
        format!(
            "{} is fixed ({what}) and cannot be bound to a command.",
            ctx.format_shortcut(s)
        )
    })
}

/// A key press matching `s` exactly: the same modifiers, no extra ones
/// (egui's own matching ignores an extra Shift or Alt, so Ctrl+Shift+W
/// would also close a tab). An extra Shift is accepted only for symbols
/// typed with Shift on common layouts (`+`, `?`, `:`, …).
pub fn matches_exactly(modifiers: Modifiers, key: Key, s: &KeyboardShortcut) -> bool {
    if key != s.logical_key {
        return false;
    }
    let pressed = shortcut_of(modifiers, key);
    if pressed == *s {
        return true;
    }
    let shifted_symbol = matches!(
        key,
        Key::Plus
            | Key::Questionmark
            | Key::Colon
            | Key::Pipe
            | Key::Exclamationmark
            | Key::OpenCurlyBracket
            | Key::CloseCurlyBracket
    );
    shifted_symbol
        && !s.modifiers.shift
        && pressed.modifiers.shift
        && shortcut_of(
            Modifiers {
                shift: false,
                ..modifiers
            },
            key,
        ) == *s
}

/// Consumes one key press matching `s` exactly ([`matches_exactly`]).
pub fn consume_exact(i: &mut egui::InputState, s: &KeyboardShortcut) -> bool {
    let mut hit = false;
    i.events.retain(|e| match e {
        egui::Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } if !hit && matches_exactly(*modifiers, *key, s) => {
            hit = true;
            false
        }
        _ => true,
    });
    hit
}

/// Two commands bound to the same key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The shared binding.
    pub shortcut: KeyboardShortcut,
    /// The command matched first (it wins the key).
    pub first: Command,
    /// The command that never sees the key.
    pub second: Command,
}

/// Effective bindings of every bindable command and plugin action.
#[derive(Clone, Debug, PartialEq)]
pub struct Keymap {
    entries: Vec<(Command, Vec<KeyboardShortcut>)>,
    /// Plugin actions with keys, by [`plugin_action_id`].
    plugins: Vec<(String, Vec<KeyboardShortcut>)>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(&KeymapPrefs::default())
    }
}

impl Keymap {
    /// Resolves a stored keymap (unreadable overrides fall back to the
    /// preset's bindings).
    pub fn new(prefs: &KeymapPrefs) -> Self {
        let entries = Command::ALL
            .iter()
            .map(|&cmd| {
                let bindings = match prefs.overrides.get(&command_id(cmd)) {
                    Some(texts) => parse_list(texts),
                    None => preset_bindings(prefs.preset, cmd),
                };
                (cmd, bindings)
            })
            .collect();
        let plugins = prefs
            .plugins
            .iter()
            .map(|(id, texts)| (id.clone(), parse_list(texts)))
            .filter(|(_, list)| !list.is_empty())
            .collect();
        Self { entries, plugins }
    }

    /// The keys of a plugin action ([`plugin_action_id`]).
    pub fn plugin_bindings(&self, id: &str) -> &[KeyboardShortcut] {
        self.plugins
            .iter()
            .find(|(p, _)| p == id)
            .map(|(_, b)| b.as_slice())
            .unwrap_or(&[])
    }

    /// Every plugin action with keys, by id.
    pub fn plugin_entries(&self) -> &[(String, Vec<KeyboardShortcut>)] {
        &self.plugins
    }

    /// The plugin actions (other than `except`) bound to `shortcut`.
    pub fn plugin_users_of(
        &self,
        shortcut: &KeyboardShortcut,
        except: Option<&str>,
    ) -> Vec<String> {
        self.plugins
            .iter()
            .filter(|(id, b)| Some(id.as_str()) != except && b.contains(shortcut))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Every command bound to `shortcut` (what a plugin action would
    /// compete with).
    pub fn commands_using(&self, shortcut: &KeyboardShortcut) -> Vec<Command> {
        self.entries
            .iter()
            .filter(|(_, b)| b.contains(shortcut))
            .map(|(c, _)| *c)
            .collect()
    }

    /// Plugin keys that a command or another plugin action also has:
    /// (plugin action id, key). The command wins such a key.
    pub fn plugin_conflicts(&self) -> Vec<(String, KeyboardShortcut)> {
        let mut out = Vec::new();
        for (i, (id, keys)) in self.plugins.iter().enumerate() {
            for s in keys {
                let shared = !self.commands_using(s).is_empty()
                    || self.plugins[..i].iter().any(|(_, b)| b.contains(s));
                if shared {
                    out.push((id.clone(), *s));
                }
            }
        }
        out
    }

    /// The bindings of a command (empty when unbound or not bindable).
    pub fn bindings(&self, cmd: Command) -> &[KeyboardShortcut] {
        self.entries
            .iter()
            .find(|(c, _)| *c == cmd)
            .map(|(_, b)| b.as_slice())
            .unwrap_or(&[])
    }

    /// The first binding of a command.
    pub fn primary(&self, cmd: Command) -> Option<KeyboardShortcut> {
        self.bindings(cmd).first().copied()
    }

    /// Every binding (`true`: not the command's first one) in the order
    /// they are matched: bindings with more modifiers first, then palette
    /// order. egui matches a shortcut while extra Shift/Alt are held, so
    /// Ctrl+D would otherwise swallow Ctrl+Shift+D.
    pub fn match_order(&self) -> Vec<(Command, KeyboardShortcut, bool)> {
        let mut order: Vec<(Command, KeyboardShortcut, bool)> = Vec::new();
        for (cmd, bindings) in &self.entries {
            for (i, s) in bindings.iter().enumerate() {
                order.push((*cmd, *s, i > 0));
            }
        }
        // A stable sort keeps the palette order among equals.
        order.sort_by_key(|(_, s, _)| std::cmp::Reverse(modifier_count(s.modifiers)));
        order
    }

    /// The commands (other than `except`) that would compete with `except`
    /// for `shortcut`.
    pub fn users_of(&self, shortcut: &KeyboardShortcut, except: Command) -> Vec<Command> {
        self.entries
            .iter()
            .filter(|(c, b)| *c != except && !may_share(*c, except) && b.contains(shortcut))
            .map(|(c, _)| *c)
            .collect()
    }

    /// The command a clipboard event runs: the one bound to the
    /// operation's chords (Ctrl+C for Copy, …), in matching order. `None`
    /// when the user unbound them.
    pub fn clipboard_command(&self, op: ClipboardOp) -> Option<Command> {
        let order = self.match_order();
        op.chords().iter().find_map(|chord| {
            order
                .iter()
                .find(|(_, s, _)| s == chord)
                .map(|(cmd, _, _)| *cmd)
        })
    }

    /// Bindings that use a fixed key ([`FIXED_KEYS`]): (command, binding,
    /// what the key does).
    pub fn fixed_conflicts(&self) -> Vec<(Command, KeyboardShortcut, &'static str)> {
        self.entries
            .iter()
            .flat_map(|(cmd, b)| {
                b.iter()
                    .filter_map(move |s| fixed_key(s).map(|what| (*cmd, *s, what)))
            })
            .collect()
    }

    /// Bindings that take a key from the running game (see
    /// [`game_key_warning`]): (command, binding, message).
    pub fn game_key_warnings(&self) -> Vec<(Command, KeyboardShortcut, String)> {
        self.entries
            .iter()
            .flat_map(|(cmd, b)| {
                b.iter()
                    .filter_map(move |s| game_key_warning(*cmd, s).map(|w| (*cmd, *s, w)))
            })
            .collect()
    }

    /// Bindings shared by commands that would compete for them.
    pub fn conflicts(&self) -> Vec<Conflict> {
        let order = self.match_order();
        let mut out = Vec::new();
        for (i, (a, s, _)) in order.iter().enumerate() {
            for (b, t, _) in &order[i + 1..] {
                if s == t && a != b && !may_share(*a, *b) {
                    out.push(Conflict {
                        shortcut: *s,
                        first: *a,
                        second: *b,
                    });
                }
            }
        }
        out
    }

    /// Menu text of a command's bindings (`"Ctrl+P, F5"`), formatted for
    /// the platform.
    pub fn text(&self, ctx: &egui::Context, cmd: Command) -> String {
        self.bindings(cmd)
            .iter()
            .map(|s| ctx.format_shortcut(s))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Text of a command's first binding only (tight spots: tooltips with
    /// several commands, the status bar).
    pub fn primary_text(&self, ctx: &egui::Context, cmd: Command) -> Option<String> {
        self.primary(cmd).map(|s| ctx.format_shortcut(&s))
    }
}

fn modifier_count(m: Modifiers) -> u8 {
    u8::from(m.command || m.ctrl || m.mac_cmd) + u8::from(m.shift) + u8::from(m.alt)
}

fn keymap_id() -> egui::Id {
    egui::Id::unique("ember_keymap")
}

fn default_keymap() -> Arc<Keymap> {
    static DEFAULT: OnceLock<Arc<Keymap>> = OnceLock::new();
    DEFAULT.get_or_init(|| Arc::new(Keymap::default())).clone()
}

/// The commands the guides name by key (the palette, saving, playing,
/// undo): what [`guide_key_differences`] compares.
pub const GUIDE_COMMANDS: &[Command] = &[
    Command::Palette,
    Command::Save,
    Command::SaveAll,
    Command::PlayToggle,
    Command::Stop,
    Command::Undo,
    Command::Redo,
    Command::Duplicate,
    Command::Frame,
];

/// The [`GUIDE_COMMANDS`] whose first key in `keymap` differs from the
/// Ember preset's, the keys the documentation names: (command, the key in
/// use or "no key", the key the guides name). The documentation window
/// lists them so a Godot, Unity or Unreal user (or one who remapped) reads
/// their own keys next to the guide's.
pub fn guide_key_differences(
    ctx: &egui::Context,
    keymap: &Keymap,
) -> Vec<(Command, String, String)> {
    let ember = default_keymap();
    GUIDE_COMMANDS
        .iter()
        .filter_map(|&cmd| {
            let guide = ember.primary_text(ctx, cmd)?;
            let mine = keymap.primary_text(ctx, cmd);
            (mine.as_deref() != Some(guide.as_str()))
                .then(|| (cmd, mine.unwrap_or_else(|| "no key".into()), guide))
        })
        .collect()
}

/// Makes `keymap` the one every menu, tooltip and shortcut uses.
pub fn install(ctx: &egui::Context, keymap: Arc<Keymap>) {
    ctx.data_mut(|d| d.insert_temp(keymap_id(), keymap));
}

/// The keymap in use (Ember's defaults until one is installed).
pub fn current(ctx: &egui::Context) -> Arc<Keymap> {
    ctx.data(|d| d.get_temp::<Arc<Keymap>>(keymap_id()))
        .unwrap_or_else(default_keymap)
}

/// The resolved keymap of the preferences, rebuilt when they change.
#[derive(Clone, Debug, Default)]
pub struct KeymapCache {
    source: KeymapPrefs,
    map: Arc<Keymap>,
}

impl KeymapCache {
    /// The keymap for `prefs` (resolved again only when they changed).
    pub fn get(&mut self, prefs: &KeymapPrefs) -> Arc<Keymap> {
        if &self.source != prefs {
            self.source = prefs.clone();
            self.map = Arc::new(Keymap::new(prefs));
        }
        self.map.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_actions_keep_their_keys_and_conflicts_are_found() {
        let mut prefs = KeymapPrefs::default();
        let id = plugin_action_id("editor/ring_tool.spk", "spawn_ring");
        assert_eq!(id, "editor/ring_tool.spk::spawn_ring");
        let k = parse_binding("Ctrl+Alt+R").unwrap();
        prefs.set_plugin(&id, &[k]);
        let map = Keymap::new(&prefs);
        assert_eq!(map.plugin_bindings(&id), &[k]);
        assert!(map.plugin_conflicts().is_empty());
        assert_eq!(map.plugin_users_of(&k, None), vec![id.clone()]);
        assert!(map.plugin_users_of(&k, Some(&id)).is_empty());
        // A key a command has is a conflict.
        let save = map.primary(Command::Save).unwrap();
        prefs.set_plugin(&id, &[k, save]);
        let map = Keymap::new(&prefs);
        assert_eq!(map.plugin_conflicts(), vec![(id.clone(), save)]);
        // Kept through a save and a hand edit; junk is dropped.
        let json = serde_json::to_string(&prefs).unwrap();
        let mut back: KeymapPrefs = serde_json::from_str(&json).unwrap();
        back.plugins
            .insert("no separator".into(), vec!["F2".into()]);
        back.plugins
            .insert("a.spk::f".into(), vec!["not a key".into()]);
        back.sanitize();
        assert_eq!(back.plugins.len(), 1);
        assert_eq!(Keymap::new(&back).plugin_bindings(&id), &[k, save]);
        // Switching presets keeps them.
        back.switch_preset(KeymapPreset::Godot);
        assert_eq!(Keymap::new(&back).plugin_bindings(&id).len(), 2);
        prefs.set_plugin(&id, &[]);
        assert!(prefs.plugins.is_empty());
    }

    #[test]
    fn ids_are_snake_case_and_round_trip() {
        assert_eq!(command_id(Command::SaveAs), "save_as");
        assert_eq!(command_id(Command::SelectAll), "select_all");
        assert_eq!(command_id(Command::Save), "save");
        for &c in Command::ALL {
            assert_eq!(command_by_id(&command_id(c)), Some(c), "{c:?}");
        }
        assert_eq!(command_by_id("no_such_command"), None);
    }

    #[test]
    fn bindings_parse_and_format() {
        let s = parse_binding("Ctrl+Shift+S").unwrap();
        assert_eq!(
            s,
            KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::S)
        );
        assert_eq!(format_binding(&s), "Ctrl+Shift+S");
        assert_eq!(parse_binding("f5").unwrap().logical_key, Key::F5);
        assert_eq!(
            parse_binding(" cmd + k ").unwrap(),
            KeyboardShortcut::new(Modifiers::COMMAND, Key::K)
        );
        assert_eq!(
            parse_binding("Alt+[").unwrap().logical_key,
            Key::OpenBracket
        );
        assert_eq!(parse_binding("Ctrl++").unwrap().logical_key, Key::Plus);
        for bad in ["", "Ctrl+", "Hyper+A", "Ctrl+NoSuchKey", &"A".repeat(100)] {
            assert!(parse_binding(bad).is_none(), "{bad:?}");
        }
        // Every key name survives a round trip; lone modifiers are no keys.
        for &key in Key::ALL {
            let s = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::ALT, key);
            let expected = (!is_modifier_key(key)).then_some(s);
            assert_eq!(parse_binding(&format_binding(&s)), expected, "{key:?}");
        }
        assert!(parse_binding("Ctrl+ControlLeft").is_none());
    }

    #[test]
    fn presets_have_no_conflicts() {
        for preset in KeymapPreset::ALL {
            let map = Keymap::new(&KeymapPrefs {
                preset,
                ..Default::default()
            });
            assert_eq!(map.conflicts(), Vec::new(), "{preset:?}");
            assert_eq!(map.fixed_conflicts(), Vec::new(), "{preset:?}");
            // The essentials stay reachable in every preset.
            for c in [
                Command::Save,
                Command::Undo,
                Command::PlayToggle,
                Command::Palette,
            ] {
                assert!(!map.bindings(c).is_empty(), "{preset:?} {c:?}");
            }
        }
    }

    #[test]
    fn presets_differ_where_the_editors_differ() {
        let godot = Keymap::new(&KeymapPrefs {
            preset: KeymapPreset::Godot,
            ..Default::default()
        });
        assert_eq!(
            godot.primary(Command::Stop),
            Some(KeyboardShortcut::new(Modifiers::NONE, Key::F8))
        );
        assert_eq!(
            godot.primary(Command::ToggleSpace),
            Some(KeyboardShortcut::new(Modifiers::NONE, Key::T))
        );
        let unity = Keymap::new(&KeymapPrefs {
            preset: KeymapPreset::Unity,
            ..Default::default()
        });
        assert!(
            !unity
                .bindings(Command::PlayToggle)
                .contains(&KeyboardShortcut::new(Modifiers::NONE, Key::F5))
        );
        let unreal = Keymap::new(&KeymapPrefs {
            preset: KeymapPreset::Unreal,
            ..Default::default()
        });
        let ks = KeyboardShortcut::new;
        assert_eq!(
            unreal.primary(Command::PlayToggle),
            Some(ks(Modifiers::ALT, Key::P))
        );
        assert!(
            unreal
                .bindings(Command::Duplicate)
                .contains(&ks(Modifiers::COMMAND, Key::W))
        );
        assert!(
            unreal
                .bindings(Command::Duplicate)
                .contains(&ks(Modifiers::COMMAND, Key::D))
        );
        assert_eq!(
            unreal.primary(Command::DropToFloor),
            Some(ks(Modifiers::NONE, Key::End))
        );
        assert_eq!(
            unreal.primary(Command::Frame),
            Some(ks(Modifiers::NONE, Key::F))
        );
        for (cmd, key) in [
            (Command::ToolMove, Key::W),
            (Command::ToolRotate, Key::E),
            (Command::ToolScale, Key::R),
        ] {
            assert_eq!(
                unreal.primary(cmd),
                Some(ks(Modifiers::NONE, key)),
                "{cmd:?}"
            );
        }
        assert_eq!(
            unreal.primary(Command::ToggleSpace),
            Some(ks(Modifiers::COMMAND, Key::Backtick))
        );
        assert_eq!(
            KeymapPreset::from_name("unreal"),
            Some(KeymapPreset::Unreal)
        );
        let ember = Keymap::default();
        assert_eq!(
            ember.bindings(Command::PlayToggle),
            &[
                KeyboardShortcut::new(Modifiers::COMMAND, Key::P),
                KeyboardShortcut::new(Modifiers::NONE, Key::F5)
            ]
        );
    }

    #[test]
    fn overrides_replace_and_reset() {
        let mut prefs = KeymapPrefs::default();
        let f6 = KeyboardShortcut::new(Modifiers::NONE, Key::F6);
        prefs.set(Command::Frame, &[f6, f6]);
        assert!(prefs.is_overridden(Command::Frame));
        assert_eq!(prefs.overrides["frame"], vec!["F6".to_string()]);
        let map = Keymap::new(&prefs);
        assert_eq!(map.bindings(Command::Frame), &[f6]);
        // Setting the preset's own bindings removes the override.
        prefs.set(
            Command::Frame,
            &preset_bindings(KeymapPreset::Ember, Command::Frame),
        );
        assert!(!prefs.is_overridden(Command::Frame));
        // An empty list unbinds.
        prefs.set(Command::Frame, &[]);
        assert!(Keymap::new(&prefs).bindings(Command::Frame).is_empty());
        prefs.reset(Command::Frame);
        assert_eq!(Keymap::new(&prefs).bindings(Command::Frame).len(), 1);
    }

    #[test]
    fn sanitize_drops_what_a_hand_edit_broke() {
        let mut prefs: KeymapPrefs = serde_json::from_str(
            r#"{"preset":"Godot","overrides":{
                "frame":["F6","nonsense","F6","Ctrl+1","Ctrl+2","Ctrl+3","Ctrl+4"],
                "bogus":["F1"],
                "save":["Ctrl+S"]
            }}"#,
        )
        .unwrap();
        prefs.sanitize();
        assert_eq!(prefs.preset, KeymapPreset::Godot);
        assert_eq!(
            prefs.overrides["frame"],
            vec!["F6", "Ctrl+1", "Ctrl+2", "Ctrl+3"]
        );
        assert!(!prefs.overrides.contains_key("bogus"));
        assert!(
            !prefs.overrides.contains_key("save"),
            "same as the preset: no override needed"
        );
    }

    #[test]
    fn reading_is_lenient_field_by_field() {
        // An unknown preset (a newer editor's) falls back to the default;
        // a name in another case is still recognised.
        let p: KeymapPrefs = serde_json::from_str(r#"{"preset":"Blender"}"#).unwrap();
        assert_eq!(p.preset, KeymapPreset::Ember);
        let p: KeymapPrefs =
            serde_json::from_str(r#"{"preset":"godot","overrides":{"frame":"F6"}}"#).unwrap();
        assert_eq!(p.preset, KeymapPreset::Godot);
        assert_eq!(p.overrides["frame"], vec!["F6".to_string()]);
        // Values of the wrong shape are skipped, the rest kept.
        let p: KeymapPrefs = serde_json::from_str(
            r#"{"preset":7,"overrides":{"frame":3,"save":["Ctrl+S",4]},"other_presets":"x"}"#,
        )
        .unwrap();
        assert_eq!(p.preset, KeymapPreset::Ember);
        assert!(!p.overrides.contains_key("frame"));
        assert_eq!(p.overrides["save"], vec!["Ctrl+S".to_string()]);
        let p: KeymapPrefs = serde_json::from_str(r#"{"overrides":[1,2]}"#).unwrap();
        assert!(p.overrides.is_empty());
    }

    #[test]
    fn switching_presets_keeps_each_presets_overrides() {
        let mut prefs = KeymapPrefs::default();
        let f5 = KeyboardShortcut::new(Modifiers::NONE, Key::F5);
        let f8 = KeyboardShortcut::new(Modifiers::NONE, Key::F8);
        prefs.set(Command::PlayToggle, &[f5]);
        prefs.set(Command::Frame, &[f8]);
        prefs.switch_preset(KeymapPreset::Godot);
        // Godot's own keys, no carried-over Frame on F8 (Godot's Stop).
        let godot = Keymap::new(&prefs);
        assert_eq!(godot.bindings(Command::Stop), &[f8]);
        assert_ne!(godot.bindings(Command::Frame), &[f8]);
        assert!(godot.conflicts().is_empty());
        // Back to Ember: the Ember overrides return (Play = F5 only).
        prefs.switch_preset(KeymapPreset::Ember);
        let ember = Keymap::new(&prefs);
        assert_eq!(ember.bindings(Command::PlayToggle), &[f5]);
        assert_eq!(ember.bindings(Command::Frame), &[f8]);
        assert!(prefs.other_presets.is_empty());
        // The put-aside overrides survive a save and load.
        prefs.switch_preset(KeymapPreset::Unity);
        let text = serde_json::to_string(&prefs).unwrap();
        let mut back: KeymapPrefs = serde_json::from_str(&text).unwrap();
        back.sanitize();
        assert_eq!(back, prefs);
        back.switch_preset(KeymapPreset::Ember);
        assert_eq!(Keymap::new(&back).bindings(Command::PlayToggle), &[f5]);
    }

    #[test]
    fn clipboard_events_follow_the_keymap() {
        let map = Keymap::default();
        assert_eq!(
            map.clipboard_command(ClipboardOp::Copy),
            Some(Command::Copy)
        );
        assert_eq!(
            map.clipboard_command(ClipboardOp::Paste),
            Some(Command::Paste)
        );
        let mut prefs = KeymapPrefs::default();
        prefs.set(Command::Copy, &[]);
        assert_eq!(
            Keymap::new(&prefs).clipboard_command(ClipboardOp::Copy),
            None
        );
        let ctrl_c = KeyboardShortcut::new(Modifiers::COMMAND, Key::C);
        prefs.set(Command::Frame, &[ctrl_c]);
        assert_eq!(
            Keymap::new(&prefs).clipboard_command(ClipboardOp::Copy),
            Some(Command::Frame)
        );
        assert_eq!(clipboard_chord(&ctrl_c), Some(ClipboardOp::Copy));
        assert_eq!(
            clipboard_chord(&KeyboardShortcut::new(Modifiers::SHIFT, Key::Delete)),
            Some(ClipboardOp::Cut)
        );
        assert_eq!(
            clipboard_chord(&KeyboardShortcut::new(Modifiers::COMMAND, Key::D)),
            None
        );
        let ctx = crate::gui::ran_context();
        assert!(unbindable_reason(&ctx, &ctrl_c).is_some());
        let up = KeyboardShortcut::new(Modifiers::NONE, Key::ArrowUp);
        assert!(unbindable_reason(&ctx, &up).is_some());
        let g = KeyboardShortcut::new(Modifiers::NONE, Key::G);
        assert!(unbindable_reason(&ctx, &g).is_none());
    }

    #[test]
    fn exact_matching_rejects_extra_modifiers() {
        let ctrl_w = KeyboardShortcut::new(Modifiers::COMMAND, Key::W);
        let cs = Modifiers::COMMAND | Modifiers::SHIFT;
        assert!(matches_exactly(Modifiers::COMMAND, Key::W, &ctrl_w));
        assert!(!matches_exactly(cs, Key::W, &ctrl_w));
        assert!(!matches_exactly(
            Modifiers::COMMAND | Modifiers::ALT,
            Key::W,
            &ctrl_w
        ));
        assert!(!matches_exactly(Modifiers::NONE, Key::W, &ctrl_w));
        // `+` is typed with Shift on most layouts.
        let ctrl_plus = KeyboardShortcut::new(Modifiers::COMMAND, Key::Plus);
        assert!(matches_exactly(cs, Key::Plus, &ctrl_plus));
    }

    #[test]
    fn plain_keys_on_debug_pause_are_flagged() {
        assert!(Keymap::default().game_key_warnings().is_empty());
        let mut prefs = KeymapPrefs::default();
        let p = KeyboardShortcut::new(Modifiers::NONE, Key::P);
        let shift_p = KeyboardShortcut::new(Modifiers::SHIFT, Key::P);
        let ctrl_p = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        let f6 = KeyboardShortcut::new(Modifiers::NONE, Key::F6);
        prefs.set(Command::DebugPause, &[p, shift_p, ctrl_p, f6]);
        prefs.set(
            Command::DebugStepOver,
            &[KeyboardShortcut::new(Modifiers::NONE, Key::N)],
        );
        let w = Keymap::new(&prefs).game_key_warnings();
        let flagged: Vec<_> = w.iter().map(|(c, s, _)| (*c, *s)).collect();
        assert_eq!(
            flagged,
            vec![(Command::DebugPause, p), (Command::DebugPause, shift_p)],
            "chords, function keys and paused-only commands are fine"
        );
        assert!(
            w[0].2.starts_with("P of Pause Scripts") && w[0].2.contains("pauses"),
            "{}",
            w[0].2
        );
        prefs.set(
            Command::DebugToggleBreakpoint,
            &[KeyboardShortcut::new(Modifiers::NONE, Key::Space)],
        );
        assert!(
            Keymap::new(&prefs)
                .game_key_warnings()
                .iter()
                .any(|(c, _, m)| *c == Command::DebugToggleBreakpoint && m.contains("breakpoint"))
        );
    }

    #[test]
    fn conflicts_are_found_and_debugger_keys_may_overlap() {
        let mut prefs = KeymapPrefs::default();
        let ctrl_d = KeyboardShortcut::new(Modifiers::COMMAND, Key::D);
        prefs.set(Command::Frame, &[ctrl_d]);
        let map = Keymap::new(&prefs);
        let c = map.conflicts();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].shortcut, ctrl_d);
        assert!([c[0].first, c[0].second].contains(&Command::Duplicate));
        assert_eq!(
            map.users_of(&ctrl_d, Command::Frame),
            vec![Command::Duplicate]
        );
        // F5 is shared by Continue (while paused) and Play on purpose.
        let f5 = KeyboardShortcut::new(Modifiers::NONE, Key::F5);
        assert!(
            Keymap::default()
                .users_of(&f5, Command::PlayToggle)
                .is_empty()
        );
        // Toggle Breakpoint and Debug Pause are not paused-only: they
        // compete like any command.
        let f9 = KeyboardShortcut::new(Modifiers::NONE, Key::F9);
        assert_eq!(
            Keymap::default().users_of(&f9, Command::ToggleGrid),
            vec![Command::DebugToggleBreakpoint]
        );
        let f6 = KeyboardShortcut::new(Modifiers::NONE, Key::F6);
        assert_eq!(
            Keymap::default().users_of(&f6, Command::ToggleGrid),
            vec![Command::DebugPause]
        );
        let mut prefs = KeymapPrefs::default();
        prefs.set(
            Command::DebugToggleBreakpoint,
            &[KeyboardShortcut::new(Modifiers::COMMAND, Key::G)],
        );
        // It shadows Group (Go to Line shares Ctrl+G with Group: one acts
        // in scripts, the other in the scene).
        assert_eq!(Keymap::new(&prefs).conflicts().len(), 2, "shadows Group");
        // Paused-only commands do not share among themselves.
        assert!(!may_share(Command::DebugContinue, Command::DebugStepOver));
        assert!(may_share(Command::DebugStepOver, Command::Step));
    }

    #[test]
    fn match_order_puts_more_modifiers_first() {
        let order = Keymap::default().match_order();
        let count = |s: &KeyboardShortcut| modifier_count(s.modifiers);
        assert!(order.windows(2).all(|w| count(&w[0].1) >= count(&w[1].1)));
    }

    #[test]
    fn function_keys_and_event_shortcuts() {
        assert!(is_function_key(Key::F5));
        assert!(is_function_key(Key::F35));
        assert!(!is_function_key(Key::F));
        assert!(!is_function_key(Key::Escape));
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        assert_eq!(
            shortcut_of(ctrl, Key::S),
            KeyboardShortcut::new(Modifiers::COMMAND, Key::S)
        );
    }

    #[test]
    fn the_context_keymap_falls_back_to_the_defaults() {
        let ctx = crate::gui::ran_context();
        assert_eq!(*current(&ctx), Keymap::default());
        let mut prefs = KeymapPrefs::default();
        prefs.set(Command::Frame, &[]);
        let mut cache = KeymapCache::default();
        let map = cache.get(&prefs);
        install(&ctx, map.clone());
        assert!(current(&ctx).bindings(Command::Frame).is_empty());
        assert!(Arc::ptr_eq(&map, &cache.get(&prefs)), "cached");
        assert_eq!(
            current(&ctx).text(&ctx, Command::Delete),
            "Delete, Backspace"
        );
    }
}
