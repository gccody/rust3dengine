//! Human-readable names for bindings, per controller family.
//!
//! A controls menu must show "Press A" on an Xbox pad, "Press Cross" on a
//! PlayStation pad and "Press B" on a Nintendo pad for the *same* engine
//! button (`South`), and "W/A/S/D" rather than `keys:W,S,A,D`. Engine
//! buttons are named by position, so the label depends on the family of the
//! pad the player holds, which [`ControllerFamily::from_device_name`]
//! guesses from the device name the platform reports. Labels are plain text
//! a game can show directly or map to its own glyph images.

use std::fmt;

use crate::actions::{AxisHalf, Binding, Stick};
use crate::input::{GamepadAxis, GamepadButton, Key, MouseButton};

/// A family of gamepads that share button names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ControllerFamily {
    /// Xbox and XInput pads (A, B, X, Y, LB, RB, ...).
    Xbox,
    /// PlayStation pads (Cross, Circle, Square, Triangle, L1, R1, ...).
    PlayStation,
    /// Nintendo pads (B, A, Y, X with the A/B and X/Y positions swapped
    /// relative to Xbox; L, R, ZL, ZR).
    Nintendo,
    /// Anything else: positional names (South, East, ...).
    #[default]
    Generic,
}

impl ControllerFamily {
    /// Every family.
    pub const ALL: [ControllerFamily; 4] = [
        ControllerFamily::Xbox,
        ControllerFamily::PlayStation,
        ControllerFamily::Nintendo,
        ControllerFamily::Generic,
    ];

    /// Name used by scripts.
    pub fn name(self) -> &'static str {
        match self {
            ControllerFamily::Xbox => "xbox",
            ControllerFamily::PlayStation => "playstation",
            ControllerFamily::Nintendo => "nintendo",
            ControllerFamily::Generic => "generic",
        }
    }

    /// Parses a script name (case-insensitive).
    pub fn from_name(name: &str) -> Option<ControllerFamily> {
        Self::ALL
            .into_iter()
            .find(|f| f.name().eq_ignore_ascii_case(name.trim()))
    }

    /// Guesses the family from a device name as reported by the platform
    /// (`"Xbox Wireless Controller"`, `"DualSense Wireless Controller"`,
    /// `"Sony Interactive Entertainment Wireless Controller"`, `"Pro
    /// Controller"`, ...). Unknown devices are [`ControllerFamily::Generic`].
    pub fn from_device_name(device: &str) -> ControllerFamily {
        let n = device.to_ascii_lowercase();
        let any = |words: &[&str]| words.iter().any(|w| n.contains(w));
        if any(&["xbox", "xinput", "microsoft", "x-box"]) {
            ControllerFamily::Xbox
        } else if any(&[
            "playstation",
            "dualshock",
            "dualsense",
            "sony",
            "ps3",
            "ps4",
            "ps5",
        ]) {
            ControllerFamily::PlayStation
        } else if any(&["nintendo", "switch", "joy-con", "joycon", "pro controller"]) {
            ControllerFamily::Nintendo
        } else if n == "wireless controller" {
            // The name a DualShock 4 reports on most platforms.
            ControllerFamily::PlayStation
        } else {
            ControllerFamily::Generic
        }
    }
}

impl fmt::Display for ControllerFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The label of a keyboard key (`"Space"`, `"Left Bracket"`, `"Page Up"`).
pub fn key_label(key: Key) -> &'static str {
    match key {
        Key::PageUp => "Page Up",
        Key::PageDown => "Page Down",
        Key::LeftBracket => "Left Bracket",
        Key::RightBracket => "Right Bracket",
        Key::Escape => "Esc",
        Key::Control => "Ctrl",
        Key::Grave => "`",
        Key::Minus => "-",
        Key::Equals => "=",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Slash => "/",
        Key::Backslash => "\\",
        Key::Semicolon => ";",
        Key::Quote => "'",
        other => other.name(),
    }
}

/// The label of a mouse button.
pub fn mouse_label(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "Left Mouse",
        MouseButton::Right => "Right Mouse",
        MouseButton::Middle => "Middle Mouse",
        MouseButton::Back => "Mouse Back",
        MouseButton::Forward => "Mouse Forward",
    }
}

