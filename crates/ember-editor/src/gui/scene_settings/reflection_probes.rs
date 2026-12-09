//! Reflection probes: the scene-wide budgets of the probe entities (each
//! probe's box, resolution and update mode are edited in the inspector).
//! How many probes a frame shades trades blending between nearby probes
//! against shading cost; the face budget caps how much of each frame the
//! dynamic (on-change and realtime) probes may spend refreshing.

use egui::Ui;
use ember_runtime::core::render_features::{MAX_FRAME_PROBES, MAX_PROBE_FACE_BUDGET};

use super::super::icons;
use super::super::prop_rows;
use super::section::{Section, SectionCtx};

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment.reflection_probes;
    let s = &mut ctx.settings.environment.reflection_probes;
    let mut c = false;
    c |= prop_rows::drag_u32(
        u,
        "Probes per frame",
        "Most reflection probes shaded at once: the most relevant visible ones (priority, then distance, then size). More lets more nearby probes blend; each costs the pixels inside its box a cubemap lookup and about 1.1 MB of GPU memory.",
        &mut s.max_per_frame,
        d.max_per_frame,
        1..=MAX_FRAME_PROBES,
    );
    c |= prop_rows::drag_u32(
        u,
        "Faces per frame",
        "Cube faces the On Change and Realtime probes render per frame together, served in turn (6 = one whole capture). Each face costs about a sixth of a capture; 0 pauses their refreshes.",
        &mut s.face_budget,
        d.face_budget,
        0..=MAX_PROBE_FACE_BUDGET,
    );
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "reflection_probes",
    title: "Reflection Probes",
    icon: icons::DROP,
    keywords: "reflection probes cubemap budget faces per frame realtime dynamic refresh",
    owns: &["environment.reflection_probes"],
    enabled: None,
    default_open: false,
    body,
};
