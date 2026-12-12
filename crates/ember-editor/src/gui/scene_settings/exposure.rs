//! Exposure: the camera exposure in stops (with the equivalent camera EV100
//! and the light-unit reference) and eye adaptation.

use egui::Ui;
use ember_runtime::core::lookdev::MAX_EXPOSURE_EV;

use super::super::icons;
use super::super::light_units;
use super::super::prop_rows::{self, subheading};
use super::super::widgets;
use super::section::{Section, SectionCtx};

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment;
    let env = &mut ctx.settings.environment;
    // Legacy exposure multipliers are migrated where settings enter the
    // editor (scene load, RPC, paste), never by drawing this row.
    let mut c = prop_rows::slider(
        u,
        "Exposure",
        "Image brightness in stops before tone mapping: +1 doubles it, −1 halves it. 0 EV is a camera at EV100 15 (a sunny day), the reference Ember's light units use; interiors lit by real-world lamps need about +8 EV. Grading's exposure offset and a camera's compensation add to it.",
        &mut env.exposure_ev,
        d.exposure_ev,
        -MAX_EXPOSURE_EV..=MAX_EXPOSURE_EV,
        " EV",
    );
    widgets::hint(u, &light_units::ev100_label(env.exposure_ev));
    subheading(u, "Eye adaptation");
    let a = &mut env.auto_exposure;
    let da = &d.auto_exposure;
    c |= prop_rows::toggle(
        u,
        "Auto exposure",
        "Adapt the exposure to the scene's brightness over time, like an eye entering a dark room. The Exposure above is then an offset.",
        &mut a.enabled,
        da.enabled,
    );
    u.add_enabled_ui(a.enabled, |u| {
        c |= prop_rows::min_max(
            u,
            "Metering range",
            "Darkest and brightest average scene brightness (EV) the adaptation follows; outside it the exposure stops adapting.",
            &mut a.min_ev,
            &mut a.max_ev,
            (da.min_ev, da.max_ev),
            -16.0..=16.0,
            " EV",
        );
        c |= prop_rows::slider(
            u,
            "Speed to bright",
            "How fast the exposure adapts when the scene gets brighter (per second).",
            &mut a.speed_up,
            da.speed_up,
            0.0..=20.0,
            "/s",
        );
        c |= prop_rows::slider(
            u,
            "Speed to dark",
            "How fast the exposure adapts when the scene gets darker (per second; eyes adapt to darkness slowly).",
            &mut a.speed_down,
            da.speed_down,
            0.0..=20.0,
            "/s",
        );
    });
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "exposure",
    title: "Exposure",
    icon: icons::CAMERA,
    keywords: "post-processing postprocessing ev ev100 stops brightness auto exposure eye adaptation metering speed camera",
    owns: &["environment.exposure_ev", "environment.auto_exposure"],
    enabled: None,
    default_open: true,
    body,
};