/// The label of a gamepad button on a pad of the given family.
pub fn button_label(button: GamepadButton, family: ControllerFamily) -> &'static str {
    use ControllerFamily as F;
    use GamepadButton as B;
    match (family, button) {
        (_, B::DPadUp) => "D-Pad Up",
        (_, B::DPadDown) => "D-Pad Down",
        (_, B::DPadLeft) => "D-Pad Left",
        (_, B::DPadRight) => "D-Pad Right",
        (F::Xbox, B::South) => "A",
        (F::Xbox, B::East) => "B",
        (F::Xbox, B::West) => "X",
        (F::Xbox, B::North) => "Y",
        (F::Xbox, B::LeftBumper) => "LB",
        (F::Xbox, B::RightBumper) => "RB",
        (F::Xbox, B::LeftTrigger) => "LT",
        (F::Xbox, B::RightTrigger) => "RT",
        (F::Xbox, B::Select) => "View",
        (F::Xbox, B::Start) => "Menu",
        (F::Xbox, B::Guide) => "Xbox",
        (F::Xbox, B::LeftStick) => "LS",
        (F::Xbox, B::RightStick) => "RS",
        (F::PlayStation, B::South) => "Cross",
        (F::PlayStation, B::East) => "Circle",
        (F::PlayStation, B::West) => "Square",
        (F::PlayStation, B::North) => "Triangle",
        (F::PlayStation, B::LeftBumper) => "L1",
        (F::PlayStation, B::RightBumper) => "R1",
        (F::PlayStation, B::LeftTrigger) => "L2",
        (F::PlayStation, B::RightTrigger) => "R2",
        (F::PlayStation, B::Select) => "Share",
        (F::PlayStation, B::Start) => "Options",
        (F::PlayStation, B::Guide) => "PS",
        (F::PlayStation, B::LeftStick) => "L3",
        (F::PlayStation, B::RightStick) => "R3",
        (F::Nintendo, B::South) => "B",
        (F::Nintendo, B::East) => "A",
        (F::Nintendo, B::West) => "Y",
        (F::Nintendo, B::North) => "X",
        (F::Nintendo, B::LeftBumper) => "L",
        (F::Nintendo, B::RightBumper) => "R",
        (F::Nintendo, B::LeftTrigger) => "ZL",
        (F::Nintendo, B::RightTrigger) => "ZR",
        (F::Nintendo, B::Select) => "-",
        (F::Nintendo, B::Start) => "+",
        (F::Nintendo, B::Guide) => "Home",
        (F::Nintendo, B::LeftStick) => "Left Stick Press",
        (F::Nintendo, B::RightStick) => "Right Stick Press",
        (F::Generic, b) => match b {
            B::LeftBumper => "Left Bumper",
            B::RightBumper => "Right Bumper",
            B::LeftTrigger => "Left Trigger",
            B::RightTrigger => "Right Trigger",
            B::LeftStick => "Left Stick Press",
            B::RightStick => "Right Stick Press",
            other => other.name(),
        },
    }
}

fn axis_label(axis: GamepadAxis, half: AxisHalf, family: ControllerFamily) -> String {
    let trigger = |b: GamepadButton| button_label(b, family).to_string();
    match (axis, half) {
        (GamepadAxis::LeftTrigger, _) => trigger(GamepadButton::LeftTrigger),
        (GamepadAxis::RightTrigger, _) => trigger(GamepadButton::RightTrigger),
        (a, h) => {
            let stick = match a {
                GamepadAxis::LeftX | GamepadAxis::LeftY => "Left Stick",
                _ => "Right Stick",
            };
            let horizontal = matches!(a, GamepadAxis::LeftX | GamepadAxis::RightX);
            let dir = match (horizontal, h) {
                (true, AxisHalf::Full) => "X",
                (false, AxisHalf::Full) => "Y",
                (true, AxisHalf::Positive) => "Right",
                (true, AxisHalf::Negative) => "Left",
                (false, AxisHalf::Positive) => "Up",
                (false, AxisHalf::Negative) => "Down",
            };
            format!("{stick} {dir}")
        }
    }
}

