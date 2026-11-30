//! Platform-independent input state.
//!
//! The runtime translates window events into [`InputState`] calls; scripts,
//! the editor and tests read from it. Simulated input (for example from the
//! AI control server) goes through exactly the same API.

use std::collections::HashSet;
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
        Some(match index {
            0 => MouseButton::Left,
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            3 => MouseButton::Back,
            4 => MouseButton::Forward,
            _ => return None,
        })
    }
}

/// Keyboard and mouse state for the current frame.
///
/// "Down" state persists while a key is held; "pressed"/"released" are edge
/// events valid for exactly one frame and cleared by [`InputState::end_frame`].
#[derive(Clone, Debug, Default)]
pub struct InputState {
    down: HashSet<Key>,
    pressed: HashSet<Key>,
    released: HashSet<Key>,
    mouse_down: [bool; 5],
    mouse_pressed: [bool; 5],
    mouse_released: [bool; 5],
    mouse_position: Vec2,
    mouse_delta: Vec2,
    scroll: Vec2,
}

impl InputState {
    /// Empty input state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a key press. Repeated presses of a held key are ignored.
    pub fn press_key(&mut self, key: Key) {
        if self.down.insert(key) {
            self.pressed.insert(key);
        }
    }

    /// Records a key release.
    pub fn release_key(&mut self, key: Key) {
        if self.down.remove(&key) {
            self.released.insert(key);
        }
    }

    /// Is the key currently held?
    pub fn key_down(&self, key: Key) -> bool {
        self.down.contains(&key)
    }

    /// Was the key pressed this frame?
    pub fn key_pressed(&self, key: Key) -> bool {
        self.pressed.contains(&key)
    }

    /// Was the key released this frame?
    pub fn key_released(&self, key: Key) -> bool {
        self.released.contains(&key)
    }

    /// Keys currently held, sorted.
    pub fn keys_down(&self) -> Vec<Key> {
        let mut keys: Vec<Key> = self.down.iter().copied().collect();
        keys.sort();
        keys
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

    /// Records a mouse button press.
    pub fn press_mouse(&mut self, button: MouseButton) {
        let i = button.index();
        if !self.mouse_down[i] {
            self.mouse_down[i] = true;
            self.mouse_pressed[i] = true;
        }
    }

    /// Records a mouse button release.
    pub fn release_mouse(&mut self, button: MouseButton) {
        let i = button.index();
        if self.mouse_down[i] {
            self.mouse_down[i] = false;
            self.mouse_released[i] = true;
        }
    }

    /// Is the mouse button held?
    pub fn mouse_down(&self, button: MouseButton) -> bool {
        self.mouse_down[button.index()]
    }

    /// Was the mouse button pressed this frame?
    pub fn mouse_pressed(&self, button: MouseButton) -> bool {
        self.mouse_pressed[button.index()]
    }

    /// Was the mouse button released this frame?
    pub fn mouse_released(&self, button: MouseButton) -> bool {
        self.mouse_released[button.index()]
    }

    /// Sets the cursor position (pixels from the top-left of the view),
    /// accumulating the movement into [`InputState::mouse_delta`].
    pub fn set_mouse_position(&mut self, position: Vec2) {
        self.mouse_delta += position - self.mouse_position;
        self.mouse_position = position;
    }

    /// Sets the cursor position without producing movement (used while the
    /// cursor is locked, when motion comes from raw device deltas instead).
    pub fn set_mouse_position_only(&mut self, position: Vec2) {
        self.mouse_position = position;
    }

    /// Adds raw relative motion (e.g. from a locked cursor).
    pub fn add_mouse_motion(&mut self, delta: Vec2) {
        self.mouse_delta += delta;
    }

    /// Adds scroll wheel movement (lines).
    pub fn add_scroll(&mut self, delta: Vec2) {
        self.scroll += delta;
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

    /// Clears per-frame edge state. Call once at the end of every frame.
    pub fn end_frame(&mut self) {
        self.pressed.clear();
        self.released.clear();
        self.mouse_pressed = [false; 5];
        self.mouse_released = [false; 5];
        self.mouse_delta = Vec2::ZERO;
        self.scroll = Vec2::ZERO;
    }

    /// Releases everything (e.g. when the window loses focus).
    pub fn reset(&mut self) {
        let keys: Vec<Key> = self.down.iter().copied().collect();
        for k in keys {
            self.release_key(k);
        }
        for b in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Back,
            MouseButton::Forward,
        ] {
            self.release_mouse(b);
        }
    }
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
    fn mouse_state() {
        let mut i = InputState::new();
        i.set_mouse_position(Vec2::new(10.0, 10.0));
        i.end_frame();
        i.set_mouse_position(Vec2::new(15.0, 12.0));
        i.add_mouse_motion(Vec2::new(1.0, 0.0));
        assert_eq!(i.mouse_delta(), Vec2::new(6.0, 2.0));
        i.add_scroll(Vec2::new(0.0, 1.0));
        i.set_mouse_position_only(Vec2::new(100.0, 100.0));
        assert_eq!(
            i.mouse_delta(),
            Vec2::new(6.0, 2.0),
            "no delta from absolute-only updates"
        );
        i.set_mouse_position_only(Vec2::new(15.0, 12.0));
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
    fn reset_releases_everything() {
        let mut i = InputState::new();
        i.press_key(Key::A);
        i.press_mouse(MouseButton::Left);
        i.reset();
        assert!(i.keys_down().is_empty());
        assert!(i.key_released(Key::A));
        assert!(!i.mouse_down(MouseButton::Left));
    }
}
