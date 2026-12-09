//! Platform-independent input state.
//!
//! The runtime translates window and gamepad events into [`InputState`]
//! calls; scripts, the editor and tests read from it. Simulated input (for
//! example from the AI control server) goes through exactly the same API.
//!
//! ## Edge layers
//!
//! "Down" state (held keys, buttons, axes) is a snapshot. "Pressed" and
//! "released" are *edges*, and edges are consumed at two different rates:
//! once per rendered frame (`on_update`) and once per fixed step
//! (`on_fixed_update`). A single edge set cleared per frame made a press
//! visible to zero fixed steps (on fast displays a frame often runs none)
//! or to several (on slow ones). Every edge is therefore recorded in two
//! layers: the frame layer, cleared by [`InputState::end_frame`], and the
//! fixed layer, cleared by [`InputState::end_fixed_step`] after each fixed
//! step. While the game loop runs fixed steps it switches queries to the
//! fixed layer ([`InputState::set_fixed_context`]), so every press is seen
//! by exactly one `on_update` and exactly one `on_fixed_update`, even when
//! the key went down and up again between two steps.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use glam::Vec2;
use serde::{Deserialize, Serialize};

macro_rules! keys {
    ($($variant:ident => $name:literal),* $(,)?) => {
        /// A keyboard key, identified by its physical (US-layout) position.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum Key {
            $(
                #[doc = concat!("The `", $name, "` key.")]
                $variant
            ),*
        }

        impl Key {
            /// Every key.
            pub const ALL: &'static [Key] = &[$(Key::$variant),*];

            /// Canonical name, as used by scripts (`input.key_down("Space")`).
            pub fn name(self) -> &'static str {
                match self {
                    $(Key::$variant => $name),*
                }
            }

            /// Parses a key name (case-insensitive). Accepts a few aliases
            /// such as `"Ctrl"`, `"Esc"`, `"Return"` and `"ArrowUp"`.
            pub fn from_name(name: &str) -> Option<Key> {
                let lower = name.to_ascii_lowercase();
                let alias = match lower.as_str() {
                    "ctrl" | "control" => "control",
                    "esc" => "escape",
                    "return" => "enter",
                    "arrowup" => "up",
                    "arrowdown" => "down",
                    "arrowleft" => "left",
                    "arrowright" => "right",
                    "del" => "delete",
                    "spacebar" | " " => "space",
                    other => other,
                };
                $(
                    if alias.eq_ignore_ascii_case($name) {
                        return Some(Key::$variant);
                    }
                )*
                None
            }
        }
    };
}

keys! {
    A => "A", B => "B", C => "C", D => "D", E => "E", F => "F", G => "G", H => "H",
    I => "I", J => "J", K => "K", L => "L", M => "M", N => "N", O => "O", P => "P",
    Q => "Q", R => "R", S => "S", T => "T", U => "U", V => "V", W => "W", X => "X",
    Y => "Y", Z => "Z",
    Digit0 => "0", Digit1 => "1", Digit2 => "2", Digit3 => "3", Digit4 => "4",
    Digit5 => "5", Digit6 => "6", Digit7 => "7", Digit8 => "8", Digit9 => "9",
    F1 => "F1", F2 => "F2", F3 => "F3", F4 => "F4", F5 => "F5", F6 => "F6",
    F7 => "F7", F8 => "F8", F9 => "F9", F10 => "F10", F11 => "F11", F12 => "F12",
    Space => "Space", Enter => "Enter", Escape => "Escape", Tab => "Tab",
    Backspace => "Backspace", Delete => "Delete", Insert => "Insert",
    Home => "Home", End => "End", PageUp => "PageUp", PageDown => "PageDown",
    Up => "Up", Down => "Down", Left => "Left", Right => "Right",
    Shift => "Shift", Control => "Control", Alt => "Alt", Super => "Super",
    Minus => "Minus", Equals => "Equals", Comma => "Comma", Period => "Period",
    Slash => "Slash", Backslash => "Backslash", Semicolon => "Semicolon",
    Quote => "Quote", LeftBracket => "LeftBracket", RightBracket => "RightBracket",
    Grave => "Grave",
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MouseButton {
    /// Primary button.
    Left,
    /// Secondary button.
    Right,
    /// Wheel button.
    Middle,
    /// Back side button.
    Back,
    /// Forward side button.
    Forward,
}

impl MouseButton {
    /// Every mouse button, in index order.
    pub const ALL: [MouseButton; 5] = [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::Back,
        MouseButton::Forward,
    ];

    /// Index used by scripts (`input.mouse_down(0)`): left=0, right=1,
    /// middle=2, back=3, forward=4.
    pub fn index(self) -> usize {
        match self {
            MouseButton::Left => 0,
            MouseButton::Right => 1,
            MouseButton::Middle => 2,
            MouseButton::Back => 3,
            MouseButton::Forward => 4,
        }
    }

    /// Inverse of [`MouseButton::index`].
    pub fn from_index(index: i64) -> Option<MouseButton> {
        usize::try_from(index)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }
}

macro_rules! named_enum {
    (
        $(#[$meta:meta])*
        $name:ident { $($variant:ident => $text:literal $(| $alias:literal)* : $doc:literal),* $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum $name {
            $(
                #[doc = $doc]
                $variant
            ),*
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),*];

            /// Canonical name used by scripts, RPC and `input.ron`.
            pub fn name(self) -> &'static str {
                match self {
                    $($name::$variant => $text),*
                }
            }

            /// Parses a name or alias (case-insensitive).
            pub fn from_name(name: &str) -> Option<$name> {
                $(
                    if name.eq_ignore_ascii_case($text) $(|| name.eq_ignore_ascii_case($alias))* {
                        return Some($name::$variant);
                    }
                )*
                None
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.name())
            }
        }
    };
}