/// The label of a binding for a controls menu: `"Space"`, `"A"` /
/// `"Cross"` / `"B"` for `button:South` depending on `family`, `"W/A/S/D"`
/// for `keys:W,S,A,D` (in up/left/down/right order), `"Ctrl+S"` for a chord,
/// `"Left Stick Right"` for `axis:LeftX+`.
pub fn binding_label(binding: &Binding, family: ControllerFamily) -> String {
    match *binding {
        Binding::Key(k) => key_label(k).to_string(),
        Binding::Mouse(m) => mouse_label(m).to_string(),
        Binding::Button(b) => button_label(b, family).to_string(),
        Binding::Axis { axis, half, .. } => axis_label(axis, half, family),
        Binding::KeyAxis { negative, positive } => {
            format!("{}/{}", key_label(negative), key_label(positive))
        }
        Binding::Keys {
            up,
            down,
            left,
            right,
        } => format!(
            "{}/{}/{}/{}",
            key_label(up),
            key_label(left),
            key_label(down),
            key_label(right)
        ),
        Binding::Stick { stick, .. } => match stick {
            Stick::Left => "Left Stick",
            Stick::Right => "Right Stick",
            Stick::DPad => "D-Pad",
        }
        .to_string(),
        Binding::Chord { modifier, key } => format!("{}+{}", key_label(modifier), key_label(key)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_from_device_names() {
        let f = ControllerFamily::from_device_name;
        assert_eq!(f("Xbox Wireless Controller"), ControllerFamily::Xbox);
        assert_eq!(f("Microsoft X-Box 360 pad"), ControllerFamily::Xbox);
        assert_eq!(
            f("DualSense Wireless Controller"),
            ControllerFamily::PlayStation
        );
        assert_eq!(
            f("Sony Interactive Entertainment Wireless Controller"),
            ControllerFamily::PlayStation
        );
        assert_eq!(f("Wireless Controller"), ControllerFamily::PlayStation);
        assert_eq!(f("Pro Controller"), ControllerFamily::Nintendo);
        assert_eq!(f("Nintendo Switch Joy-Con (L)"), ControllerFamily::Nintendo);
        assert_eq!(f("8BitDo SN30"), ControllerFamily::Generic);
        assert_eq!(f(""), ControllerFamily::Generic);
        for fam in ControllerFamily::ALL {
            assert_eq!(ControllerFamily::from_name(fam.name()), Some(fam));
        }
        assert_eq!(
            ControllerFamily::from_name("PlayStation"),
            Some(ControllerFamily::PlayStation)
        );
        assert_eq!(ControllerFamily::from_name("sega"), None);
    }

    #[test]
    fn labels_follow_the_family() {
        let l = |t: &str, f| binding_label(&Binding::parse(t).unwrap(), f);
        assert_eq!(l("button:South", ControllerFamily::Xbox), "A");
        assert_eq!(l("button:South", ControllerFamily::PlayStation), "Cross");
        assert_eq!(l("button:South", ControllerFamily::Nintendo), "B");
        assert_eq!(l("button:East", ControllerFamily::Nintendo), "A");
        assert_eq!(l("button:South", ControllerFamily::Generic), "South");
        assert_eq!(l("button:RT", ControllerFamily::PlayStation), "R2");
        assert_eq!(l("axis:RightTrigger+", ControllerFamily::Xbox), "RT");
        assert_eq!(l("axis:LeftX+", ControllerFamily::Xbox), "Left Stick Right");
        assert_eq!(
            l("axis:RightY-", ControllerFamily::Xbox),
            "Right Stick Down"
        );
        assert_eq!(l("axis:LeftY", ControllerFamily::Xbox), "Left Stick Y");
        assert_eq!(l("key:Space", ControllerFamily::Xbox), "Space");
        assert_eq!(l("key:LeftBracket", ControllerFamily::Xbox), "Left Bracket");
        assert_eq!(l("mouse:Right", ControllerFamily::Xbox), "Right Mouse");
        assert_eq!(l("keys:W,S,A,D", ControllerFamily::Xbox), "W/A/S/D");
        assert_eq!(
            l("keyaxis:Left,Right", ControllerFamily::Xbox),
            "Left/Right"
        );
        assert_eq!(l("chord:Control+S", ControllerFamily::Xbox), "Ctrl+S");
        assert_eq!(l("stick:DPad", ControllerFamily::Xbox), "D-Pad");
        assert_eq!(
            l("stick:Right@0.2:axial", ControllerFamily::Xbox),
            "Right Stick"
        );
        // Every button has a non-empty label in every family.
        for f in ControllerFamily::ALL {
            for b in GamepadButton::ALL {
                assert!(!button_label(*b, f).is_empty());
            }
        }
    }
}
