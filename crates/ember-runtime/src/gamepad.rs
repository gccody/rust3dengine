//! Gamepad support for window hosts (the player), built on `gilrs`.
//!
//! The engine's gamepad model lives in [`ember_core::input`] (pad ids,
//! buttons, axes, edges) so the simulation, scripts and the RPC server's
//! simulated pads never depend on a platform library. This module is the
//! thin platform layer: [`GamepadBackend`] polls `gilrs`, and
//! [`PadRouter`] (pure, unit-tested) translates device events into
//! [`InputState`] calls, assigning each physical device a stable engine pad
//! id for as long as it stays connected.
//!
//! Hot-plugging is handled end to end: a device that disconnects while a
//! button is held produces a release (via
//! [`InputState::disconnect_gamepad`]), and devices already connected at
//! startup are registered immediately. While the window is unfocused,
//! button and axis events are ignored (the focus-loss reset already
//! released everything), but connections are still tracked; when focus
//! returns, stick and trigger positions are re-read from the device state
//! ([`PadRouter::resync`]) so a stick held through the focus change does not
//! read 0 until it moves.
//!
//! Values reach the engine raw. `gilrs`' default event filters include a
//! radial deadzone (about 0.24 on XInput) that would run *before* the
//! engine's own per-binding deadzones, so a configured deadzone of 0.15
//! would really be about 0.35, `deadzone: 0` would be unreachable and axial
//! deadzones would be defeated. The backend therefore disables the default
//! filters and applies only the harmless ones itself: d-pad axes become
//! d-pad buttons, and changes below 0.01 (sensor noise) are dropped.
//!
//! Rumble is best effort: requests for pads without force feedback, or on
//! platforms `gilrs` does not support, are silently dropped.
//!
//! Not every joystick-class device is a gamepad: USB keyboards expose a
//! "System Control" / "Consumer Control" HID interface (power, sleep and
//! media keys) that the OS lists next to real pads, and some mice and
//! receivers do the same. Such a device would take pad id 0 and shift the
//! real controller to pad 1, so [`gamepad_rejection`] screens every new
//! device by name and by what it offers (sticks, face buttons, d-pad), and
//! the backend never registers the ones it rejects.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ember_core::input::{GamepadAxis, GamepadButton, InputState};

/// Longest rumble accepted from scripts, in seconds.
pub const MAX_RUMBLE_SECONDS: f64 = 10.0;
/// Most rumble requests kept per frame (excess requests are dropped).
pub const MAX_RUMBLE_REQUESTS: usize = 32;

/// A script request to vibrate a gamepad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RumbleRequest {
    /// Engine pad id.
    pub pad: u32,
    /// Motor strength 0..1 (0 stops).
    pub strength: f32,
    /// Duration in seconds (0..[`MAX_RUMBLE_SECONDS`]).
    pub seconds: f64,
}

