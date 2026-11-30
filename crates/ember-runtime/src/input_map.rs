//! Translation of `winit` input events into [`ember_core::input`] types.

use ember_core::input::{Key, MouseButton};
use winit::keyboard::KeyCode;

/// Maps a physical winit key to an engine [`Key`]. Left/right modifier keys
/// both map to the same logical key (`Shift`, `Control`, `Alt`, `Super`).
pub fn map_key(code: KeyCode) -> Option<Key> {
    use KeyCode as K;
    Some(match code {
        K::KeyA => Key::A,
        K::KeyB => Key::B,
        K::KeyC => Key::C,
        K::KeyD => Key::D,
        K::KeyE => Key::E,
        K::KeyF => Key::F,
        K::KeyG => Key::G,
        K::KeyH => Key::H,
        K::KeyI => Key::I,
        K::KeyJ => Key::J,
        K::KeyK => Key::K,
        K::KeyL => Key::L,
        K::KeyM => Key::M,
        K::KeyN => Key::N,
        K::KeyO => Key::O,
        K::KeyP => Key::P,
        K::KeyQ => Key::Q,
        K::KeyR => Key::R,
        K::KeyS => Key::S,
        K::KeyT => Key::T,
        K::KeyU => Key::U,
        K::KeyV => Key::V,
        K::KeyW => Key::W,
        K::KeyX => Key::X,
        K::KeyY => Key::Y,
        K::KeyZ => Key::Z,
        K::Digit0 | K::Numpad0 => Key::Digit0,
        K::Digit1 | K::Numpad1 => Key::Digit1,
        K::Digit2 | K::Numpad2 => Key::Digit2,
        K::Digit3 | K::Numpad3 => Key::Digit3,
        K::Digit4 | K::Numpad4 => Key::Digit4,
        K::Digit5 | K::Numpad5 => Key::Digit5,
        K::Digit6 | K::Numpad6 => Key::Digit6,
        K::Digit7 | K::Numpad7 => Key::Digit7,
        K::Digit8 | K::Numpad8 => Key::Digit8,
        K::Digit9 | K::Numpad9 => Key::Digit9,
        K::F1 => Key::F1,
        K::F2 => Key::F2,
        K::F3 => Key::F3,
        K::F4 => Key::F4,
        K::F5 => Key::F5,
        K::F6 => Key::F6,
        K::F7 => Key::F7,
        K::F8 => Key::F8,
        K::F9 => Key::F9,
        K::F10 => Key::F10,
        K::F11 => Key::F11,
        K::F12 => Key::F12,
        K::Space => Key::Space,
        K::Enter | K::NumpadEnter => Key::Enter,
        K::Escape => Key::Escape,
        K::Tab => Key::Tab,
        K::Backspace => Key::Backspace,
        K::Delete => Key::Delete,
        K::Insert => Key::Insert,
        K::Home => Key::Home,
        K::End => Key::End,
        K::PageUp => Key::PageUp,
        K::PageDown => Key::PageDown,
        K::ArrowUp => Key::Up,
        K::ArrowDown => Key::Down,
        K::ArrowLeft => Key::Left,
        K::ArrowRight => Key::Right,
        K::ShiftLeft | K::ShiftRight => Key::Shift,
        K::ControlLeft | K::ControlRight => Key::Control,
        K::AltLeft | K::AltRight => Key::Alt,
        K::SuperLeft | K::SuperRight => Key::Super,
        K::Minus | K::NumpadSubtract => Key::Minus,
        K::Equal => Key::Equals,
        K::Comma => Key::Comma,
        K::Period | K::NumpadDecimal => Key::Period,
        K::Slash | K::NumpadDivide => Key::Slash,
        K::Backslash => Key::Backslash,
        K::Semicolon => Key::Semicolon,
        K::Quote => Key::Quote,
        K::BracketLeft => Key::LeftBracket,
        K::BracketRight => Key::RightBracket,
        K::Backquote => Key::Grave,
        _ => return None,
    })
}

