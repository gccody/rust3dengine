//! Volumetric fog: fog lit by the sun and the point and spot lights through
//! their shadows, which is what makes light shafts. It costs GPU time and
//! memory, so it is off by default and its quality is a dropdown of the
//! presets the renderer measures (see `docs/renderer.md`).

use egui::Ui;
use ember_runtime::core::lighting::LightingQuality;

use super::super::icons;
use super::super::prop_rows::{self, subheading};
use super::section::{Section, SectionCtx};

/// The quality presets, lowest first.
pub const QUALITIES: [(LightingQuality, &str, &str); 3] = [
    (
        LightingQuality::Low,
        "Low",
        "Coarse grid (16 px tiles, 32 slices): fastest, soft shafts.",
    ),
    (
        LightingQuality::Medium,
        "Medium",
        "16 px tiles, 64 slices (the default).",
    ),
    (
        LightingQuality::High,
        "High",
        "8 px tiles, 128 slices: the sharpest shafts. The grid is capped at 160 × 90 tiles (larger tiles above 1280 × 720), so it never takes more than about 42 MiB.",
    ),
];

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment.volumetric_fog;
    let f = &mut ctx.settings.environment.volumetric_fog;
    let mut c = false;
    c |= prop_rows::log_slider_typed(
        u,
        "Density",
        "How thick the fog is, per metre: 0.01 is a light haze, 0.1 a thick fog.",
        &mut f.density,
        d.density,
        0.001..=1.0,
        0.0..=10.0,
        "",
        3,
    );
    c |= prop_rows::color(
        u,
        "Color",
        "How much of the light reaching the fog it scatters, per channel (white scatters everything).",
        &mut f.albedo,
        d.albedo,
    );
    c |= prop_rows::slider(
        u,
        "Forward scattering",
        "0 scatters light evenly; towards 1 the fog glows mostly around lights seen through it, as real haze does.",
        &mut f.anisotropy,
        d.anisotropy,
        -0.95..=0.95,
        "",
    );
    c |= prop_rows::log_slider_typed(
        u,
        "Distance",
        "Fog is computed up to this distance from the camera, in metres; the distance fog covers what lies beyond. Shorter distances give sharper shafts.",
        &mut f.distance,
        d.distance,
        4.0..=1000.0,
        1.0..=10_000.0,
        " m",
        0,
    );
    c |= prop_rows::choice(
        u,
        "Quality",
        "Resolution of the fog grid: Low is fastest, High has the sharpest shafts.",
        "scene_vfog_quality",
        &mut f.quality,
        d.quality,
        &QUALITIES,
    );
    c |= prop_rows::toggle(
        u,
        "Temporal",
        "Blend with previous frames for smooth, noise-free shafts (fast-moving lights trail slightly).",
        &mut f.temporal,
        d.temporal,
    );
    subheading(u, "Height");
    c |= prop_rows::slider_typed(
        u,
        "Height falloff",
        "How fast the fog thins above its base height, per metre (0 = the same everywhere).",
        &mut f.height_falloff,
        d.height_falloff,
        0.0..=2.0,
        0.0..=10.0,
        "",
    );
    c |= prop_rows::drag(
        u,
        "Base height",
        "Below this height, in metres, the fog has its full density.",
        &mut f.base_height,
        d.base_height,
        0.1,
        -100_000.0..=100_000.0,
        " m",
    );
    subheading(u, "Light");
    c |= prop_rows::slider_typed(
        u,
        "Sunlight",
        "How much of the sun's light the fog scatters (the shafts).",
        &mut f.sun_intensity,
        d.sun_intensity,
        0.0..=8.0,
        0.0..=1000.0,
        "×",
    );
    c |= prop_rows::slider_typed(
        u,
        "Point & spot lights",
        "How much of the point and spot lights' light the fog scatters (glows and cones).",
        &mut f.local_light_intensity,
        d.local_light_intensity,
        0.0..=8.0,
        0.0..=1000.0,
        "×",
    );
    c |= prop_rows::slider_typed(
        u,
        "Ambient light",
        "How much of the sky's (or the irradiance volumes') light the fog scatters.",
        &mut f.ambient_intensity,
        d.ambient_intensity,
        0.0..=8.0,
        0.0..=1000.0,
        "×",
    );
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "volumetric_fog",
    title: "Volumetric Fog",
    icon: icons::CLOUD,
    keywords: "post-processing postprocessing light shafts god rays haze scattering froxel density anisotropy mist",
    owns: &["environment.volumetric_fog"],
    enabled: Some(|s| &mut s.environment.volumetric_fog.enabled),
    default_open: false,
    body,
};
