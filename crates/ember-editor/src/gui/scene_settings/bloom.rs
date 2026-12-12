//! Bloom: the glow around pixels brighter than the display can show.

use egui::Ui;

use ember_runtime::core::scene::BLOOM_SIZE_RANGE;

use super::super::icons;
use super::super::prop_rows;
use super::super::reflect;
use super::section::{Section, SectionCtx};

/// Images a lens dirt texture can be.
const IMAGES: &[&str] = &[".png", ".jpg", ".jpeg"];

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment.bloom;
    let env = &mut ctx.settings.environment;
    let b = &mut env.bloom;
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
    c |= prop_rows::slider(
        u,
        "Size",
        "How far the glow spreads around bright pixels: low values keep a tight halo, high values a wide haze (the glow is blurred at ever coarser sizes; this weighs the wide ones). The total amount of glow stays the same.",
        &mut b.size,
        d.size,
        BLOOM_SIZE_RANGE.0..=BLOOM_SIZE_RANGE.1,
        "",
    );
    let (changed, reset) = prop_rows::prop(
        u,
        "Lens dirt",
        "A texture stretched over the view (smudges and dust on a camera lens, white on black) that lights up where the glow falls.",
        env.bloom_lens_dirt.is_some(),
        |u| {
            reflect::asset_field(
                u,
                "bloom_lens_dirt",
                &mut env.bloom_lens_dirt,
                IMAGES,
                ctx.fields,
            )
        },
    );
    if reset {
        env.bloom_lens_dirt = None;
    }
    c |= changed || reset;
    let b = &mut env.bloom;
    u.add_enabled_ui(env.bloom_lens_dirt.is_some(), |u| {
        c |= prop_rows::slider(
            u,
            "Dirt intensity",
            "How brightly the lens dirt shows where the glow falls (1 doubles the glow on its white parts).",
            &mut b.lens_dirt_intensity,
            d.lens_dirt_intensity,
            0.0..=10.0,
            "",
        );
    });
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "bloom",
    title: "Bloom",
    icon: icons::SPARKLE,
    keywords: "post-processing postprocessing glow threshold intensity highlights emissive size radius spread lens dirt",
    owns: &["environment.bloom", "environment.bloom_lens_dirt"],
    enabled: Some(|s| &mut s.environment.bloom.enabled),
    default_open: false,
    body,
};