named_enum! {
    /// A gamepad button, named by position (Xbox/PlayStation aliases are
    /// accepted: `A`/`Cross` = `South`, `B`/`Circle` = `East`, ...).
    GamepadButton {
        South => "South" | "A" | "Cross": "Bottom face button (Xbox A, PlayStation Cross).",
        East => "East" | "B" | "Circle": "Right face button (Xbox B, PlayStation Circle).",
        West => "West" | "X" | "Square": "Left face button (Xbox X, PlayStation Square).",
        North => "North" | "Y" | "Triangle": "Top face button (Xbox Y, PlayStation Triangle).",
        LeftBumper => "LeftBumper" | "LB" | "L1": "Left shoulder button.",
        RightBumper => "RightBumper" | "RB" | "R1": "Right shoulder button.",
        LeftTrigger => "LeftTrigger" | "LT" | "L2": "Left trigger, as a digital button (its analog value is an axis).",
        RightTrigger => "RightTrigger" | "RT" | "R2": "Right trigger, as a digital button (its analog value is an axis).",
        Select => "Select" | "Back" | "View" | "Share": "Left menu button.",
        Start => "Start" | "Menu" | "Options": "Right menu button.",
        Guide => "Guide" | "Home" | "Mode": "Vendor logo button.",
        LeftStick => "LeftStick" | "L3": "Left stick click.",
        RightStick => "RightStick" | "R3": "Right stick click.",
        DPadUp => "DPadUp": "D-pad up.",
        DPadDown => "DPadDown": "D-pad down.",
        DPadLeft => "DPadLeft": "D-pad left.",
        DPadRight => "DPadRight": "D-pad right.",
    }
}

named_enum! {
    /// A gamepad axis. Sticks report -1..1 with +X right and +Y **up**;
    /// triggers report 0..1.
    GamepadAxis {
        LeftX => "LeftX": "Left stick, horizontal.",
        LeftY => "LeftY": "Left stick, vertical (+1 = up).",
        RightX => "RightX": "Right stick, horizontal.",
        RightY => "RightY": "Right stick, vertical (+1 = up).",
        LeftTrigger => "LeftTrigger" | "LT" | "L2": "Left trigger (0..1).",
        RightTrigger => "RightTrigger" | "RT" | "R2": "Right trigger (0..1).",
    }
}

impl GamepadAxis {
    fn index(self) -> usize {
        match self {
            GamepadAxis::LeftX => 0,
            GamepadAxis::LeftY => 1,
            GamepadAxis::RightX => 2,
            GamepadAxis::RightY => 3,
            GamepadAxis::LeftTrigger => 4,
            GamepadAxis::RightTrigger => 5,
        }
    }

    /// The valid range of the axis: `(-1, 1)` for sticks, `(0, 1)` for
    /// triggers.
    pub fn range(self) -> (f32, f32) {
        match self {
            GamepadAxis::LeftTrigger | GamepadAxis::RightTrigger => (0.0, 1.0),
            _ => (-1.0, 1.0),
        }
    }
}

/// Most gamepads tracked at once; pad ids are `0..MAX_GAMEPADS`.
pub const MAX_GAMEPADS: u32 = 8;
/// Longest gamepad name kept.
pub const MAX_GAMEPAD_NAME: usize = 128;
/// Most bytes of typed text kept per frame (excess is dropped).
pub const MAX_TEXT_PER_FRAME: usize = 1024;
/// The character recorded in the text stream for Backspace.
pub const BACKSPACE: char = '\u{8}';

/// Errors from gamepad operations (simulated input over RPC, backends).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
    /// Every pad slot is in use.
    #[error("at most {MAX_GAMEPADS} gamepads can be connected")]
    TooManyGamepads,
    /// No gamepad is connected with this id.
    #[error("gamepad {0} is not connected")]
    NotConnected(u32),
    /// The axis value is NaN or infinite.
    #[error("axis value must be finite")]
    NonFinite,
}

/// One connected gamepad.
#[derive(Clone, Debug, Default, PartialEq)]
struct Pad {
    name: String,
    buttons: BTreeSet<GamepadButton>,
    axes: [f32; 6],
    /// Press serial of each button (see [`InputState::gamepad_button_press_serial`]).
    serials: BTreeMap<GamepadButton, u64>,
}

/// Edge events of one consumer rate (see the module docs).
#[derive(Clone, Debug, Default)]
struct Edges {
    keys_pressed: HashSet<Key>,
    keys_released: HashSet<Key>,
    mouse_pressed: [bool; 5],
    mouse_released: [bool; 5],
    pad_pressed: BTreeSet<(u32, GamepadButton)>,
    pad_released: BTreeSet<(u32, GamepadButton)>,
    pads_connected: BTreeSet<u32>,
    pads_disconnected: BTreeSet<u32>,
}

impl Edges {
    fn clear(&mut self) {
        self.keys_pressed.clear();
        self.keys_released.clear();
        self.mouse_pressed = [false; 5];
        self.mouse_released = [false; 5];
        self.pad_pressed.clear();
        self.pad_released.clear();
        self.pads_connected.clear();
        self.pads_disconnected.clear();
    }
}

/// Keyboard, mouse, gamepad and text input.
///
/// "Down" state persists while a key is held; "pressed"/"released" are edge
/// events, recorded in a per-frame and a per-fixed-step layer (see the
/// module docs).
#[derive(Clone, Debug, Default)]
pub struct InputState {
    down: HashSet<Key>,
    mouse_down: [bool; 5],
    mouse_position: Vec2,
    /// Whether `mouse_position` is a real cursor position. Until the first
    /// one arrives (and after the cursor left the view) a new position is
    /// taken as-is instead of counting the jump from a stale or default
    /// position as movement, which would kick mouse-look cameras.
    mouse_known: bool,
    mouse_delta: Vec2,
    scroll: Vec2,
    pads: BTreeMap<u32, Pad>,
    text: String,
    composition: String,
    composition_cursor: Option<usize>,
    frame: Edges,
    fixed: Edges,
    fixed_context: bool,
    /// Number of presses recorded so far (the serial of the latest one).
    presses: u64,
    /// Serial of the latest press of each key.
    key_serials: HashMap<Key, u64>,
    /// Serial of the latest press of each mouse button.
    mouse_serials: [u64; 5],
}

impl InputState {
    /// Empty input state.
    pub fn new() -> Self {
        Self::default()
    }

