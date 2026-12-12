//! Anti-aliasing: multisampling and FXAA.
//!
//! MSAA offers only the sample counts the renderer supports (a dropdown, so
//! "3 samples" cannot be entered; see [`MSAA_OPTIONS`]).

use egui::Ui;

use super::super::icons;
use super::super::prop_rows;
use super::section::{Section, SectionCtx};

/// The MSAA sample counts offered (the renderer supports exactly these).
pub const MSAA_OPTIONS: [(u32, &str, &str); 4] = [
    (
        1,
        "Off",
        "No multisampling (cheapest; use FXAA for smooth edges).",
    ),
    (2, "2×", "Two samples per pixel."),
    (
        4,
        "4×",
        "Four samples per pixel: smooth geometry edges at a moderate cost.",
    ),
    (8, "8×", "Eight samples per pixel (the most expensive)."),
];

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment;
    let env = &mut ctx.settings.environment;
    let mut c = false;
    c |= prop_rows::choice(
        u,
        "MSAA",
        "Multisample anti-aliasing: smooths the edges of geometry by shading several samples per pixel. Costs memory and fill rate; does not smooth texture or shader aliasing.",
        "scene_msaa",
        &mut env.msaa_samples,
        d.msaa_samples,
        &MSAA_OPTIONS,
    );
    c |= prop_rows::toggle(
        u,
        "FXAA",
        "Fast approximate anti-aliasing: a cheap post-process that softens every edge, including textures and shading. Slightly blurs fine detail.",
        &mut env.fxaa,
        d.fxaa,
    );
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "anti_aliasing",
    title: "Anti-aliasing",
    icon: icons::POLYGON,
    keywords: "post-processing postprocessing msaa fxaa aa samples multisample jaggies edges smoothing",
    owns: &["environment.msaa_samples", "environment.fxaa"],
    enabled: None,
    default_open: false,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::scene::EnvironmentSettings;

    #[test]
    fn msaa_offers_exactly_the_supported_counts() {
        let counts: Vec<u32> = MSAA_OPTIONS.iter().map(|(n, _, _)| *n).collect();
        assert_eq!(counts, [1, 2, 4, 8]);
        for n in counts {
            assert!(ember_runtime::core::scene::is_valid_msaa(n));
        }
        assert!(!ember_runtime::core::scene::is_valid_msaa(3));
        assert!(
            MSAA_OPTIONS
                .iter()
                .any(|(n, _, _)| *n == EnvironmentSettings::default().msaa_samples)
        );
    }
}
