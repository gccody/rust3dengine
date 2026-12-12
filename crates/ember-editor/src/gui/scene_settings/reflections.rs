//! Screen-space reflections: smooth surfaces reflect what is on screen,
//! moving objects included. Where the screen does not show what a surface
//! reflects, reflection probes and the sky remain. Off by default.

use egui::Ui;
use ember_runtime::core::lighting::LightingQuality;

use super::super::icons;
use super::super::prop_rows;
use super::section::{Section, SectionCtx};

/// The quality presets, lowest first.
pub const QUALITIES: [(LightingQuality, &str, &str); 3] = [
    (
        LightingQuality::Low,
        "Low",
        "16 steps per reflection: fastest, misses thin objects.",
    ),
    (
        LightingQuality::Medium,
        "Medium",
        "32 steps per reflection (the default).",
    ),
    (
        LightingQuality::High,
        "High",
        "64 steps per reflection: the most accurate contacts.",
    ),
];

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment.ssr;
    let s = &mut ctx.settings.environment.ssr;
    let mut c = false;
    c |= prop_rows::choice(
        u,
        "Quality",
        "Ray-march steps of each reflection: Low is fastest, High finds thin objects.",
        "scene_ssr_quality",
        &mut s.quality,
        d.quality,
        &QUALITIES,
    );
    c |= prop_rows::slider(
        u,
        "Intensity",
        "How much the traced reflections replace the probe and sky reflections (0 = off).",
        &mut s.intensity,
        d.intensity,
        0.0..=1.0,
        "",
    );
    c |= prop_rows::slider(
        u,
        "Max roughness",
        "Rougher surfaces keep only the probe and sky reflections; traced reflections fade out approaching it.",
        &mut s.max_roughness,
        d.max_roughness,
        0.0..=1.0,
        "",
    );
    c |= prop_rows::log_slider_typed(
        u,
        "Max distance",
        "Longest reflection ray, in metres.",
        &mut s.max_distance,
        d.max_distance,
        1.0..=500.0,
        0.1..=10_000.0,
        " m",
        1,
    );
    c |= prop_rows::log_slider_typed(
        u,
        "Thickness",
        "How far, in metres, a ray may pass behind a surface and still hit it: larger closes gaps, smaller avoids smearing.",
        &mut s.thickness,
        d.thickness,
        0.01..=5.0,
        0.001..=1000.0,
        " m",
        2,
    );
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "ssr",
    title: "Screen-space Reflections",
    icon: icons::DROP,
    keywords: "post-processing postprocessing ssr reflections mirror glossy puddles wet floor roughness",
    owns: &["environment.ssr"],
    enabled: Some(|s| &mut s.environment.ssr.enabled),
    default_open: false,
    body,
};