/// True the first time it is called in this process (see
/// [`GamepadBackend::new`]).
fn unavailable_first_time() -> bool {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    !SAID.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// Maps a `gilrs` button to an engine button. `gilrs` calls the shoulder
/// buttons "triggers" and the analog triggers "trigger 2".
pub fn map_button(button: gilrs::Button) -> Option<GamepadButton> {
    use gilrs::Button as B;
    Some(match button {
        B::South => GamepadButton::South,
        B::East => GamepadButton::East,
        B::West => GamepadButton::West,
        B::North => GamepadButton::North,
        B::LeftTrigger => GamepadButton::LeftBumper,
        B::RightTrigger => GamepadButton::RightBumper,
        B::LeftTrigger2 => GamepadButton::LeftTrigger,
        B::RightTrigger2 => GamepadButton::RightTrigger,
        B::Select => GamepadButton::Select,
        B::Start => GamepadButton::Start,
        B::Mode => GamepadButton::Guide,
        B::LeftThumb => GamepadButton::LeftStick,
        B::RightThumb => GamepadButton::RightStick,
        B::DPadUp => GamepadButton::DPadUp,
        B::DPadDown => GamepadButton::DPadDown,
        B::DPadLeft => GamepadButton::DPadLeft,
        B::DPadRight => GamepadButton::DPadRight,
        B::C | B::Z | B::Unknown => return None,
    })
}

/// Maps a `gilrs` stick axis to an engine axis. Trigger values arrive as
/// analog button values instead (see [`trigger_axis`]); the raw Z and d-pad
/// axes are device specific and ignored (`gilrs` maps them to buttons).
pub fn map_axis(axis: gilrs::Axis) -> Option<GamepadAxis> {
    use gilrs::Axis as A;
    Some(match axis {
        A::LeftStickX => GamepadAxis::LeftX,
        A::LeftStickY => GamepadAxis::LeftY,
        A::RightStickX => GamepadAxis::RightX,
        A::RightStickY => GamepadAxis::RightY,
        A::LeftZ | A::RightZ | A::DPadX | A::DPadY | A::Unknown => return None,
    })
}

/// The analog axis carried by a trigger button's value.
pub fn trigger_axis(button: gilrs::Button) -> Option<GamepadAxis> {
    match button {
        gilrs::Button::LeftTrigger2 => Some(GamepadAxis::LeftTrigger),
        gilrs::Button::RightTrigger2 => Some(GamepadAxis::RightTrigger),
        _ => None,
    }
}

/// What a newly connected device offers, read from `gilrs` (plain data so
/// [`gamepad_rejection`] can be tested without hardware).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceTraits {
    /// Display name reported by the OS.
    pub name: String,
    /// Mapped face buttons (South, East, North, West; see
    /// [`face_button_count`] for devices without an SDL mapping).
    pub face_buttons: usize,
    /// Mapped analog sticks (a stick counts when its X axis is mapped).
    pub sticks: usize,
    /// A mapped d-pad (buttons or axes).
    pub dpad: bool,
}

impl DeviceTraits {
    /// Reads the traits of a connected `gilrs` device.
    pub fn of(pad: &gilrs::Gamepad<'_>) -> Self {
        use gilrs::Axis as A;
        use gilrs::Button as B;
        let face_buttons = face_button_count(
            |b| pad.button_code(b).is_some(),
            pad.mapping_source() != gilrs::MappingSource::SdlMappings,
        );
        let sticks = [A::LeftStickX, A::RightStickX]
            .into_iter()
            .filter(|a| pad.axis_code(*a).is_some())
            .count();
        let dpad = [B::DPadUp, B::DPadDown, B::DPadLeft, B::DPadRight]
            .into_iter()
            .any(|b| pad.button_code(b).is_some())
            || [A::DPadX, A::DPadY]
                .into_iter()
                .any(|a| pad.axis_code(a).is_some());
        Self {
            name: pad.name().to_string(),
            face_buttons,
            sticks,
            dpad,
        }
    }
}

/// How many face buttons a device really has, given which buttons its
/// mapping reports (`mapped`) and whether gilrs uses its default mapping (no
/// SDL mapping for the device). The default mapping never drops East, even
/// on devices without it (gilrs checks `BTN_WEST` twice and `BTN_EAST`
/// never), so East counts only for SDL-mapped devices; otherwise every
/// keyboard interface would start with one phantom face button.
pub fn face_button_count(mapped: impl Fn(gilrs::Button) -> bool, default_mapping: bool) -> usize {
    use gilrs::Button as B;
    [B::South, B::East, B::North, B::West]
        .into_iter()
        .filter(|b| !(default_mapping && *b == B::East))
        .filter(|b| mapped(*b))
        .count()
}

/// Name fragments of HID interfaces that are never gamepads (keyboard
/// system/media key interfaces, pointing devices, ACPI buttons).
const NOT_GAMEPAD_NAMES: &[&str] = &[
    "system control",
    "consumer control",
    "keyboard",
    "mouse",
    "touchpad",
    "trackpad",
    "power button",
    "sleep button",
    "lid switch",
    "video bus",
];

/// Why a device should not become an engine gamepad, or `None` when it
/// looks like one. A device must offer a stick, a d-pad or at least two
/// face buttons; a name of a known non-gamepad interface (a keyboard's
/// "System Control") rejects it unless it also has both sticks and face
/// buttons.
pub fn gamepad_rejection(device: &DeviceTraits) -> Option<String> {
    let lower = device.name.to_lowercase();
    let full_pad = device.sticks >= 1 && device.face_buttons >= 2;
    if let Some(fragment) = NOT_GAMEPAD_NAMES.iter().find(|f| lower.contains(*f))
        && !full_pad
    {
        return Some(format!("it is a `{fragment}` interface, not a gamepad"));
    }
    if device.sticks == 0 && !device.dpad && device.face_buttons < 2 {
        return Some("it has no sticks, d-pad or face buttons".into());
    }
    None
}