    fn edges(&self) -> &Edges {
        if self.fixed_context {
            &self.fixed
        } else {
            &self.frame
        }
    }

    fn both(&mut self, f: impl Fn(&mut Edges)) {
        f(&mut self.frame);
        f(&mut self.fixed);
    }

    /// Switches edge queries to the fixed-step layer (`true`, while the game
    /// loop runs fixed steps) or the frame layer (`false`).
    pub fn set_fixed_context(&mut self, fixed: bool) {
        self.fixed_context = fixed;
    }

    /// Are edge queries answered from the fixed-step layer?
    pub fn in_fixed_context(&self) -> bool {
        self.fixed_context
    }

    // ------------------------------------------------------------ keys

    /// Records a key press. Repeated presses of a held key are ignored.
    pub fn press_key(&mut self, key: Key) {
        if self.down.insert(key) {
            self.presses += 1;
            self.key_serials.insert(key, self.presses);
            self.both(|e| {
                e.keys_pressed.insert(key);
            });
        }
    }

    /// Records a key release.
    pub fn release_key(&mut self, key: Key) {
        if self.down.remove(&key) {
            self.both(|e| {
                e.keys_released.insert(key);
            });
        }
    }

    /// Is the key currently held?
    pub fn key_down(&self, key: Key) -> bool {
        self.down.contains(&key)
    }

    /// Was the key pressed this frame (or since the last fixed step, in the
    /// fixed context)?
    pub fn key_pressed(&self, key: Key) -> bool {
        self.edges().keys_pressed.contains(&key)
    }

    /// Was the key released this frame (or since the last fixed step)?
    pub fn key_released(&self, key: Key) -> bool {
        self.edges().keys_released.contains(&key)
    }

    /// Keys currently held, sorted.
    pub fn keys_down(&self) -> Vec<Key> {
        let mut keys: Vec<Key> = self.down.iter().copied().collect();
        keys.sort();
        keys
    }

    /// Keys pressed in the current edge layer, sorted.
    pub fn keys_pressed(&self) -> Vec<Key> {
        let mut keys: Vec<Key> = self.edges().keys_pressed.iter().copied().collect();
        keys.sort();
        keys
    }

    /// A number that changes with every press of the key (0 if it was never
    /// pressed). Unlike the edge layers it is never cleared, so code that
    /// remembers it can tell later whether a key held then was released and
    /// pressed again in between (input actions use it when re-baselining).
    pub fn key_press_serial(&self, key: Key) -> u64 {
        self.key_serials.get(&key).copied().unwrap_or(0)
    }

    /// `-1`, `0` or `1` depending on which of two keys is held.
    pub fn axis(&self, negative: Key, positive: Key) -> f32 {
        let mut v = 0.0;
        if self.key_down(negative) {
            v -= 1.0;
        }
        if self.key_down(positive) {
            v += 1.0;
        }
        v
    }

    // ------------------------------------------------------------ mouse

    /// Records a mouse button press.
    pub fn press_mouse(&mut self, button: MouseButton) {
        let i = button.index();
        if !self.mouse_down[i] {
            self.mouse_down[i] = true;
            self.presses += 1;
            self.mouse_serials[i] = self.presses;
            self.both(|e| e.mouse_pressed[i] = true);
        }
    }

    /// Records a mouse button release.
    pub fn release_mouse(&mut self, button: MouseButton) {
        let i = button.index();
        if self.mouse_down[i] {
            self.mouse_down[i] = false;
            self.both(|e| e.mouse_released[i] = true);
        }
    }

    /// Is the mouse button held?
    pub fn mouse_down(&self, button: MouseButton) -> bool {
        self.mouse_down[button.index()]
    }

    /// Was the mouse button pressed this frame (or since the last fixed step)?
    pub fn mouse_pressed(&self, button: MouseButton) -> bool {
        self.edges().mouse_pressed[button.index()]
    }

    /// Was the mouse button released this frame (or since the last fixed step)?
    pub fn mouse_released(&self, button: MouseButton) -> bool {
        self.edges().mouse_released[button.index()]
    }

    /// A number that changes with every press of the mouse button (see
    /// [`InputState::key_press_serial`]).
    pub fn mouse_press_serial(&self, button: MouseButton) -> u64 {
        self.mouse_serials[button.index()]
    }

    /// Sets the cursor position (pixels from the top-left of the view),
    /// accumulating the movement into [`InputState::mouse_delta`]. The first
    /// position (at startup, or after [`InputState::forget_mouse_position`])
    /// produces no movement. Non-finite positions are ignored.
    pub fn set_mouse_position(&mut self, position: Vec2) {
        if !position.is_finite() {
            return;
        }
        if self.mouse_known {
            self.mouse_delta += position - self.mouse_position;
        }
        self.mouse_position = position;
        self.mouse_known = true;
    }

    /// Sets the cursor position without producing movement (used while the
    /// cursor is locked, when motion comes from raw device deltas instead).
    pub fn set_mouse_position_only(&mut self, position: Vec2) {
        if position.is_finite() {
            self.mouse_position = position;
            self.mouse_known = true;
        }
    }

    /// The cursor left the view: its next position is taken without
    /// counting the jump from where it left as movement. The last position
    /// stays readable.
    pub fn forget_mouse_position(&mut self) {
        self.mouse_known = false;
    }

    /// Adds raw relative motion (e.g. from a locked cursor).
    pub fn add_mouse_motion(&mut self, delta: Vec2) {
        if delta.is_finite() {
            self.mouse_delta += delta;
        }
    }

    /// Adds scroll wheel movement (lines).
    pub fn add_scroll(&mut self, delta: Vec2) {
        if delta.is_finite() {
            self.scroll += delta;
        }
    }

    /// Cursor position in pixels.
    pub fn mouse_position(&self) -> Vec2 {
        self.mouse_position
    }

    /// Cursor movement since the last frame.
    pub fn mouse_delta(&self) -> Vec2 {
        self.mouse_delta
    }

    /// Scroll movement since the last frame.
    pub fn scroll(&self) -> Vec2 {
        self.scroll
    }

    // ------------------------------------------------------------ gamepads

