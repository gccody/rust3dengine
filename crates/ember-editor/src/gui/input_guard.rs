//! Keeps keys that belonged to the running game out of the editor.
//!
//! While the game has the keyboard, a held key (W to walk) auto-repeats:
//! the window system sends a repeat key event *and the letter as text*
//! every few milliseconds. When something takes the keyboard away from the
//! game while the key is still down (a breakpoint revealing its script,
//! Shift+Esc, a dialog), the next widget with keyboard focus receives that
//! stream. A breakpoint focuses the script editor at the paused line, so
//! the held W typed `wwwwwwww` into the source (round-5 user test) — game
//! input became an edit of the user's code.
//!
//! The guard closes that hole for every path at once instead of patching
//! each widget: whenever the game loses the keyboard (or the debugger moves
//! focus), the keys held at that moment are *swallowed* until they are
//! released. Their presses, repeats and releases are removed from the
//! frame's events before any panel draws, and so is every text or IME
//! commit event while one of them is still down (text events do not say
//! which key made them). They are also hidden from `key_down`, so the scene
//! view's WASD fly camera does not start flying with the game's W. Keys
//! pressed afterwards type normally once the held ones are up.
//!
//! Whoever takes the keyboard from the game also releases the game's keys
//! ([`super::viewport::release_game_input`]), so a key let go while the
//! editor had the keyboard is never stuck down in the game. A key still
//! held when the game gets the keyboard back (Continue after a breakpoint)
//! stays swallowed for the game as well until it is let go: the game saw
//! it released, and egui reports the next auto-repeat of a key it does not
//! consider down as a fresh press, which would otherwise press it again.
//! Its release is still delivered to the game (releasing a key that is up
//! changes nothing), and swallowing never starts while the game has the
//! keyboard, so no key can stay stuck down in the game.

use std::collections::BTreeSet;

use egui::{Event, Key};

/// Swallowing state, kept across frames in [`super::state::UiState`].
#[derive(Debug, Default)]
pub struct InputGuard {
    /// Keys held when the game lost the keyboard, not yet released.
    swallowed: BTreeSet<Key>,
    /// Whether the game had the keyboard at the end of the last frame.
    game_had_input: bool,
    /// A focus change asked for held keys to be swallowed (the debugger
    /// revealing a paused line), applied at the next [`begin_frame`].
    requested: bool,
}

impl InputGuard {
    /// Asks for the keys held right now to be swallowed until released
    /// (call when focus moves without the user asking, e.g. the debugger
    /// opening a script). Takes effect before the next panels draw.
    pub fn swallow_held_keys(&mut self) {
        self.requested = true;
    }

    /// Whether some held key is still being swallowed.
    pub fn is_swallowing(&self) -> bool {
        !self.swallowed.is_empty()
    }
}

/// Filters this frame's input: call after anything that can take the
/// keyboard from the game (the debugger's frame update) and before any
/// panel reads events. `game_input` is whether the game has the keyboard
/// now.
pub fn begin_frame(ctx: &egui::Context, guard: &mut InputGuard, game_input: bool) {
    let requested = std::mem::take(&mut guard.requested);
    // Swallowing starts only when the editor has the keyboard. Keys
    // swallowed earlier stay swallowed for the game too until released
    // (it saw them released when it lost the keyboard), but the release
    // itself reaches the game.
    let lost = guard.game_had_input && !game_input;
    let requested = requested && !game_input;
    ctx.input_mut(|i| {
        if lost || requested {
            // Every key down, including ones pressed this very frame.
            guard.swallowed.extend(i.keys_down.iter().copied());
        }
        if guard.swallowed.is_empty() {
            return;
        }
        filter_events(&mut i.events, &mut guard.swallowed, game_input);
        // Still held: not down for the editor either (egui re-adds them
        // from each auto-repeat, so this runs every frame until released).
        for k in &guard.swallowed {
            i.keys_down.remove(k);
        }
    });
}

/// Records whether the game kept the keyboard through the frame (call
/// after the panels drew).
pub fn end_frame(guard: &mut InputGuard, game_input: bool) {
    guard.game_had_input = game_input;
}

