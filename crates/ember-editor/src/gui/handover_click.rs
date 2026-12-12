//! The click that gives a running game the mouse must not quit it.
//!
//! A click into the game view while the editor has the input hands the
//! keyboard and mouse to the game. When that click lands on one of the
//! game's buttons it also presses the button, so a title screen's Play
//! starts the game in one click (like clicking into Unity's Game view).
//! A beginner who clicks "into the game" anywhere can land on Quit,
//! though, and in the editor a quitting game stops play mode: the whole
//! session ends on a click that was only meant to focus the view.
//!
//! [`HandoverClick`] remembers that click from its press until shortly
//! after its release. A quit the game asks for in that time is not run:
//! the status bar says so and asks for a second, deliberate click (which
//! then quits as usual). Every other button still works on the first click.

/// Seconds after the handover click's release during which a quit is
/// still put down to that click (the game reacts on the release or the
/// next frames).
pub const GRACE_SECONDS: f64 = 0.35;

/// The status line shown when a quit was held back.
pub const HELD_BACK: &str = "The game asked to quit on the click that gave it the mouse, so play goes on. \
     Click Quit again to stop playing.";

/// State of the handover click (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandoverClick {
    /// When (egui seconds) the press that handed the input over and
    /// reached a game button went down.
    pressed_at: Option<f64>,
    /// When its button came back up.
    released_at: Option<f64>,
}

impl HandoverClick {
    /// The handover press at `now` was passed on to a game button.
    pub fn pressed(&mut self, now: f64) {
        self.pressed_at = Some(now);
        self.released_at = None;
    }

    /// Follows the primary button each frame: notes the release and forgets
    /// the click once the grace time is over.
    pub fn update(&mut self, now: f64, primary_down: bool) {
        if self.pressed_at.is_none() {
            return;
        }
        if self.released_at.is_none() && !primary_down {
            self.released_at = Some(now);
        }
        if let Some(r) = self.released_at
            && now - r > GRACE_SECONDS
        {
            *self = Self::default();
        }
    }

    /// Whether a quit the game asks for now came from the handover click.
    pub fn holds_back_quit(&self, now: f64) -> bool {
        match (self.pressed_at, self.released_at) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(_), Some(r)) => now - r <= GRACE_SECONDS,
        }
    }

    /// Forgets the click (a quit was held back, or play stopped).
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_on_the_handover_click_is_held_back() {
        let mut h = HandoverClick::default();
        assert!(!h.holds_back_quit(0.0), "no click, quits normally");
        h.pressed(10.0);
        h.update(10.05, true);
        assert!(h.holds_back_quit(10.05), "while the button is down");
        h.update(10.1, false);
        assert!(h.holds_back_quit(10.2), "just after the release");
        h.update(10.1 + GRACE_SECONDS + 0.01, false);
        assert!(
            !h.holds_back_quit(10.1 + GRACE_SECONDS + 0.01),
            "a later click on Quit quits"
        );
        assert_eq!(h, HandoverClick::default());
    }

    #[test]
    fn clearing_forgets_the_click() {
        let mut h = HandoverClick::default();
        h.pressed(1.0);
        h.clear();
        assert!(!h.holds_back_quit(1.0));
    }
}