    /// Registers a newly connected gamepad and returns its id: the lowest
    /// free id, which stays the same until the pad disconnects.
    pub fn connect_gamepad(&mut self, name: &str) -> Result<u32, InputError> {
        let id = (0..MAX_GAMEPADS)
            .find(|i| !self.pads.contains_key(i))
            .ok_or(InputError::TooManyGamepads)?;
        let mut name: String = name.chars().filter(|c| !c.is_control()).collect();
        if name.len() > MAX_GAMEPAD_NAME {
            let mut cut = MAX_GAMEPAD_NAME;
            while !name.is_char_boundary(cut) {
                cut -= 1;
            }
            name.truncate(cut);
        }
        self.pads.insert(
            id,
            Pad {
                name,
                ..Pad::default()
            },
        );
        self.both(|e| {
            // A pad that reuses the id of one that disconnected in the same
            // frame must not inherit that pad's button edges.
            e.pad_pressed.retain(|(pad, _)| *pad != id);
            e.pad_released.retain(|(pad, _)| *pad != id);
            e.pads_connected.insert(id);
        });
        Ok(id)
    }

    /// Removes a gamepad. Held buttons produce "released" edges and its axes
    /// return to rest, so nothing stays stuck down.
    pub fn disconnect_gamepad(&mut self, id: u32) -> Result<(), InputError> {
        let pad = self.pads.remove(&id).ok_or(InputError::NotConnected(id))?;
        for b in pad.buttons {
            self.both(|e| {
                e.pad_released.insert((id, b));
            });
        }
        self.both(|e| {
            e.pads_disconnected.insert(id);
        });
        Ok(())
    }

    /// Records a gamepad button press (repeats of a held button are ignored).
    pub fn press_gamepad_button(
        &mut self,
        id: u32,
        button: GamepadButton,
    ) -> Result<(), InputError> {
        let pad = self.pads.get_mut(&id).ok_or(InputError::NotConnected(id))?;
        if pad.buttons.insert(button) {
            self.presses += 1;
            pad.serials.insert(button, self.presses);
            self.both(|e| {
                e.pad_pressed.insert((id, button));
            });
        }
        Ok(())
    }

    /// Records a gamepad button release.
    pub fn release_gamepad_button(
        &mut self,
        id: u32,
        button: GamepadButton,
    ) -> Result<(), InputError> {
        let pad = self.pads.get_mut(&id).ok_or(InputError::NotConnected(id))?;
        if pad.buttons.remove(&button) {
            self.both(|e| {
                e.pad_released.insert((id, button));
            });
        }
        Ok(())
    }

    /// Sets an axis value, clamped to the axis' [range](GamepadAxis::range).
    pub fn set_gamepad_axis(
        &mut self,
        id: u32,
        axis: GamepadAxis,
        value: f32,
    ) -> Result<(), InputError> {
        if !value.is_finite() {
            return Err(InputError::NonFinite);
        }
        let pad = self.pads.get_mut(&id).ok_or(InputError::NotConnected(id))?;
        let (lo, hi) = axis.range();
        pad.axes[axis.index()] = value.clamp(lo, hi);
        Ok(())
    }

    /// Ids of the connected gamepads, ascending.
    pub fn gamepads(&self) -> Vec<u32> {
        self.pads.keys().copied().collect()
    }

