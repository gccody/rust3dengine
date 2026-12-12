//! Screen-space GI: one bounce of the light that is on screen (coloured
//! light bleeding off lit walls, light from emissive surfaces, moving objects
//! included), with no bake. It replaces Ambient Occlusion while on: its rays
//! that miss are the occlusion, and they take the irradiance volumes', the
//! reflection probes' or the sky's light instead, so the two kinds of GI
//! blend ray by ray. The hint below the rows points at the volumes for the
//! light the screen cannot show. Off by default.

use egui::{RichText, Ui};
use ember_runtime::core::lighting::LightingQuality;

use super::super::icons;
use super::super::prop_rows;
use super::super::theme::PALETTE;
use super::section::{Section, SectionCtx};

/// The quality presets, lowest first.
pub const QUALITIES: [(LightingQuality, &str, &str); 3] = [
    (
        LightingQuality::Low,
        "Low",
        "2 rays of 12 steps per half-resolution pixel: fastest, noisiest (leans on the accumulation).",
    ),
    (
        LightingQuality::Medium,
        "Medium",
        "4 rays of 16 steps per half-resolution pixel (the default).",
    ),
    (
        LightingQuality::High,
        "High",
        "8 rays of 24 steps per half-resolution pixel: the smoothest, finds thinner objects.",
    ),
];

/// The line under the rows: what fills in where the screen shows nothing,
/// and that SSAO is off while this is on.
pub fn hint(ssao_enabled: bool) -> String {
    let mut text = String::from(
        "Where rays leave the screen, irradiance volumes, reflection probes and the sky light the surface: \
         bake a volume (Baked Lighting) for light from off screen, or set its Update to Realtime for moving lights.",
    );
    if ssao_enabled {
        text.push_str(" Replaces Ambient Occlusion while on.");
    }
    text
}

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let ssao = ctx.settings.environment.ssao.enabled;
    let d = &ctx.defaults.environment.ssgi;
    let s = &mut ctx.settings.environment.ssgi;
    let mut c = false;
    c |= prop_rows::choice(
        u,
        "Quality",
        "Rays per pixel and steps per ray: Low is fastest and noisiest, High the smoothest.",
        "scene_ssgi_quality",
        &mut s.quality,
        d.quality,
        &QUALITIES,
    );
    c |= prop_rows::slider(
        u,
        "Intensity",
        "How much of the traced bounce replaces the volumes', probes' and sky's light (0 = off, 1 = all of it where rays hit).",
        &mut s.intensity,
        d.intensity,
        0.0..=1.0,
        "",
    );
    c |= prop_rows::log_slider_typed(
        u,
        "Max distance",
        "Longest ray, in metres: light from further away comes from the volumes and the sky.",
        &mut s.max_distance,
        d.max_distance,
        0.5..=50.0,
        0.1..=1000.0,
        " m",
        1,
    );
    c |= prop_rows::log_slider_typed(
        u,
        "Thickness",
        "How far, in metres, a ray may pass behind a surface and still hit it: larger closes gaps behind thin objects, smaller avoids light leaking through them.",
        &mut s.thickness,
        d.thickness,
        0.01..=5.0,
        0.001..=100.0,
        " m",
        2,
    );
    c |= prop_rows::toggle(
        u,
        "Accumulate frames",
        "Average the result over about 12 frames (reprojected, so the camera can move): much less noise; off, every frame stands alone.",
        &mut s.temporal,
        d.temporal,
    );
    c |= prop_rows::toggle(
        u,
        "Denoise",
        "Blur the result along surfaces (an edge-aware filter that keeps corners and silhouettes).",
        &mut s.denoise,
        d.denoise,
    );
    u.label(RichText::new(hint(ssao)).small().color(PALETTE.text_dim));
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "ssgi",
    title: "Screen-space GI",
    icon: icons::SPARKLE,
    keywords: "ssgi gi global illumination bounce indirect colour color bleeding dynamic realtime emissive diffuse",
    owns: &["environment.ssgi"],
    enabled: Some(|s| &mut s.environment.ssgi.enabled),
    default_open: false,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hint_mentions_ssao_only_when_it_is_replaced() {
        assert!(hint(true).contains("Replaces Ambient Occlusion"));
        assert!(!hint(false).contains("Ambient Occlusion"));
        assert!(hint(false).contains("Realtime"));
    }
}