/// Maps a winit mouse button to an engine [`MouseButton`].
pub fn map_mouse_button(button: winit::event::MouseButton) -> Option<MouseButton> {
    use winit::event::MouseButton as M;
    Some(match button {
        M::Left => MouseButton::Left,
        M::Right => MouseButton::Right,
        M::Middle => MouseButton::Middle,
        M::Back => MouseButton::Back,
        M::Forward => MouseButton::Forward,
        M::Other(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_keys() {
        assert_eq!(map_key(KeyCode::KeyW), Some(Key::W));
        assert_eq!(map_key(KeyCode::Space), Some(Key::Space));
        assert_eq!(map_key(KeyCode::ShiftRight), Some(Key::Shift));
        assert_eq!(map_key(KeyCode::Numpad5), Some(Key::Digit5));
        assert_eq!(map_key(KeyCode::ArrowLeft), Some(Key::Left));
        assert_eq!(map_key(KeyCode::F24), None);
    }

    #[test]
    fn every_engine_key_is_reachable() {
        use std::collections::HashSet;
        let all_codes = [
            KeyCode::KeyA,
            KeyCode::KeyB,
            KeyCode::KeyC,
            KeyCode::KeyD,
            KeyCode::KeyE,
            KeyCode::KeyF,
            KeyCode::KeyG,
            KeyCode::KeyH,
            KeyCode::KeyI,
            KeyCode::KeyJ,
            KeyCode::KeyK,
            KeyCode::KeyL,
            KeyCode::KeyM,
            KeyCode::KeyN,
            KeyCode::KeyO,
            KeyCode::KeyP,
            KeyCode::KeyQ,
            KeyCode::KeyR,
            KeyCode::KeyS,
            KeyCode::KeyT,
            KeyCode::KeyU,
            KeyCode::KeyV,
            KeyCode::KeyW,
            KeyCode::KeyX,
            KeyCode::KeyY,
            KeyCode::KeyZ,
            KeyCode::Digit0,
            KeyCode::Digit1,
            KeyCode::Digit2,
            KeyCode::Digit3,
            KeyCode::Digit4,
            KeyCode::Digit5,
            KeyCode::Digit6,
            KeyCode::Digit7,
            KeyCode::Digit8,
            KeyCode::Digit9,
            KeyCode::F1,
            KeyCode::F2,
            KeyCode::F3,
            KeyCode::F4,
            KeyCode::F5,
            KeyCode::F6,
            KeyCode::F7,
            KeyCode::F8,
            KeyCode::F9,
            KeyCode::F10,
            KeyCode::F11,
            KeyCode::F12,
            KeyCode::Space,
            KeyCode::Enter,
            KeyCode::Escape,
            KeyCode::Tab,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Insert,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::ArrowUp,
            KeyCode::ArrowDown,
            KeyCode::ArrowLeft,
            KeyCode::ArrowRight,
            KeyCode::ShiftLeft,
            KeyCode::ControlLeft,
            KeyCode::AltLeft,
            KeyCode::SuperLeft,
            KeyCode::Minus,
            KeyCode::Equal,
            KeyCode::Comma,
            KeyCode::Period,
            KeyCode::Slash,
            KeyCode::Backslash,
            KeyCode::Semicolon,
            KeyCode::Quote,
            KeyCode::BracketLeft,
            KeyCode::BracketRight,
            KeyCode::Backquote,
        ];
        let mapped: HashSet<Key> = all_codes.iter().filter_map(|c| map_key(*c)).collect();
        for k in Key::ALL {
            assert!(mapped.contains(k), "{k:?} has no winit key");
        }
    }

    #[test]
    fn maps_mouse_buttons() {
        assert_eq!(
            map_mouse_button(winit::event::MouseButton::Left),
            Some(MouseButton::Left)
        );
        assert_eq!(map_mouse_button(winit::event::MouseButton::Other(9)), None);
    }
}
