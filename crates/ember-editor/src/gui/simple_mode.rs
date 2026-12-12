//! The beginner "Simple" view of the Inspector and Scene Settings.
//!
//! A new user who adds a cube meets decal layers, double-sided shadows,
//! clearcoat, sheen, flat ambient light and lux before the colour they were
//! looking for. Unreal's Details panel answers this with "advanced"
//! properties folded away by default; Ember's Simple view does the same for
//! the whole inspector at once, a toggle in the Inspector header, the View
//! menu and the Preferences (`inspector_simple`, also `prefs.set` over RPC).
//! Each panel calls [`sync`] when it starts drawing.
//!
//! * Rows and groups only experts change are left out ([`show_advanced`]),
//!   but never one whose value differs from the default: a setting someone
//!   chose (or a template set) stays visible, so the Simple view never hides
//!   why an object looks the way it does. The inspector says how many rows it
//!   left out, with a button that shows them all.
//! * Some rows get plainer names ([`display_label`], e.g. "Main camera" for
//!   "Primary"). Only the text drawn changes: row ids, prefab override
//!   markers and mixed-value marks still key on the real label, so switching
//!   views keeps focus, typed text and overrides on the right field.
//! * Light intensities are typed in Ember units only (no lux / candela).
//! * Scene Settings puts the everyday sections first and folds the rest
//!   under "Advanced"; its Quick setup card (sky, time of day, fog,
//!   brightness) is shown in both views.
//!
//! The inspector's rows are drawn by functions that do not see the
//! preferences, so the panel mirrors the choice into egui memory once per
//! frame ([`sync`]) and the rows read it from there ([`is_simple`]).

use std::borrow::Cow;

use egui::{Context, Id, Ui};

const PREF_ID: &str = "ember_simple_inspector";
const HIDDEN_ID: &str = "ember_simple_hidden_rows";

/// Plainer names for rows in the Simple view: (label, simple label). Each
/// label names one kind of field wherever it appears (a camera's "Primary",
/// a material's "Base color"); generic labels such as "Clip", used by the
/// animation graph and the sequencer for other things, are left alone.
pub const FRIENDLY_LABELS: &[(&str, &str)] = &[
    ("Primary", "Main camera"),
    ("Near clip", "Nearest visible"),
    ("Far clip", "View distance"),
    ("Base color", "Colour"),
    ("Emissive", "Glow colour"),
    ("Alpha cutoff", "Cutout threshold"),
    ("Material asset", "Material file"),
    ("Gravity scale", "Gravity"),
    ("Center offset", "Offset"),
    ("Is trigger", "Trigger (no blocking)"),
    ("Spatial (3D)", "3D sound"),
    ("Play on start", "Play when the game starts"),
];

/// Mirrors the Simple-view preference into egui memory for the rows drawn
/// next and starts counting the rows they leave out. Each panel that uses
/// the Simple view calls it before drawing.
pub fn sync(ctx: &Context, simple: bool) {
    ctx.data_mut(|d| {
        d.insert_temp(Id::unique(PREF_ID), simple);
        d.insert_temp(Id::unique(HIDDEN_ID), 0usize);
    });
}

/// Whether the Simple view is on (as mirrored by [`sync`]).
pub fn is_simple(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::unique(PREF_ID)))
        .unwrap_or(false)
}

/// Whether an advanced row or group is drawn: always in the full view; in
/// the Simple view only when its value differs from the default
/// (`at_default` false). A row left out is counted for [`hidden_rows`].
pub fn show_advanced(u: &Ui, at_default: bool) -> bool {
    if !is_simple(u.ctx()) || !at_default || super::settings_search::reveals_advanced(u.ctx()) {
        return true;
    }
    u.ctx().data_mut(|d| {
        *d.get_temp_mut_or_default::<usize>(Id::unique(HIDDEN_ID)) += 1;
    });
    false
}

/// How many rows and groups [`show_advanced`] left out since [`sync`].
pub fn hidden_rows(ctx: &Context) -> usize {
    ctx.data(|d| d.get_temp::<usize>(Id::unique(HIDDEN_ID)))
        .unwrap_or(0)
}

/// The Simple view's name for a row label, if it has one.
pub fn friendly(label: &str) -> Option<&'static str> {
    FRIENDLY_LABELS
        .iter()
        .find(|(l, _)| *l == label)
        .map(|(_, f)| *f)
}

/// The text a row shows for `label`: its plainer name in the Simple view.
pub fn display_label<'a>(ctx: &Context, label: &'a str) -> Cow<'a, str> {
    match friendly(label) {
        Some(f) if is_simple(ctx) => Cow::Borrowed(f),
        _ => Cow::Borrowed(label),
    }
}

/// The footer under the inspector's cards in the Simple view: how many rows
/// it left out, and a button that switches to the full view. Returns true
/// when that button was clicked.
pub fn hidden_note(u: &mut Ui) -> bool {
    let n = hidden_rows(u.ctx());
    if !is_simple(u.ctx()) {
        return false;
    }
    let mut clicked = false;
    u.horizontal_wrapped(|u| {
        let text = match n {
            0 => "Simple view".to_string(),
            1 => "Simple view: 1 advanced setting hidden".to_string(),
            n => format!("Simple view: {n} advanced settings hidden"),
        };
        u.label(
            egui::RichText::new(text)
                .small()
                .color(super::theme::PALETTE.text_faint),
        );
        clicked = u
            .small_button("Show all")
            .on_hover_text("Switch the Inspector and Scene Settings to the full view (View ▸ Simple Inspector)")
            .clicked();
    });
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &Context, simple: bool, f: impl FnMut(&mut Ui)) {
        sync(ctx, simple);
        let mut out = ctx.run_ui(egui::RawInput::default(), f);
        out.textures_delta.clear();
    }

    #[test]
    fn advanced_rows_hide_only_at_their_default_in_the_simple_view() {
        let ctx = Context::default();
        let mut shown = Vec::new();
        frame(&ctx, false, |u| {
            shown.push(show_advanced(u, true));
            shown.push(show_advanced(u, false));
        });
        assert_eq!(shown, [true, true], "the full view shows everything");
        assert_eq!(hidden_rows(&ctx), 0);
        shown.clear();
        frame(&ctx, true, |u| {
            shown.push(show_advanced(u, true));
            shown.push(show_advanced(u, false));
            shown.push(show_advanced(u, true));
        });
        assert_eq!(shown, [false, true, false], "a value someone set stays");
        assert_eq!(hidden_rows(&ctx), 2);
        sync(&ctx, true);
        assert_eq!(hidden_rows(&ctx), 0, "the count starts again each frame");
    }

    #[test]
    fn friendly_names_apply_only_in_the_simple_view() {
        let ctx = Context::default();
        sync(&ctx, false);
        assert_eq!(display_label(&ctx, "Primary"), "Primary");
        sync(&ctx, true);
        assert_eq!(display_label(&ctx, "Primary"), "Main camera");
        assert_eq!(display_label(&ctx, "Roughness"), "Roughness");
    }

    #[test]
    fn friendly_names_are_unique_both_ways() {
        let mut from: Vec<&str> = FRIENDLY_LABELS.iter().map(|(l, _)| *l).collect();
        let mut to: Vec<&str> = FRIENDLY_LABELS.iter().map(|(_, f)| *f).collect();
        let n = from.len();
        from.sort_unstable();
        from.dedup();
        to.sort_unstable();
        to.dedup();
        assert_eq!((from.len(), to.len()), (n, n));
    }
}
