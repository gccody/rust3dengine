//! End-to-end tests of editor workflows (the whole layout with real egui
//! events, see [`super::harness`]): the console's details pane, dialogs
//! taking the keyboard, the hierarchy following viewport picks.

use super::harness::Harness;
use super::state::Tab;

#[test]
fn a_cut_off_console_line_shows_in_full_in_the_details_pane() {
    let mut h = Harness::new();
    h.ui.focus_tab(Tab::Console);
    h.idle();
    let tail = "did `world.find` return nothing? Check the name in the hierarchy";
    for i in 0..40 {
        h.core.log.error(
            "scripts/game.spk",
            format!(
                "entity #10: runtime error: host function `entity.get_float` failed: \
                 invalid entity {i} ({tail}) at scripts/game.spk:30:18"
            ),
        );
    }
    h.idle();
    h.idle();
    // Forty errors with other values are one console line with a count.
    let rows = h.texts_containing("invalid entity");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(h.find("40").is_some(), "the count badge");
    let row = h.find_containing("invalid entity").unwrap();
    let panel = h.panel(&Tab::Console);
    assert!(row.max.x <= panel.max.x + 1.0, "cut to the panel width");
    assert!(row.height() < 24.0, "one line");
    h.click(row.center());
    h.idle();
    assert!(h.ui.console.selected.is_some());
    assert!(
        h.texts_containing(tail)
            .iter()
            .any(|t| t.contains("invalid entity 39")),
        "the details pane shows the whole latest message"
    );
    assert!(h.find_containing("40 times, values vary").is_some());
    // Wrap shows every row in full.
    h.ui.console.selected = None;
    h.ui.console.wrap = true;
    h.idle();
    h.idle();
    let row = h.find_containing("invalid entity").unwrap();
    assert!(row.height() > 24.0, "wrapped over several lines: {row:?}");
}
