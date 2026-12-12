//! The toolbar's **Play with clients** menu (next to Play): how many
//! clients join the next play session, as headless games or windows, and
//! an optional bad network (see [`crate::core::net_play`]). The labels and
//! the choices live in plain functions so they are tested without a
//! window.

use egui::{RichText, Ui};

use super::icons;
use super::theme::PALETTE;
use crate::core::EditorCore;
use crate::core::net_play::{MAX_PLAY_CLIENTS, PlayClientSettings};
use ember_runtime::net::LinkConditions;

/// The bad network the menu's "Bad network" offers: what a busy mobile or
/// distant connection does.
pub fn bad_network() -> LinkConditions {
    LinkConditions {
        loss: 0.05,
        duplicate: 0.01,
        reorder: 0.05,
        latency: std::time::Duration::from_millis(80),
        jitter: std::time::Duration::from_millis(20),
        ..LinkConditions::default()
    }
}

/// The toolbar button's text: the globe, and the client count when Play
/// starts clients.
pub fn button_text(s: &PlayClientSettings) -> String {
    if s.count == 0 {
        icons::GLOBE.to_string()
    } else {
        format!("{} {}", icons::GLOBE, s.count)
    }
}

/// The toolbar button's tooltip.
pub fn tooltip(s: &PlayClientSettings) -> String {
    if s.count == 0 {
        "Play with clients: try an online game with extra players (Play hosts it and they join)"
            .into()
    } else {
        let kind = if s.windows {
            "client windows"
        } else {
            "headless clients"
        };
        let net = if s.conditions.is_some() {
            ", on a bad network"
        } else {
            ""
        };
        format!("Play hosts the game and {} {kind} join it{net}", s.count)
    }
}

/// Draws the button and its menu. Changes apply from the next Play.
pub fn show(m: &mut Ui, core: &mut EditorCore) {
    let mut s = core.play_clients();
    let color = if s.count > 0 {
        PALETTE.accent
    } else {
        PALETTE.text
    };
    let before = s;
    m.menu_button(RichText::new(button_text(&s)).size(15.0).color(color), |m| {
        m.label(RichText::new("Play with clients").strong());
        m.label(
            RichText::new("Play hosts the game; these clients join it.")
                .small()
                .color(PALETTE.text_faint),
        );
        m.horizontal(|m| {
            for n in 0..=MAX_PLAY_CLIENTS.min(3) {
                let label = if n == 0 { "None".to_string() } else { n.to_string() };
                m.selectable_value(&mut s.count, n, label);
            }
        });
        m.separator();
        m.checkbox(&mut s.windows, "Client windows")
            .on_hover_text("Open each client as a game window to play it yourself (it loads the saved scene). Off: the clients run inside the editor without windows.");
        let mut bad = s.conditions.is_some();
        if m.checkbox(&mut bad, "Bad network")
            .on_hover_text("5% packet loss, 80 ms latency with 20 ms jitter, some duplicated and reordered packets: how the game feels on a poor connection.")
            .changed()
        {
            s.conditions = bad.then(bad_network);
        }
        if core.is_playing() {
            m.label(
                RichText::new("Applies from the next Play.")
                    .small()
                    .color(PALETTE.text_faint),
            );
        }
    })
    .response
    .on_hover_text(tooltip(&before));
    if s != before
        && let Err(e) = core.set_play_clients(s)
    {
        core.log.warn("editor", e.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_says_how_many_clients_join() {
        let none = PlayClientSettings::default();
        assert_eq!(button_text(&none), icons::GLOBE);
        assert!(tooltip(&none).contains("Play with clients"));
        let two = PlayClientSettings {
            count: 2,
            windows: true,
            conditions: Some(bad_network()),
        };
        assert!(button_text(&two).ends_with(" 2"));
        let tip = tooltip(&two);
        assert!(
            tip.contains("2 client windows") && tip.contains("bad network"),
            "{tip}"
        );
    }

    #[test]
    fn the_bad_network_is_accepted_by_the_core() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let s = PlayClientSettings {
            count: MAX_PLAY_CLIENTS.min(3),
            windows: false,
            conditions: Some(bad_network()),
        };
        core.set_play_clients(s).unwrap();
        assert_eq!(core.play_clients(), s);
    }
}
