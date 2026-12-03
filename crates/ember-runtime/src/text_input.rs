//! Text input with input methods (IME) for scripts and the window host.
//!
//! Players of Chinese, Japanese and Korean (and players composing accents
//! with dead keys on some platforms) type through an input method: keys
//! build a *composition* (preedit) that is shown underlined at the caret and
//! only becomes text when committed. Window systems keep the input method
//! off by default, because while it is on every key goes to it first — a
//! game reading WASD must not open a candidate window. So the host enables
//! it only while text is actually being typed: while a retained-UI text
//! field is edited, or while a script asked for it with
//! `input.begin_text_input(x, y, w, h)` (a chat box, a name entry drawn with
//! `ui.*`). The rectangle tells the input method where to place its
//! candidate window, next to the text instead of in a screen corner.
//!
//! The policy is host-independent and testable: [`ime_request`] decides
//! what the window should do from the game state, and [`ImeApplier`] applies
//! changes to any [`ImeTarget`] (the player's winit window, a test double)
//! only when they differ from what was applied before.

use ember_core::glam::Vec2;

use crate::state::GameState;

/// Where text is being typed, in logical pixels from the top-left of the
/// game view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextInputArea {
    /// Top-left corner.
    pub position: Vec2,
    /// Size (width, height).
    pub size: Vec2,
}

/// What the window's input method should do.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImeRequest {
    /// Is the input method enabled?
    pub allowed: bool,
    /// Where its candidate window goes (logical pixels), when known.
    pub area: Option<TextInputArea>,
}

/// The input-method request for the current game state: enabled while a
/// script requested text input or a UI text field is edited.
pub fn ime_request(state: &GameState) -> ImeRequest {
    match state.text_input {
        Some(area) => ImeRequest {
            allowed: true,
            area: Some(area),
        },
        None => ImeRequest {
            allowed: state.ui_system.wants_text_input(),
            area: None,
        },
    }
}

/// A window whose input method can be controlled.
pub trait ImeTarget {
    /// Enables or disables the input method.
    fn set_ime_allowed(&self, allowed: bool);
    /// Places the input method's candidate window next to this area, in
    /// *physical* pixels.
    fn set_ime_cursor_area(&self, position: Vec2, size: Vec2);
}

/// Applies [`ImeRequest`]s to a window, touching it only on changes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImeApplier {
    applied: ImeRequest,
    scale: f32,
}

impl ImeApplier {
    /// Nothing applied yet (the window's default: input method off).
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies `request` to `target`; `scale` converts logical to physical
    /// pixels.
    pub fn apply(&mut self, request: ImeRequest, scale: f32, target: &dyn ImeTarget) {
        if request.allowed != self.applied.allowed {
            target.set_ime_allowed(request.allowed);
        }
        if request.allowed
            && let Some(area) = request.area
            && (Some(area) != self.applied.area || scale != self.scale || !self.applied.allowed)
        {
            target.set_ime_cursor_area(area.position * scale, area.size * scale);
        }
        self.applied = request;
        self.scale = scale;
    }

    /// Forgets what was applied (the window was recreated).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    struct Recorder(RefCell<Vec<String>>);

    impl ImeTarget for Recorder {
        fn set_ime_allowed(&self, allowed: bool) {
            self.0.borrow_mut().push(format!("allowed {allowed}"));
        }
        fn set_ime_cursor_area(&self, position: Vec2, size: Vec2) {
            self.0.borrow_mut().push(format!(
                "area {} {} {} {}",
                position.x, position.y, size.x, size.y
            ));
        }
    }

    #[test]
    fn script_text_input_enables_the_input_method() {
        let mut state = GameState::new(
            ember_core::World::new(),
            ember_core::scene::SceneSettings::default(),
            std::sync::Arc::new(ember_core::assets::FsAssetSource::new(".")),
            ember_audio::Audio::silent(),
        );
        let window = Recorder::default();
        let mut ime = ImeApplier::new();
        ime.apply(ime_request(&state), 2.0, &window);
        assert!(
            window.0.borrow().is_empty(),
            "off by default: nothing to do"
        );

        state.text_input = Some(TextInputArea {
            position: Vec2::new(10.0, 20.0),
            size: Vec2::new(200.0, 30.0),
        });
        ime.apply(ime_request(&state), 2.0, &window);
        assert_eq!(
            *window.0.borrow(),
            vec!["allowed true", "area 20 40 400 60"],
            "enabled with the area in physical pixels"
        );
        ime.apply(ime_request(&state), 2.0, &window);
        assert_eq!(window.0.borrow().len(), 2, "no change, no calls");

        state.text_input = None;
        ime.apply(ime_request(&state), 2.0, &window);
        assert_eq!(window.0.borrow().last().unwrap(), "allowed false");
    }
}
