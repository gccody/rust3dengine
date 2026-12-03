//! Bloom: the glow around pixels brighter than the display can show.

use egui::Ui;

use super::super::icons;
use super::super::prop_rows;
use super::section::{Section, SectionCtx};

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment.bloom;
    let b = &mut ctx.settings.environment.bloom;
    let mut c = false;
    c |= prop_rows::log_slider_typed(
        u,
        "Threshold",
        "Scene brightness (after exposure) above which pixels start to glow. 1 = the brightest a display shows; lower values make more of the image bloom. The slider covers 0.05–50; type 0 (everything glows) up to 100.",
        &mut b.threshold,
        d.threshold,
        0.05..=50.0,
        0.0..=100.0,
        "",
        2,
    );
    c |= prop_rows::slider(
        u,
        "Intensity",
        "How strongly the glow is blended over the image.",
        &mut b.intensity,
        d.intensity,
        0.0..=1.0,
        "",
    );
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "bloom",
    title: "Bloom",
    icon: icons::SPARKLE,
    keywords: "glow threshold intensity highlights emissive",
    owns: &["environment.bloom"],
    enabled: Some(|s| &mut s.environment.bloom.enabled),
    default_open: false,
    body,
};