/// A device event, decoupled from `gilrs`' non-constructible event codes.
#[derive(Clone, Debug, PartialEq)]
pub enum PadEvent {
    /// A device appeared (with its display name).
    Connected(String),
    /// The device went away.
    Disconnected,
    /// A button went down.
    ButtonPressed(gilrs::Button),
    /// A button went up.
    ButtonReleased(gilrs::Button),
    /// An analog button value changed (0..1).
    ButtonChanged(gilrs::Button, f32),
    /// An axis value changed (-1..1).
    AxisChanged(gilrs::Axis, f32),
}

/// Routes device events to engine pads (see the module docs).
#[derive(Debug, Default)]
pub struct PadRouter {
    pads: BTreeMap<usize, u32>,
}

impl PadRouter {
    /// An empty router.
    pub fn new() -> Self {
        Self::default()
    }

    /// The engine pad id of a device, if connected.
    pub fn pad_of(&self, device: usize) -> Option<u32> {
        self.pads.get(&device).copied()
    }

    /// The device of an engine pad id.
    pub fn device_of(&self, pad: u32) -> Option<usize> {
        self.pads.iter().find(|(_, p)| **p == pad).map(|(d, _)| *d)
    }

    /// Restores the analog positions of a device after focus returns: the
    /// focus-loss reset zeroed them and no event arrives until a control
    /// moves. `values` are the device's current axis values (engine axes).
    pub fn resync(
        &self,
        input: &mut InputState,
        device: usize,
        values: impl IntoIterator<Item = (GamepadAxis, f32)>,
    ) {
        let Some(pad) = self.pad_of(device) else {
            return;
        };
        for (axis, value) in values {
            // Non-finite device values are rejected by the input state.
            let _ = input.set_gamepad_axis(pad, axis, value);
        }
    }

    /// Applies one device event. Button and axis events are dropped while
    /// `focused` is false and for unknown devices.
    pub fn apply(&mut self, input: &mut InputState, device: usize, event: PadEvent, focused: bool) {
        match event {
            PadEvent::Connected(name) => {
                if self.pads.contains_key(&device) {
                    return;
                }
                match input.connect_gamepad(&name) {
                    Ok(pad) => {
                        log::info!("gamepad {pad} connected: {name}");
                        self.pads.insert(device, pad);
                    }
                    Err(e) => log::warn!("ignoring gamepad `{name}`: {e}"),
                }
            }
            PadEvent::Disconnected => {
                if let Some(pad) = self.pads.remove(&device) {
                    let _ = input.disconnect_gamepad(pad);
                    log::info!("gamepad {pad} disconnected");
                }
            }
            other => {
                let Some(pad) = self.pads.get(&device).copied() else {
                    return;
                };
                if !focused {
                    return;
                }
                // The pad is known to be connected, so these cannot fail.
                let _ = match other {
                    PadEvent::ButtonPressed(b) => match map_button(b) {
                        Some(b) => input.press_gamepad_button(pad, b),
                        None => Ok(()),
                    },
                    PadEvent::ButtonReleased(b) => match map_button(b) {
                        Some(b) => input.release_gamepad_button(pad, b),
                        None => Ok(()),
                    },
                    PadEvent::ButtonChanged(b, v) => match trigger_axis(b) {
                        Some(a) => input.set_gamepad_axis(pad, a, v),
                        None => Ok(()),
                    },
                    PadEvent::AxisChanged(a, v) => match map_axis(a) {
                        Some(a) => input.set_gamepad_axis(pad, a, v),
                        None => Ok(()),
                    },
                    PadEvent::Connected(_) | PadEvent::Disconnected => Ok(()),
                };
            }
        }
    }
}

/// Polls physical gamepads through `gilrs` (see the module docs).
pub struct GamepadBackend {
    gilrs: Option<gilrs::Gilrs>,
    router: PadRouter,
    effects: HashMap<u32, gilrs::ff::Effect>,
    pending_initial: Vec<(usize, String)>,
    /// Connected devices rejected by [`gamepad_rejection`] (their events are
    /// dropped until they disconnect).
    ignored: BTreeSet<usize>,
    /// Focus at the previous poll (to resync axes when it returns).
    was_focused: bool,
}

