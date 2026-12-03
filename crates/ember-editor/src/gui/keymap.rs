//! The effective keyboard bindings of the editor's commands.
//!
//! Every shortcut — the global shortcut handler, menu entries, the command
//! palette, tooltips and the shortcut editor — reads its keys from one
//! [`Keymap`], so remapping a command in Preferences changes it everywhere at
//! once. A keymap is a *preset* (Ember's own defaults, or the bindings Unity
//! and Godot users have in their fingers) plus the user's per-command
//! overrides, stored in the editor preferences as readable text
//! (`"Ctrl+Shift+S"`) under a stable command id (`"save_as"`).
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
}

impl KeymapPreset {
    /// Every preset, in menu order.
    pub const ALL: [KeymapPreset; 3] = [
        KeymapPreset::Ember,
        KeymapPreset::Unity,
        KeymapPreset::Godot,
    ];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            KeymapPreset::Ember => "Ember (default)",
            KeymapPreset::Unity => "Unity",
            KeymapPreset::Godot => "Godot",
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
        }
    }
}

/// The keymap as stored in the preferences: a preset plus per-command
/// overrides (command id → binding texts; an empty list unbinds).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeymapPrefs {
    /// Base bindings.
    pub preset: KeymapPreset,
    /// Commands whose bindings differ from the preset.
    pub overrides: BTreeMap<String, Vec<String>>,
}

impl KeymapPrefs {
    /// Drops what a hand-edited preferences file got wrong: unknown command
    /// ids, unreadable bindings, duplicates, too many entries, and
    /// overrides that equal the preset.
    pub fn sanitize(&mut self) {
        let preset = self.preset;
        let mut clean = BTreeMap::new();
        for (id, texts) in std::mem::take(&mut self.overrides) {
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
        self.overrides = clean;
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
/// Derived from the variant name, so new commands get one automatically.
pub fn command_id(cmd: Command) -> String {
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
            Command::DebugContinue => vec![k(none, Key::F12)],
            Command::DebugPause => Vec::new(),
            Command::Palette => vec![k(ctrl | Modifiers::SHIFT, Key::P), k(none, Key::F1)],
            Command::ToggleSpace => vec![k(none, Key::T)],
            Command::ToolResize => Vec::new(),
            Command::ToggleSnap => vec![k(none, Key::Y)],
            _ => ember_bindings(cmd),
        },
    }
}

/// Two commands may share a key when they never want it at the same time:
/// the debugger's commands take their keys only while a script is paused
/// and leave them to the others otherwise (F5 continues or plays, F10 steps
/// a line or a frame).
pub fn may_share(a: Command, b: Command) -> bool {
    a.is_debug() != b.is_debug()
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

/// Effective bindings of every bindable command.
#[derive(Clone, Debug, PartialEq)]
pub struct Keymap {
    entries: Vec<(Command, Vec<KeyboardShortcut>)>,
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
                    Some(texts) => {
                        let mut list: Vec<KeyboardShortcut> = Vec::new();
                        for s in texts.iter().filter_map(|t| parse_binding(t)) {
                            if !list.contains(&s) && list.len() < MAX_BINDINGS {
                                list.push(s);
                            }
                        }
                        list
                    }
                    None => preset_bindings(prefs.preset, cmd),
                };
                (cmd, bindings)
            })
            .collect();
        Self { entries }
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
                overrides: BTreeMap::new(),
            });
            assert_eq!(map.conflicts(), Vec::new(), "{preset:?}");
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
            overrides: BTreeMap::new(),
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
            overrides: BTreeMap::new(),
        });
        assert!(
            !unity
                .bindings(Command::PlayToggle)
                .contains(&KeyboardShortcut::new(Modifiers::NONE, Key::F5))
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
        // Unknown presets fall back to the defaults instead of failing.
        assert!(serde_json::from_str::<KeymapPrefs>(r#"{"preset":"Blender"}"#).is_err());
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
        let ctx = egui::Context::default();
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