    /// Ids of the connected gamepads, ascending, without allocating.
    pub fn gamepad_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.pads.keys().copied()
    }

    /// Is a gamepad connected with this id?
    pub fn gamepad_connected(&self, id: u32) -> bool {
        self.pads.contains_key(&id)
    }

    /// The device name of a connected gamepad.
    pub fn gamepad_name(&self, id: u32) -> Option<&str> {
        self.pads.get(&id).map(|p| p.name.as_str())
    }

    /// Did the pad connect this frame (or since the last fixed step)?
    pub fn gamepad_just_connected(&self, id: u32) -> bool {
        self.edges().pads_connected.contains(&id)
    }

    /// Did the pad disconnect this frame (or since the last fixed step)?
    pub fn gamepad_just_disconnected(&self, id: u32) -> bool {
        self.edges().pads_disconnected.contains(&id)
    }

    /// Is the button held on pad `id` (`false` for unknown pads)?
    pub fn gamepad_button_down(&self, id: u32, button: GamepadButton) -> bool {
        self.pads
            .get(&id)
            .is_some_and(|p| p.buttons.contains(&button))
    }

    /// Was the button pressed this frame (or since the last fixed step)?
    pub fn gamepad_button_pressed(&self, id: u32, button: GamepadButton) -> bool {
        self.edges().pad_pressed.contains(&(id, button))
    }

    /// Was the button released this frame (or since the last fixed step)?
    /// Also true for buttons that were held when their pad disconnected.
    pub fn gamepad_button_released(&self, id: u32, button: GamepadButton) -> bool {
        self.edges().pad_released.contains(&(id, button))
    }

    /// A number that changes with every press of the button on pad `id` (0
    /// for unknown pads and buttons never pressed; see
    /// [`InputState::key_press_serial`]).
    pub fn gamepad_button_press_serial(&self, id: u32, button: GamepadButton) -> u64 {
        self.pads
            .get(&id)
            .and_then(|p| p.serials.get(&button).copied())
            .unwrap_or(0)
    }

    /// Raw axis value of pad `id` (0 for unknown pads; no deadzone applied).
    pub fn gamepad_axis(&self, id: u32, axis: GamepadAxis) -> f32 {
        self.pads.get(&id).map_or(0.0, |p| p.axes[axis.index()])
    }

    /// Is the button held on any pad?
    pub fn any_gamepad_button_down(&self, button: GamepadButton) -> bool {
        self.pads.values().any(|p| p.buttons.contains(&button))
    }

    /// Was the button pressed on any pad in the current edge layer?
    pub fn any_gamepad_button_pressed(&self, button: GamepadButton) -> bool {
        self.edges().pad_pressed.iter().any(|(_, b)| *b == button)
    }

    /// Was the button released on any pad in the current edge layer?
    pub fn any_gamepad_button_released(&self, button: GamepadButton) -> bool {
        self.edges().pad_released.iter().any(|(_, b)| *b == button)
    }

    /// `(pad, button)` pairs pressed in the current edge layer, sorted.
    pub fn gamepad_buttons_pressed(&self) -> Vec<(u32, GamepadButton)> {
        self.edges().pad_pressed.iter().copied().collect()
    }

    // ------------------------------------------------------------ text

    /// Appends typed text (from the platform's text-input events or a
    /// simulated client). Control characters are dropped, except Backspace
    /// which is kept as [`BACKSPACE`] for [`apply_text_edits`]; `\r` and
    /// `\n` are dropped (read the Enter key instead). At most
    /// [`MAX_TEXT_PER_FRAME`] bytes are kept per frame.
    pub fn push_text(&mut self, text: &str) {
        for c in text.chars() {
            if c.is_control() && c != BACKSPACE {
                continue;
            }
            if self.text.len() + c.len_utf8() > MAX_TEXT_PER_FRAME {
                return;
            }
            self.text.push(c);
        }
    }

    /// Text typed this frame, without Backspace characters.
    pub fn text(&self) -> String {
        self.text.chars().filter(|c| *c != BACKSPACE).collect()
    }

    /// The raw typed-text stream of this frame, including [`BACKSPACE`].
    pub fn text_stream(&self) -> &str {
        &self.text
    }

    /// Sets the text being composed by an input method (IME preedit: the
    /// underlined syllables of a Chinese, Japanese or Korean word before it
    /// is committed) and the cursor's byte offset in it. Control characters
    /// are dropped and the text is capped at [`MAX_TEXT_PER_FRAME`] bytes;
    /// an out-of-range or mid-character cursor is dropped. An empty string
    /// ends the composition. Committed text arrives through
    /// [`InputState::push_text`] instead.
    pub fn set_composition(&mut self, text: &str, cursor: Option<usize>) {
        self.composition.clear();
        for c in text.chars().filter(|c| !c.is_control()) {
            if self.composition.len() + c.len_utf8() > MAX_TEXT_PER_FRAME {
                break;
            }
            self.composition.push(c);
        }
        self.composition_cursor = cursor.filter(|&i| self.composition.is_char_boundary(i));
    }

    /// The text being composed by an input method (`""` when none).
    /// Unlike typed text it persists across frames until the composition
    /// changes or ends.
    pub fn composition(&self) -> &str {
        &self.composition
    }

    /// The cursor's byte offset in [`InputState::composition`], if the
    /// input method reported one.
    pub fn composition_cursor(&self) -> Option<usize> {
        self.composition_cursor
    }

    // ------------------------------------------------------------ lifecycle

    /// A copy in which the given mouse buttons (and, with `keyboard`, every
    /// key and the typed text; with `scroll`, the wheel) are neither held nor
    /// pressed nor released in either edge layer. The game UI uses it to hide
    /// input it consumed (a click on a button, typing in a text field) from
    /// input actions.
    pub fn without(&self, mouse: &[MouseButton], keyboard: bool, scroll: bool) -> InputState {
        let mut out = self.clone();
        for b in mouse {
            let i = b.index();
            out.mouse_down[i] = false;
            out.both(|e| {
                e.mouse_pressed[i] = false;
                e.mouse_released[i] = false;
            });
        }
        if keyboard {
            out.down.clear();
            out.both(|e| {
                e.keys_pressed.clear();
                e.keys_released.clear();
            });
            out.text.clear();
            out.composition.clear();
            out.composition_cursor = None;
        }
        if scroll {
            out.scroll = Vec2::ZERO;
        }
        out
    }

    /// Clears the frame edge layer, mouse motion, scroll and typed text.
    /// Call once at the end of every frame.
    pub fn end_frame(&mut self) {
        self.frame.clear();
        self.mouse_delta = Vec2::ZERO;
        self.scroll = Vec2::ZERO;
        self.text.clear();
    }

    /// Clears the fixed-step edge layer. Call after every fixed step.
    pub fn end_fixed_step(&mut self) {
        self.fixed.clear();
    }

    /// Releases everything (e.g. when the window loses focus): keys, mouse
    /// buttons and gamepad buttons produce "released" edges, gamepad axes
    /// return to rest and an unfinished IME composition is dropped. Pads
    /// stay connected. The cursor position is forgotten too, so the first
    /// position after focus returns is not counted as a jump (see
    /// [`InputState::forget_mouse_position`]).
    pub fn reset(&mut self) {
        self.mouse_known = false;
        self.composition.clear();
        self.composition_cursor = None;
        let keys: Vec<Key> = self.down.iter().copied().collect();
        for k in keys {
            self.release_key(k);
        }
        for b in MouseButton::ALL {
            self.release_mouse(b);
        }
        let held: Vec<(u32, GamepadButton)> = self
            .pads
            .iter()
            .flat_map(|(id, p)| p.buttons.iter().map(move |b| (*id, *b)))
            .collect();
        for (id, b) in held {
            let _ = self.release_gamepad_button(id, b);
        }
        for pad in self.pads.values_mut() {
            pad.axes = [0.0; 6];
        }
    }
}