impl std::fmt::Debug for GamepadBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GamepadBackend")
            .field("available", &self.gilrs.is_some())
            .field("router", &self.router)
            .finish_non_exhaustive()
    }
}

impl GamepadBackend {
    /// Opens the platform gamepad API. Failure is logged and leaves a
    /// backend without pads (the game still runs with keyboard and mouse).
    pub fn new() -> Self {
        // No default filters: their deadzone would stack with the engine's
        // (see the module docs). State is updated by hand after filtering.
        let gilrs = match gilrs::GilrsBuilder::new()
            .with_default_filters(false)
            .set_update_state(false)
            .build()
        {
            Ok(g) => Some(g),
            Err(gilrs::Error::NotImplemented(_)) => {
                log::info!("gamepads are not supported on this platform");
                None
            }
            Err(e) => {
                // Said once per run, as information: every play session in
                // the editor opens a backend, and a machine without gamepad
                // access is not a problem to warn about each time.
                if unavailable_first_time() {
                    log::info!(
                        "gamepads are not available here ({e}); the game runs with keyboard and mouse"
                    );
                }
                None
            }
        };
        let mut ignored = BTreeSet::new();
        let pending_initial = gilrs
            .as_ref()
            .map(|g| {
                g.gamepads()
                    .filter_map(|(id, pad)| {
                        let device = usize::from(id);
                        if screen(&DeviceTraits::of(&pad)) {
                            Some((device, pad.name().to_string()))
                        } else {
                            ignored.insert(device);
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            gilrs,
            router: PadRouter::new(),
            effects: HashMap::new(),
            pending_initial,
            ignored,
            was_focused: true,
        }
    }

    /// Is a platform gamepad API available?
    pub fn is_available(&self) -> bool {
        self.gilrs.is_some()
    }

    /// Feeds all pending device events into `input`.
    pub fn poll(&mut self, input: &mut InputState, focused: bool) {
        for (device, name) in std::mem::take(&mut self.pending_initial) {
            self.router
                .apply(input, device, PadEvent::Connected(name), focused);
        }
        let Some(gilrs) = &mut self.gilrs else { return };
        let regained = focused && !self.was_focused;
        self.was_focused = focused;
        while let Some(raw) = gilrs.next_event() {
            use gilrs::EventType as E;
            use gilrs::ev::filter::{Filter, Jitter, axis_dpad_to_button};
            let Some(filtered) = raw
                .filter_ev(&axis_dpad_to_button, gilrs)
                .filter_ev(&Jitter::new(), gilrs)
            else {
                continue;
            };
            if filtered.is_dropped() {
                continue;
            }
            gilrs.update(&filtered);
            let gilrs::Event { id, event, .. } = filtered;
            let device = usize::from(id);
            if self.ignored.contains(&device) {
                if matches!(event, E::Disconnected) {
                    self.ignored.remove(&device);
                }
                continue;
            }
            let ev = match event {
                E::Connected => {
                    let pad = gilrs.gamepad(id);
                    if !screen(&DeviceTraits::of(&pad)) {
                        self.ignored.insert(device);
                        continue;
                    }
                    PadEvent::Connected(pad.name().to_string())
                }
                E::Disconnected => PadEvent::Disconnected,
                E::ButtonPressed(b, _) => PadEvent::ButtonPressed(b),
                E::ButtonReleased(b, _) => PadEvent::ButtonReleased(b),
                E::ButtonChanged(b, v, _) => PadEvent::ButtonChanged(b, v),
                E::AxisChanged(a, v, _) => PadEvent::AxisChanged(a, v),
                _ => continue,
            };
            if ev == PadEvent::Disconnected
                && let Some(pad) = self.router.pad_of(usize::from(id))
            {
                self.effects.remove(&pad);
            }
            self.router.apply(input, usize::from(id), ev, focused);
        }
        if regained {
            for (id, pad) in gilrs.gamepads() {
                self.router
                    .resync(input, usize::from(id), current_axes(&pad));
            }
        }
    }

    /// Starts (or with strength 0, stops) a rumble. No-op for unknown pads
    /// and pads without force feedback.
    pub fn rumble(&mut self, request: &RumbleRequest) {
        let Some(gilrs) = &mut self.gilrs else { return };
        let Some(device) = self.router.device_of(request.pad) else {
            return;
        };
        let Some(id) = gilrs
            .gamepads()
            .map(|(id, _)| id)
            .find(|id| usize::from(*id) == device)
        else {
            return;
        };
        if !gilrs.gamepad(id).is_ff_supported() {
            return;
        }
        // Dropping the previous effect stops it.
        self.effects.remove(&request.pad);
        let strength = request.strength.clamp(0.0, 1.0);
        let seconds = request.seconds.clamp(0.0, MAX_RUMBLE_SECONDS);
        if strength <= 0.0 || seconds <= 0.0 {
            return;
        }
        let magnitude = (strength * f32::from(u16::MAX)).round() as u16;
        let ticks = gilrs::ff::Ticks::from_ms((seconds * 1000.0).round() as u32);
        let replay = gilrs::ff::Replay {
            play_for: ticks,
            ..Default::default()
        };
        let effect = gilrs::ff::EffectBuilder::new()
            .add_effect(gilrs::ff::BaseEffect {
                kind: gilrs::ff::BaseEffectType::Strong { magnitude },
                scheduling: replay,
                envelope: Default::default(),
            })
            .add_effect(gilrs::ff::BaseEffect {
                kind: gilrs::ff::BaseEffectType::Weak { magnitude },
                scheduling: replay,
                envelope: Default::default(),
            })
            .gamepads(&[id])
            .repeat(gilrs::ff::Repeat::For(ticks))
            .finish(gilrs);
        match effect.and_then(|e| e.play().map(|()| e)) {
            Ok(e) => {
                self.effects.insert(request.pad, e);
            }
            Err(e) => log::debug!("rumble on gamepad {} failed: {e}", request.pad),
        }
    }
}

/// Logs and returns `false` for a device that is not a gamepad.
fn screen(device: &DeviceTraits) -> bool {
    match gamepad_rejection(device) {
        Some(reason) => {
            log::info!("ignoring input device `{}`: {reason}", device.name);
            false
        }
        None => true,
    }
}

/// The current analog positions of a device, as engine axes.
fn current_axes(pad: &gilrs::Gamepad<'_>) -> Vec<(GamepadAxis, f32)> {
    use gilrs::Axis as A;
    use gilrs::Button as B;
    let mut values: Vec<(GamepadAxis, f32)> =
        [A::LeftStickX, A::LeftStickY, A::RightStickX, A::RightStickY]
            .into_iter()
            .filter_map(|a| map_axis(a).map(|e| (e, pad.value(a))))
            .collect();
    for b in [B::LeftTrigger2, B::RightTrigger2] {
        if let (Some(axis), Some(data)) = (trigger_axis(b), pad.button_data(b)) {
            values.push((axis, data.value()));
        }
    }
    values
}

impl Default for GamepadBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_gamepad_access_is_said_once() {
        // Whatever ran before in this process, the second answer is no.
        let _ = unavailable_first_time();
        assert!(!unavailable_first_time());
    }

    fn traits(name: &str, face_buttons: usize, sticks: usize, dpad: bool) -> DeviceTraits {
        DeviceTraits {
            name: name.into(),
            face_buttons,
            sticks,
            dpad,
        }
    }

    #[test]
    fn keyboard_system_control_is_not_a_gamepad() {
        // The device a tester's USB keyboard reported as gamepad 0.
        let sc = traits("Logitech USB Keyboard System Control", 0, 0, false);
        assert!(gamepad_rejection(&sc).unwrap().contains("system control"));
        // Even if the driver maps a stray button or two.
        assert!(gamepad_rejection(&traits("Keychron K2 Consumer Control", 1, 0, true)).is_some());
        assert!(gamepad_rejection(&traits("Razer DeathAdder Mouse", 2, 0, false)).is_some());
        assert!(gamepad_rejection(&traits("Power Button", 0, 0, false)).is_some());
        // Unknown names are screened by what the device offers.
        assert!(gamepad_rejection(&traits("Mystery HID", 1, 0, false)).is_some());
    }

    /// gilrs' default mapping always reports East: it must not count, or a
    /// device with one real face button would pass as having two.
    #[test]
    fn phantom_east_does_not_count_for_unmapped_devices() {
        use gilrs::Button as B;
        let only_east = |b: B| b == B::East;
        assert_eq!(face_button_count(only_east, true), 0);
        assert_eq!(face_button_count(only_east, false), 1);
        let south_and_east = |b: B| matches!(b, B::South | B::East);
        let unmapped = face_button_count(south_and_east, true);
        assert_eq!(unmapped, 1);
        assert!(
            gamepad_rejection(&traits("Generic HID", unmapped, 0, false)).is_some(),
            "one real button plus the phantom East is not a pad"
        );
        let all = |b: B| matches!(b, B::South | B::East | B::North | B::West);
        assert_eq!(face_button_count(all, true), 3);
        assert_eq!(face_button_count(all, false), 4);
        assert_eq!(
            gamepad_rejection(&traits("Generic USB Pad", 3, 0, false)),
            None,
            "an unmapped pad with real face buttons still passes"
        );
    }

    #[test]
    fn real_controllers_are_accepted() {
        assert_eq!(
            gamepad_rejection(&traits("Xbox Wireless Controller", 4, 2, true)),
            None
        );
        assert_eq!(
            gamepad_rejection(&traits("Sony DualSense", 4, 2, true)),
            None
        );
        // Arcade sticks and retro pads: d-pad or buttons only.
        assert_eq!(gamepad_rejection(&traits("8BitDo NES30", 2, 0, true)), None);
        assert_eq!(gamepad_rejection(&traits("Arcade Stick", 0, 0, true)), None);
        // A keyboard with a built-in full gamepad stays usable.
        assert_eq!(
            gamepad_rejection(&traits("Gaming Keyboard Pad", 4, 1, true)),
            None
        );
    }

    #[test]
    fn every_engine_button_is_reachable() {
        use gilrs::Button as B;
        let all = [
            B::South,
            B::East,
            B::North,
            B::West,
            B::C,
            B::Z,
            B::LeftTrigger,
            B::LeftTrigger2,
            B::RightTrigger,
            B::RightTrigger2,
            B::Select,
            B::Start,
            B::Mode,
            B::LeftThumb,
            B::RightThumb,
            B::DPadUp,
            B::DPadDown,
            B::DPadLeft,
            B::DPadRight,
            B::Unknown,
        ];
        let mapped: Vec<GamepadButton> = all.iter().filter_map(|b| map_button(*b)).collect();
        for b in GamepadButton::ALL {
            assert!(mapped.contains(b), "{b:?} unreachable");
        }
        assert_eq!(map_button(B::LeftTrigger), Some(GamepadButton::LeftBumper));
        assert_eq!(map_button(B::Unknown), None);
        assert_eq!(map_axis(gilrs::Axis::LeftStickY), Some(GamepadAxis::LeftY));
        assert_eq!(map_axis(gilrs::Axis::DPadX), None);
        assert_eq!(
            trigger_axis(B::RightTrigger2),
            Some(GamepadAxis::RightTrigger)
        );
        assert_eq!(trigger_axis(B::South), None);
    }

    #[test]
    fn router_assigns_stable_ids_and_releases_on_disconnect() {
        let mut input = InputState::new();
        let mut r = PadRouter::new();
        r.apply(&mut input, 40, PadEvent::Connected("Pad A".into()), true);
        r.apply(&mut input, 41, PadEvent::Connected("Pad B".into()), true);
        r.apply(&mut input, 40, PadEvent::Connected("dup".into()), true);
        assert_eq!(input.gamepads(), vec![0, 1]);
        assert_eq!(r.pad_of(41), Some(1));
        assert_eq!(r.device_of(1), Some(41));

        r.apply(
            &mut input,
            40,
            PadEvent::ButtonPressed(gilrs::Button::South),
            true,
        );
        r.apply(
            &mut input,
            41,
            PadEvent::AxisChanged(gilrs::Axis::LeftStickX, 0.7),
            true,
        );
        r.apply(
            &mut input,
            41,
            PadEvent::ButtonChanged(gilrs::Button::LeftTrigger2, 0.4),
            true,
        );
        assert!(input.gamepad_button_down(0, GamepadButton::South));
        assert!(!input.gamepad_button_down(1, GamepadButton::South));
        assert_eq!(input.gamepad_axis(1, GamepadAxis::LeftX), 0.7);
        assert_eq!(input.gamepad_axis(0, GamepadAxis::LeftX), 0.0);
        assert_eq!(input.gamepad_axis(1, GamepadAxis::LeftTrigger), 0.4);

        // Disconnect while held: released, id freed, later events ignored.
        r.apply(&mut input, 40, PadEvent::Disconnected, true);
        assert!(input.gamepad_button_released(0, GamepadButton::South));
        assert_eq!(input.gamepads(), vec![1]);
        r.apply(
            &mut input,
            40,
            PadEvent::ButtonPressed(gilrs::Button::East),
            true,
        );
        assert!(!input.gamepad_button_down(0, GamepadButton::East));
        // The id is reused by the next device; pad 1 keeps its id.
        r.apply(&mut input, 50, PadEvent::Connected("Pad C".into()), true);
        assert_eq!(r.pad_of(50), Some(0));
        assert_eq!(r.pad_of(41), Some(1));
    }

    #[test]
    fn unfocused_input_is_ignored_but_connections_tracked() {
        let mut input = InputState::new();
        let mut r = PadRouter::new();
        r.apply(&mut input, 1, PadEvent::Connected("Pad".into()), false);
        assert_eq!(input.gamepads(), vec![0]);
        r.apply(
            &mut input,
            1,
            PadEvent::ButtonPressed(gilrs::Button::Start),
            false,
        );
        r.apply(
            &mut input,
            1,
            PadEvent::AxisChanged(gilrs::Axis::RightStickY, 1.0),
            false,
        );
        assert!(!input.gamepad_button_down(0, GamepadButton::Start));
        assert_eq!(input.gamepad_axis(0, GamepadAxis::RightY), 0.0);
        r.apply(&mut input, 1, PadEvent::Disconnected, false);
        assert!(input.gamepads().is_empty());
        // Unknown devices and unmapped controls are ignored.
        r.apply(
            &mut input,
            9,
            PadEvent::ButtonPressed(gilrs::Button::South),
            true,
        );
        r.apply(&mut input, 9, PadEvent::Disconnected, true);
        assert!(input.gamepads().is_empty());
    }

    #[test]
    fn small_axis_values_pass_through_unchanged() {
        // No hidden deadzone between the device and the engine: the
        // engine's binding deadzones are the only ones.
        let mut input = InputState::new();
        let mut r = PadRouter::new();
        r.apply(&mut input, 3, PadEvent::Connected("Pad".into()), true);
        for v in [0.05, -0.12, 0.2, 0.0] {
            r.apply(
                &mut input,
                3,
                PadEvent::AxisChanged(gilrs::Axis::LeftStickX, v),
                true,
            );
            assert_eq!(input.gamepad_axis(0, GamepadAxis::LeftX), v);
        }
    }

    #[test]
    fn axes_are_resynced_when_focus_returns() {
        let mut input = InputState::new();
        let mut r = PadRouter::new();
        r.apply(&mut input, 7, PadEvent::Connected("Pad".into()), true);
        r.apply(
            &mut input,
            7,
            PadEvent::AxisChanged(gilrs::Axis::LeftStickY, 0.9),
            true,
        );
        // Focus lost: everything is reset; the stick stays held.
        input.reset();
        assert_eq!(input.gamepad_axis(0, GamepadAxis::LeftY), 0.0);
        // Focus back: the held stick reads its position right away.
        r.resync(
            &mut input,
            7,
            [
                (GamepadAxis::LeftY, 0.9),
                (GamepadAxis::RightTrigger, 0.5),
                (GamepadAxis::LeftX, f32::NAN),
            ],
        );
        assert_eq!(input.gamepad_axis(0, GamepadAxis::LeftY), 0.9);
        assert_eq!(input.gamepad_axis(0, GamepadAxis::RightTrigger), 0.5);
        assert_eq!(input.gamepad_axis(0, GamepadAxis::LeftX), 0.0);
        // Unknown devices are ignored.
        r.resync(&mut input, 99, [(GamepadAxis::LeftY, -1.0)]);
        assert_eq!(input.gamepad_axis(0, GamepadAxis::LeftY), 0.9);
    }

    #[test]
    fn too_many_devices_are_ignored() {
        let mut input = InputState::new();
        let mut r = PadRouter::new();
        for d in 0..12 {
            r.apply(&mut input, d, PadEvent::Connected(format!("pad {d}")), true);
        }
        assert_eq!(
            input.gamepads().len(),
            ember_core::input::MAX_GAMEPADS as usize
        );
        assert_eq!(r.pad_of(11), None);
    }
}
