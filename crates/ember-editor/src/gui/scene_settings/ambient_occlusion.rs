//! Ambient Occlusion: screen-space contact darkening in creases and
//! corners.

use egui::Ui;

use super::super::icons;
use super::super::prop_rows;
use super::super::theme::PALETTE;
use super::section::{Section, SectionCtx};

/// The note on top of the card, while Screen-space GI is on.
pub const REPLACED: &str =
    "Screen-space GI is on and replaces this: its rays that miss are the occlusion.";
/// The note while it is off (the same space, so ticking SSGI below moves
/// nothing).
pub const REPLACEABLE: &str =
    "Screen-space GI replaces this while it is on: its rays that miss are the occlusion.";

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let replaced = ctx.settings.environment.ssgi.enabled && ctx.settings.environment.ssao.enabled;
    let note = if replaced {
        (REPLACED, PALETTE.warning)
    } else {
        (REPLACEABLE, PALETTE.text_faint)
    };
    prop_rows::reserved_note(
        u,
        Some(note),
        &[REPLACED, REPLACEABLE],
        egui::TextStyle::Small,
    );
    let d = &ctx.defaults.environment.ssao;
    let a = &mut ctx.settings.environment.ssao;
    let mut c = false;
    c |= prop_rows::log_slider(
        u,
        "Radius",
        "How far occlusion reaches from a surface, in metres. Small values darken only tight creases, large ones whole corners.",
        &mut a.radius,
        d.radius,
        0.01..=10.0,
        " m",
        2,
    );
    c |= prop_rows::slider(
        u,
        "Intensity",
        "Darkness of the occlusion (an exponent: 1 is physically plausible, higher is darker).",
        &mut a.intensity,
        d.intensity,
        0.0..=4.0,
        "",
    );
    c |= prop_rows::slider(
        u,
        "Direct lighting",
        "How much of the occlusion also darkens light from lamps and the sun (0 = ambient light only, the physically correct choice; 1 = all light).",
        &mut a.direct_lighting,
        d.direct_lighting,
        0.0..=1.0,
        "",
    );
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "ambient_occlusion",
    title: "Ambient Occlusion",
    icon: icons::CIRCLE_HALF,
    keywords: "post-processing postprocessing ambient occlusion ssao ao occlusion contact shadows radius intensity",
    owns: &["environment.ssao"],
    enabled: Some(|s| &mut s.environment.ssao.enabled),
    default_open: false,
    body,
};
