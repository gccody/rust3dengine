//! Fog: distance fog (linear or exponential) and exponential height fog.
//!
//! Rows that do not apply to the chosen mode stay visible but disabled, so
//! switching the mode never moves a row under the cursor.

use egui::Ui;
use ember_runtime::core::lookdev::FogMode;

use super::super::icons;
use super::super::prop_rows::{self, subheading};
use super::section::{Section, SectionCtx};

/// The fog falloff modes in menu order.
pub const FOG_MODES: [(FogMode, &str, &str); 3] = [
    (
        FogMode::Linear,
        "Linear",
        "Fog grows evenly from Start to End, where it is opaque. Easy to art-direct.",
    ),
    (
        FogMode::Exponential,
        "Exponential",
        "Fog thickens with distance like real haze: 1 − e^(−density·distance).",
    ),
    (
        FogMode::ExponentialSquared,
        "Exponential²",
        "Clear near the camera, then closing in quickly: 1 − e^(−(density·distance)²).",
    ),
];

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment.fog;
    let f = &mut ctx.settings.environment.fog;
    let mut c = false;
    c |= prop_rows::choice(
        u,
        "Mode",
        "How fog thickens with distance from the camera.",
        "scene_fog_mode",
        &mut f.mode,
        d.mode,
        &FOG_MODES,
    );
    c |= prop_rows::color(
        u,
        "Colour",
        "The fog's colour (linear RGB) where the sun does not light it.",
        &mut f.color,
        d.color,
    );
    let linear = f.mode == FogMode::Linear;
    u.add_enabled_ui(!linear, |u| {
        c |= prop_rows::log_slider(
            u,
            "Density",
            "How thick the fog is, per metre (exponential modes). 0.02 hides things about 150 m away; 0.2 about 15 m.",
            &mut f.density,
            d.density,
            0.0001..=1.0,
            " /m",
            4,
        );
    });
    let start_changed = prop_rows::drag(
        u,
        "Start",
        "Distance from the camera, in metres, where fog begins.",
        &mut f.start,
        d.start,
        0.5,
        0.0..=100_000.0,
        " m",
    );
    let mut end_changed = false;
    u.add_enabled_ui(linear, |u| {
        end_changed = prop_rows::drag(
            u,
            "End",
            "Distance where linear fog becomes opaque, in metres (Linear mode).",
            &mut f.end,
            d.end,
            0.5,
            0.0..=100_000.0,
            " m",
        );
    });
    // Keep start <= end for the side the user moved; a stored inverted pair
    // is shown as it is (displaying must never write the scene).
    if end_changed && f.end < f.start {
        f.start = f.end;
    } else if start_changed && f.end < f.start {
        f.end = f.start;
    }
    c |= start_changed || end_changed;
    c |= prop_rows::slider(
        u,
        "Max opacity",
        "The most the fog ever hides (1 = distant things vanish completely).",
        &mut f.max_opacity,
        d.max_opacity,
        0.0..=1.0,
        "",
    );
    c |= prop_rows::slider(
        u,
        "Fog on sky",
        "How much of the distance fog covers the sky (0 = clear sky above a foggy ground).",
        &mut f.sky_amount,
        d.sky_amount,
        0.0..=1.0,
        "",
    );
    c |= prop_rows::slider(
        u,
        "Sky colour blend",
        "Blends the fog colour towards the sky's colour in each direction, so the fog matches the horizon (0 = the fog colour only). Not the environment's Sky tint.",
        &mut f.sky_tint,
        d.sky_tint,
        0.0..=1.0,
        "",
    );
    c |= prop_rows::slider(
        u,
        "Sun scattering",
        "A glow in the fog towards the sun (forward scattering), tinted by the sun's colour.",
        &mut f.sun_scattering,
        d.sun_scattering,
        0.0..=4.0,
        "",
    );
    subheading(u, "Height fog");
    c |= prop_rows::toggle(
        u,
        "Height fog",
        "Add fog that pools near the ground and thins upwards (valleys, morning mist).",
        &mut f.height_fog,
        d.height_fog,
    );
    u.add_enabled_ui(f.height_fog, |u| {
        c |= prop_rows::drag(
            u,
            "Base height",
            "World height (Y, metres) where the height fog has its reference density.",
            &mut f.height,
            d.height,
            0.1,
            -100_000.0..=100_000.0,
            " m",
        );
        c |= prop_rows::log_slider(
            u,
            "Density",
            "Height fog thickness per metre at the base height.",
            &mut f.height_density,
            d.height_density,
            0.0001..=1.0,
            " /m",
            4,
        );
        c |= prop_rows::log_slider(
            u,
            "Falloff",
            "How quickly the height fog thins with altitude (per metre): 0.2 halves it about every 3.5 m.",
            &mut f.height_falloff,
            d.height_falloff,
            0.001..=10.0,
            " /m",
            3,
        );
    });
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "fog",
    title: "Fog",
    icon: icons::CLOUD,
    keywords: "fog haze mist atmosphere distance height density linear exponential start end sun scattering sky colour blend",
    owns: &["environment.fog"],
    enabled: Some(|s| &mut s.environment.fog.enabled),
    default_open: false,
    body,
};