/// Removes the swallowed keys' events and, while one of them is down, all
/// text and IME commits; a key's release (or the window losing focus) ends
/// its swallowing. With `keep_releases` (the game has the keyboard) the
/// releases themselves stay in the events.
pub fn filter_events(events: &mut Vec<Event>, swallowed: &mut BTreeSet<Key>, keep_releases: bool) {
    let mut held = !swallowed.is_empty();
    events.retain(|e| match e {
        Event::Key { key, pressed, .. } if swallowed.contains(key) => {
            if !pressed {
                swallowed.remove(key);
                return keep_releases;
            }
            false
        }
        Event::WindowFocused(false) => {
            swallowed.clear();
            held = false;
            true
        }
        // Text typed before the last held key went up is its repeat.
        Event::Text(_) | Event::Ime(egui::ImeEvent::Commit(_)) => {
            held = held && !swallowed.is_empty();
            !held
        }
        _ => true,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Modifiers;

    fn key(key: Key, pressed: bool, repeat: bool) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn held_keys_and_their_text_are_dropped_until_released() {
        let mut set = BTreeSet::from([Key::W]);
        let mut ev = vec![key(Key::W, true, true), Event::Text("w".into())];
        filter_events(&mut ev, &mut set, false);
        assert!(ev.is_empty());
        // Release then a new letter in the same frame: the release goes,
        // the new letter types.
        let mut ev = vec![
            key(Key::W, false, false),
            key(Key::X, true, false),
            Event::Text("x".into()),
        ];
        filter_events(&mut ev, &mut set, false);
        assert!(set.is_empty());
        assert_eq!(ev, vec![key(Key::X, true, false), Event::Text("x".into())]);
    }

    #[test]
    fn other_keys_pass_but_text_waits_for_every_held_key() {
        let mut set = BTreeSet::from([Key::W, Key::D]);
        let mut ev = vec![
            key(Key::Escape, true, false),
            Event::Text("d".into()),
            key(Key::W, false, false),
            Event::Text("d".into()),
            key(Key::D, false, false),
            Event::Text("z".into()),
        ];
        filter_events(&mut ev, &mut set, false);
        assert_eq!(
            ev,
            vec![key(Key::Escape, true, false), Event::Text("z".into())]
        );
    }

    #[test]
    fn ime_commits_wait_like_text() {
        let mut set = BTreeSet::from([Key::W]);
        let commit = Event::Ime(egui::ImeEvent::Commit("w".into()));
        let mut ev = vec![commit.clone(), key(Key::W, false, false), commit.clone()];
        filter_events(&mut ev, &mut set, false);
        assert_eq!(ev, vec![commit]);
    }

    #[test]
    fn losing_window_focus_ends_swallowing() {
        let mut set = BTreeSet::from([Key::W]);
        let mut ev = vec![Event::WindowFocused(false), Event::Text("a".into())];
        filter_events(&mut ev, &mut set, false);
        assert!(set.is_empty());
        assert_eq!(ev.len(), 2);
    }

    #[test]
    fn the_guard_arms_when_the_game_loses_the_keyboard() {
        let ctx = egui::Context::default();
        let mut guard = InputGuard::default();
        let run = |guard: &mut InputGuard, events: Vec<Event>, game: bool| {
            let raw = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut seen = Vec::new();
            let mut out = ctx.run_ui(raw, |ui| {
                begin_frame(ui.ctx(), guard, game);
                seen = ui.ctx().input(|i| i.events.clone());
                end_frame(guard, game);
            });
            out.textures_delta.clear();
            seen
        };
        // The game has the keyboard; W goes down.
        let seen = run(&mut guard, vec![key(Key::W, true, false)], true);
        assert_eq!(seen.len(), 1, "the game's frames are untouched");
        // The game loses it: repeats and text are gone.
        let seen = run(
            &mut guard,
            vec![key(Key::W, true, true), Event::Text("w".into())],
            false,
        );
        assert!(seen.is_empty(), "{seen:?}");
        assert!(guard.is_swallowing());
        let seen = run(&mut guard, vec![key(Key::W, false, false)], false);
        assert!(seen.is_empty());
        assert!(!guard.is_swallowing());
        let seen = run(&mut guard, vec![Event::Text("q".into())], false);
        assert_eq!(seen, vec![Event::Text("q".into())]);
        // Swallowed keys are not down for the editor (the fly camera).
        let _ = run(&mut guard, vec![key(Key::D, true, false)], true);
        let mut down = true;
        let raw = egui::RawInput {
            events: vec![key(Key::D, true, true)],
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            begin_frame(ui.ctx(), &mut guard, false);
            down = ui.ctx().input(|i| i.key_down(Key::D));
            end_frame(&mut guard, false);
        });
        out.textures_delta.clear();
        assert!(!down, "a swallowed key is not down for the editor");
        // The game gets the keyboard back while D is still held: its
        // auto-repeats (which egui reports as fresh presses) do not press it
        // in the game again, but its release reaches the game.
        let seen = run(
            &mut guard,
            vec![key(Key::D, true, true), Event::Text("d".into())],
            true,
        );
        assert!(seen.is_empty(), "{seen:?}");
        let seen = run(&mut guard, vec![key(Key::D, false, false)], true);
        assert_eq!(seen, vec![key(Key::D, false, false)]);
        assert!(!guard.is_swallowing());
        // A debugger-driven focus change arms it without a game.
        let _ = run(&mut guard, vec![key(Key::A, true, false)], false);
        guard.swallow_held_keys();
        let seen = run(
            &mut guard,
            vec![key(Key::A, true, true), Event::Text("a".into())],
            false,
        );
        assert!(seen.is_empty());
    }
}
