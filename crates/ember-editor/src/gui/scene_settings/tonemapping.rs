//! Tone Mapping: how the HDR image becomes display colours, with guidance
//! for the case technical artists hit first (bright saturated emissives
//! washing out to white under ACES).

use egui::Ui;
use ember_runtime::core::scene::Tonemapping;

use super::super::icons;
use super::super::prop_rows;
use super::super::theme::PALETTE;
use super::section::{Section, SectionCtx};

/// The tone mappers in menu order, with their explanations.
pub const TONEMAPPERS: [(Tonemapping, &str, &str); 5] = [
    (
        Tonemapping::Aces,
        "ACES (filmic)",
        "The film-like industry standard: rich contrast; very bright saturated colours shift towards white.",
    ),
    (
        Tonemapping::AgX,
        "AgX (neutral)",
        "Softer, more neutral highlights: bright colours desaturate gracefully instead of skewing in hue.",
    ),
    (
        Tonemapping::HuePreserving,
        "Hue-preserving",
        "ACES contrast with every colour's hue kept: glowing emissives, neon and fire stay saturated at any brightness.",
    ),
    (
        Tonemapping::TonyMcMapface,
        "Tony McMapface (neutral)",
        "Bevy's default: close to linear in the mid-tones, bright colours desaturate smoothly towards white without hue shifts.",
    ),
    (
        Tonemapping::None,
        "None (clamp)",
        "No curve: values above 1 clip. For UI-like or unlit looks and debugging.",
    ),
];

/// The explanation shown under the menu for the chosen tone mapper.
pub fn guidance(t: Tonemapping) -> &'static str {
    match t {
        Tonemapping::Aces => {
            "Bright saturated colours (an emissive of 10+) turn towards white under ACES. To keep them colourful use Hue-preserving or AgX, or lower the emissive strength or the exposure."
        }
        Tonemapping::AgX => {
            "AgX keeps highlights neutral; raise Saturation in Colour Grading for a punchier look."
        }
        Tonemapping::HuePreserving => {
            "Highlights keep their colour; extremely bright values still fade gently towards white."
        }
        Tonemapping::TonyMcMapface => {
            "A neutral look with soft highlights; very bright saturated colours fade towards white. Matches Bevy's default."
        }
        Tonemapping::None => {
            "Everything above 1 clips; set the exposure so nothing important does."
        }
    }
}

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let env = &mut ctx.settings.environment;
    let c = prop_rows::choice(
        u,
        "Tone mapper",
        "How the HDR scene is compressed into the display's range.",
        "scene_tonemapper",
        &mut env.tonemapping,
        ctx.defaults.environment.tonemapping,
        &TONEMAPPERS,
    );
    // The space of the longest explanation, so picking another tone
    // mapper never moves the cards below.
    let all: Vec<&str> = TONEMAPPERS.iter().map(|(t, _, _)| guidance(*t)).collect();
    prop_rows::reserved_note(
        u,
        Some((guidance(env.tonemapping), PALETTE.text_faint)),
        &all,
        egui::TextStyle::Body,
    );
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "tonemapping",
    title: "Tone Mapping",
    icon: icons::CIRCLE_HALF,
    keywords: "post-processing postprocessing tonemapper tonemapping aces agx hue preserving tony mcmapface bevy filmic clamp highlights emissive white",
    owns: &["environment.tonemapping"],
    enabled: None,
    default_open: true,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tone_mapper_is_offered_once_with_guidance() {
        for t in [
            Tonemapping::Aces,
            Tonemapping::AgX,
            Tonemapping::HuePreserving,
            Tonemapping::TonyMcMapface,
            Tonemapping::None,
        ] {
            assert_eq!(TONEMAPPERS.iter().filter(|(x, _, _)| *x == t).count(), 1);
            assert!(!guidance(t).is_empty());
        }
        assert_eq!(TONEMAPPERS[0].0, Tonemapping::default());
    }
}