/// Applies a typed-text stream (as recorded by [`InputState::push_text`]) to
/// `current`: characters are appended, [`BACKSPACE`] removes the last
/// user-perceived character (an extended grapheme cluster: a family emoji
/// joined with zero-width joiners, a flag, or a letter with its combining
/// accents goes as a whole, as in every text editor). The result holds at
/// most `max_chars` characters (Unicode scalar values; further typing is
/// ignored).
pub fn apply_text_edits(current: &str, stream: &str, max_chars: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let mut out: String = current.chars().take(max_chars).collect();
    let mut count = out.chars().count();
    for c in stream.chars() {
        if c == BACKSPACE {
            if let Some((start, cluster)) = out.grapheme_indices(true).next_back() {
                count -= cluster.chars().count();
                out.truncate(start);
            }
        } else if count < max_chars {
            out.push(c);
            count += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_round_trip() {
        for &k in Key::ALL {
            assert_eq!(Key::from_name(k.name()), Some(k), "{k:?}");
            assert_eq!(Key::from_name(&k.name().to_lowercase()), Some(k));
        }
        assert_eq!(Key::from_name("ctrl"), Some(Key::Control));
        assert_eq!(Key::from_name("ESC"), Some(Key::Escape));
        assert_eq!(Key::from_name("ArrowLeft"), Some(Key::Left));
        assert_eq!(Key::from_name("7"), Some(Key::Digit7));
        assert_eq!(Key::from_name("nope"), None);
        assert_eq!(Key::from_name(""), None);
    }

    #[test]
    fn gamepad_names_round_trip() {
        for &b in GamepadButton::ALL {
            assert_eq!(GamepadButton::from_name(b.name()), Some(b));
            assert_eq!(GamepadButton::from_name(&b.name().to_uppercase()), Some(b));
        }
        for &a in GamepadAxis::ALL {
            assert_eq!(GamepadAxis::from_name(a.name()), Some(a));
        }
        assert_eq!(GamepadButton::from_name("a"), Some(GamepadButton::South));
        assert_eq!(
            GamepadButton::from_name("Cross"),
            Some(GamepadButton::South)
        );
        assert_eq!(
            GamepadButton::from_name("RB"),
            Some(GamepadButton::RightBumper)
        );
        assert_eq!(GamepadAxis::from_name("lt"), Some(GamepadAxis::LeftTrigger));
        assert_eq!(GamepadButton::from_name("Z"), None);
        assert_eq!(GamepadAxis::from_name(""), None);
    }

    #[test]
    fn press_release_edges() {
        let mut i = InputState::new();
        i.press_key(Key::W);
        assert!(i.key_down(Key::W) && i.key_pressed(Key::W));
        i.end_frame();
        assert!(i.key_down(Key::W) && !i.key_pressed(Key::W));
        i.press_key(Key::W); // key repeat
        assert!(!i.key_pressed(Key::W));
        i.release_key(Key::W);
        assert!(!i.key_down(Key::W) && i.key_released(Key::W));
        i.end_frame();
        assert!(!i.key_released(Key::W));
        i.release_key(Key::W);
        assert!(
            !i.key_released(Key::W),
            "releasing an unheld key is ignored"
        );
    }

    #[test]
    fn fixed_layer_sees_each_edge_exactly_once() {
        let mut i = InputState::new();
        i.press_key(Key::Space);
        // A frame without any fixed step: the frame layer consumes the edge,
        // the fixed layer keeps it for the next step.
        assert!(i.key_pressed(Key::Space));
        i.end_frame();
        i.set_fixed_context(true);
        assert!(i.key_pressed(Key::Space), "carried to the next fixed step");
        i.end_fixed_step();
        assert!(!i.key_pressed(Key::Space), "second step of the same frame");
        i.set_fixed_context(false);
        assert!(!i.key_pressed(Key::Space));

        // Tap between two steps: down and up before any step ran.
        i.press_mouse(MouseButton::Left);
        i.release_mouse(MouseButton::Left);
        i.end_frame();
        i.set_fixed_context(true);
        assert!(i.mouse_pressed(MouseButton::Left) && i.mouse_released(MouseButton::Left));
        assert!(!i.mouse_down(MouseButton::Left));
        i.end_fixed_step();
        assert!(!i.mouse_pressed(MouseButton::Left));
    }

    #[test]
    fn press_serials_change_with_every_press() {
        let mut s = InputState::new();
        assert_eq!(s.key_press_serial(Key::A), 0);
        s.press_key(Key::A);
        let first = s.key_press_serial(Key::A);
        s.press_key(Key::A); // a repeat of a held key is no press
        assert_eq!(s.key_press_serial(Key::A), first);
        s.end_frame();
        s.end_fixed_step();
        assert_eq!(s.key_press_serial(Key::A), first, "never cleared");
        s.release_key(Key::A);
        s.press_key(Key::A);
        assert!(s.key_press_serial(Key::A) > first);
        s.press_mouse(MouseButton::Right);
        assert!(s.mouse_press_serial(MouseButton::Right) > s.key_press_serial(Key::A));
        let pad = s.connect_gamepad("p").unwrap();
        assert_eq!(s.gamepad_button_press_serial(pad, GamepadButton::South), 0);
        s.press_gamepad_button(pad, GamepadButton::South).unwrap();
        assert!(s.gamepad_button_press_serial(pad, GamepadButton::South) > 0);
        assert_eq!(s.gamepad_button_press_serial(5, GamepadButton::South), 0);
    }

    #[test]
    fn axis_combines_keys() {
        let mut i = InputState::new();
        assert_eq!(i.axis(Key::A, Key::D), 0.0);
        i.press_key(Key::D);
        assert_eq!(i.axis(Key::A, Key::D), 1.0);
        i.press_key(Key::A);
        assert_eq!(i.axis(Key::A, Key::D), 0.0);
        i.release_key(Key::D);
        assert_eq!(i.axis(Key::A, Key::D), -1.0);
    }

    #[test]
    fn first_cursor_position_is_not_movement() {
        let mut i = InputState::new();
        i.set_mouse_position(Vec2::new(800.0, 450.0));
        assert_eq!(i.mouse_delta(), Vec2::ZERO, "entering the window");
        assert_eq!(i.mouse_position(), Vec2::new(800.0, 450.0));
        i.set_mouse_position(Vec2::new(805.0, 450.0));
        assert_eq!(i.mouse_delta(), Vec2::new(5.0, 0.0));
        i.end_frame();
        i.forget_mouse_position();
        assert_eq!(i.mouse_position(), Vec2::new(805.0, 450.0), "kept");
        i.set_mouse_position(Vec2::new(10.0, 10.0));
        assert_eq!(i.mouse_delta(), Vec2::ZERO, "re-entering elsewhere");
        // A position seen while locked also counts as known.
        let mut j = InputState::new();
        j.set_mouse_position_only(Vec2::new(5.0, 5.0));
        j.set_mouse_position(Vec2::new(6.0, 5.0));
        assert_eq!(j.mouse_delta(), Vec2::new(1.0, 0.0));
        // Raw motion is unaffected.
        j.forget_mouse_position();
        j.add_mouse_motion(Vec2::new(2.0, 0.0));
        assert_eq!(j.mouse_delta(), Vec2::new(3.0, 0.0));
    }

    #[test]
    fn mouse_state() {
        let mut i = InputState::new();
        i.set_mouse_position(Vec2::new(10.0, 10.0));
        i.end_frame();
        i.set_mouse_position(Vec2::new(15.0, 12.0));
        i.add_mouse_motion(Vec2::new(1.0, 0.0));
        assert_eq!(i.mouse_delta(), Vec2::new(6.0, 2.0));
        i.add_scroll(Vec2::new(0.0, 1.0));
        i.add_scroll(Vec2::new(f32::NAN, 1.0));
        assert_eq!(i.scroll(), Vec2::new(0.0, 1.0), "non-finite scroll ignored");
        i.set_mouse_position_only(Vec2::new(100.0, 100.0));
        assert_eq!(
            i.mouse_delta(),
            Vec2::new(6.0, 2.0),
            "no delta from absolute-only updates"
        );
        i.set_mouse_position_only(Vec2::new(15.0, 12.0));
        i.set_mouse_position(Vec2::new(f32::INFINITY, 0.0));
        assert_eq!(i.mouse_position(), Vec2::new(15.0, 12.0));
        i.press_mouse(MouseButton::Right);
        assert!(i.mouse_down(MouseButton::Right) && i.mouse_pressed(MouseButton::Right));
        i.end_frame();
        assert_eq!(i.mouse_delta(), Vec2::ZERO);
        assert_eq!(i.scroll(), Vec2::ZERO);
        assert_eq!(i.mouse_position(), Vec2::new(15.0, 12.0));
        assert!(!i.mouse_pressed(MouseButton::Right));
        i.release_mouse(MouseButton::Right);
        assert!(i.mouse_released(MouseButton::Right));
    }

    #[test]
    fn mouse_button_indices() {
        for idx in 0..5 {
            assert_eq!(MouseButton::from_index(idx).unwrap().index() as i64, idx);
        }
        assert!(MouseButton::from_index(5).is_none());
        assert!(MouseButton::from_index(-1).is_none());
    }

    #[test]
    fn gamepad_ids_are_stable_and_reused() {
        let mut i = InputState::new();
        assert_eq!(i.connect_gamepad("Pad A").unwrap(), 0);
        assert_eq!(i.connect_gamepad("Pad B").unwrap(), 1);
        assert!(i.gamepad_just_connected(1));
        i.disconnect_gamepad(0).unwrap();
        assert!(i.gamepad_just_disconnected(0));
        assert_eq!(i.gamepads(), vec![1], "pad 1 keeps its id");
        assert_eq!(i.connect_gamepad("Pad C").unwrap(), 0, "lowest free id");
        assert_eq!(i.gamepad_name(0), Some("Pad C"));
        assert_eq!(i.disconnect_gamepad(5), Err(InputError::NotConnected(5)));
        for _ in 2..MAX_GAMEPADS {
            i.connect_gamepad("more").unwrap();
        }
        assert_eq!(
            i.connect_gamepad("one too many"),
            Err(InputError::TooManyGamepads)
        );
        let long = i.connect_gamepad("x");
        assert!(long.is_err());
        let mut j = InputState::new();
        let id = j
            .connect_gamepad(&format!("evil\n{}", "é".repeat(500)))
            .unwrap();
        let name = j.gamepad_name(id).unwrap();
        assert!(name.len() <= MAX_GAMEPAD_NAME && !name.contains('\n'));
    }

    #[test]
    fn two_pads_are_independent() {
        let mut i = InputState::new();
        let a = i.connect_gamepad("A").unwrap();
        let b = i.connect_gamepad("B").unwrap();
        i.press_gamepad_button(a, GamepadButton::South).unwrap();
        i.set_gamepad_axis(b, GamepadAxis::LeftX, -0.5).unwrap();
        assert!(i.gamepad_button_down(a, GamepadButton::South));
        assert!(i.gamepad_button_pressed(a, GamepadButton::South));
        assert!(!i.gamepad_button_down(b, GamepadButton::South));
        assert!(!i.gamepad_button_pressed(b, GamepadButton::South));
        assert_eq!(i.gamepad_axis(a, GamepadAxis::LeftX), 0.0);
        assert_eq!(i.gamepad_axis(b, GamepadAxis::LeftX), -0.5);
        assert!(i.any_gamepad_button_down(GamepadButton::South));
        assert_eq!(i.gamepad_buttons_pressed(), vec![(a, GamepadButton::South)]);
        // Clamping and validation.
        i.set_gamepad_axis(a, GamepadAxis::RightTrigger, -3.0)
            .unwrap();
        assert_eq!(i.gamepad_axis(a, GamepadAxis::RightTrigger), 0.0);
        i.set_gamepad_axis(a, GamepadAxis::RightY, 7.0).unwrap();
        assert_eq!(i.gamepad_axis(a, GamepadAxis::RightY), 1.0);
        assert_eq!(
            i.set_gamepad_axis(a, GamepadAxis::LeftX, f32::NAN),
            Err(InputError::NonFinite)
        );
        assert_eq!(
            i.press_gamepad_button(7, GamepadButton::North),
            Err(InputError::NotConnected(7))
        );
        assert_eq!(i.gamepad_axis(7, GamepadAxis::LeftX), 0.0);
    }

    #[test]
    fn disconnect_while_held_releases() {
        let mut i = InputState::new();
        let pad = i.connect_gamepad("A").unwrap();
        i.press_gamepad_button(pad, GamepadButton::RightBumper)
            .unwrap();
        i.set_gamepad_axis(pad, GamepadAxis::LeftY, 1.0).unwrap();
        i.end_frame();
        i.end_fixed_step();
        i.disconnect_gamepad(pad).unwrap();
        assert!(!i.gamepad_button_down(pad, GamepadButton::RightBumper));
        assert!(i.gamepad_button_released(pad, GamepadButton::RightBumper));
        assert_eq!(i.gamepad_axis(pad, GamepadAxis::LeftY), 0.0);
        i.set_fixed_context(true);
        assert!(
            i.gamepad_button_released(pad, GamepadButton::RightBumper),
            "fixed steps see the release too"
        );
    }

    #[test]
    fn reset_releases_everything() {
        let mut i = InputState::new();
        let pad = i.connect_gamepad("A").unwrap();
        i.press_key(Key::A);
        i.press_mouse(MouseButton::Left);
        i.press_gamepad_button(pad, GamepadButton::Start).unwrap();
        i.set_gamepad_axis(pad, GamepadAxis::RightX, 0.8).unwrap();
        i.end_frame();
        i.reset();
        assert!(i.keys_down().is_empty());
        assert!(i.key_released(Key::A));
        assert!(!i.mouse_down(MouseButton::Left));
        assert!(i.mouse_released(MouseButton::Left));
        assert!(!i.gamepad_button_down(pad, GamepadButton::Start));
        assert!(i.gamepad_button_released(pad, GamepadButton::Start));
        assert_eq!(i.gamepad_axis(pad, GamepadAxis::RightX), 0.0);
        assert!(i.gamepad_connected(pad), "focus loss keeps pads connected");
    }

    #[test]
    fn reset_then_new_position_is_not_movement() {
        let mut i = InputState::new();
        i.set_mouse_position(Vec2::new(100.0, 100.0));
        i.end_frame();
        i.reset();
        i.set_mouse_position(Vec2::new(700.0, 20.0));
        assert_eq!(i.mouse_delta(), Vec2::ZERO, "regaining focus elsewhere");
        i.set_mouse_position(Vec2::new(702.0, 20.0));
        assert_eq!(i.mouse_delta(), Vec2::new(2.0, 0.0));
    }

    #[test]
    fn without_hides_consumed_input() {
        let mut i = InputState::new();
        i.press_mouse(MouseButton::Left);
        i.press_mouse(MouseButton::Right);
        i.press_key(Key::A);
        i.push_text("a");
        i.add_scroll(Vec2::Y);
        let v = i.without(&[MouseButton::Left], true, true);
        assert!(!v.mouse_down(MouseButton::Left) && !v.mouse_pressed(MouseButton::Left));
        assert!(v.mouse_down(MouseButton::Right) && v.mouse_pressed(MouseButton::Right));
        assert!(!v.key_down(Key::A) && !v.key_pressed(Key::A));
        assert_eq!((v.text(), v.scroll()), (String::new(), Vec2::ZERO));
        let mut f = v.clone();
        f.set_fixed_context(true);
        assert!(!f.mouse_pressed(MouseButton::Left));
        // The original is untouched.
        assert!(i.mouse_down(MouseButton::Left) && i.key_down(Key::A));
        let same = i.without(&[], false, false);
        assert!(same.mouse_pressed(MouseButton::Left) && same.key_pressed(Key::A));
    }

    #[test]
    fn backspace_removes_whole_graphemes() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        assert_eq!(apply_text_edits(&format!("a{family}"), "\u{8}", 64), "a");
        // A decomposed "é" (e + combining acute) goes as one character.
        assert_eq!(apply_text_edits("Jose\u{301}", "\u{8}", 64), "Jos");
        // A flag (two regional indicators).
        assert_eq!(apply_text_edits("x\u{1F1EB}\u{1F1F7}", "\u{8}", 64), "x");
        assert_eq!(apply_text_edits("ab", "\u{8}\u{8}\u{8}c", 64), "c");
        // The character cap still counts scalar values after deletions.
        assert_eq!(apply_text_edits("ab", "\u{8}cd", 3), "acd");
    }

    #[test]
    fn reconnected_pad_does_not_inherit_edges() {
        let mut i = InputState::new();
        let pad = i.connect_gamepad("old").unwrap();
        i.end_frame();
        i.end_fixed_step();
        i.press_gamepad_button(pad, GamepadButton::South).unwrap();
        // Unplugged and replaced within one frame: the new pad gets id 0.
        i.disconnect_gamepad(pad).unwrap();
        let new = i.connect_gamepad("new").unwrap();
        assert_eq!(new, pad);
        assert!(!i.gamepad_button_pressed(new, GamepadButton::South));
        assert!(!i.gamepad_button_released(new, GamepadButton::South));
        assert!(!i.any_gamepad_button_pressed(GamepadButton::South));
        assert!(i.gamepad_just_connected(new) && i.gamepad_just_disconnected(new));
        i.set_fixed_context(true);
        assert!(!i.gamepad_button_pressed(new, GamepadButton::South));
    }

    #[test]
    fn ime_composition() {
        let mut i = InputState::new();
        assert_eq!(i.composition(), "");
        i.set_composition("にほ\n", Some(3));
        assert_eq!(i.composition(), "にほ");
        assert_eq!(i.composition_cursor(), Some(3));
        i.end_frame();
        assert_eq!(i.composition(), "にほ", "persists across frames");
        i.set_composition("にほ", Some(1));
        assert_eq!(i.composition_cursor(), None, "mid-character cursor");
        i.set_composition(&"x".repeat(5000), Some(4999));
        assert_eq!(i.composition().len(), MAX_TEXT_PER_FRAME);
        assert_eq!(i.composition_cursor(), None);
        assert_eq!(i.without(&[], true, false).composition(), "");
        i.reset();
        assert_eq!(i.composition(), "");
    }

    #[test]
    fn typed_text() {
        let mut i = InputState::new();
        i.push_text("hé");
        i.push_text("\u{8}\r\n\u{1b}y");
        assert_eq!(i.text(), "héy");
        assert_eq!(i.text_stream(), "hé\u{8}y");
        assert_eq!(apply_text_edits("ab", i.text_stream(), 16), "abhy");
        assert_eq!(apply_text_edits("", "\u{8}\u{8}x", 16), "x");
        assert_eq!(apply_text_edits("abc", "def", 4), "abcd");
        assert_eq!(apply_text_edits("toolong", "", 3), "too");
        i.push_text(&"x".repeat(5000));
        assert!(i.text_stream().len() <= MAX_TEXT_PER_FRAME);
        i.end_frame();
        assert_eq!(i.text(), "");
    }
}
