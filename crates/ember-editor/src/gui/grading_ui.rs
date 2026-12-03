//! The colour-grading controls, shared by the Scene Settings' Colour
//! Grading section and every post-process volume, so a grade reads and
//! behaves the same wherever it is authored.
//!
//! Rows are grouped the way colourists think (white balance, tone, colour
//! wheels, look-up table, lens), every value is a slider with its neutral
//! value as the reset target, and lift/gamma/gain are colour wheels (see
//! [`super::color_wheels`]) instead of three bare numbers each.

use egui::Ui;
use ember_runtime::core::lookdev::ColorGradingSettings;

use super::color_wheels;
use super::prop_rows::{self, subheading};

/// The grading rows. `lut` draws the look-up-table picker where one exists
/// (the scene's LUT asset; volumes only blend its strength) and returns
/// whether it changed. Returns true when anything changed.
pub fn grading_rows(
    u: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    g: &mut ColorGradingSettings,
    lut: impl FnOnce(&mut Ui) -> bool,
) -> bool {
    let d = ColorGradingSettings::default();
    let mut c = false;
    subheading(u, "White balance");
    c |= prop_rows::slider(
        u,
        "Temperature",
        "White balance: negative is cooler (bluer), positive warmer (more orange). 0 = neutral.",
        &mut g.temperature,
        d.temperature,
        -100.0..=100.0,
        "",
    );
    c |= prop_rows::slider(
        u,
        "Tint",
        "White balance: negative is greener, positive more magenta. 0 = neutral.",
        &mut g.tint,
        d.tint,
        -100.0..=100.0,
        "",
    );
    subheading(u, "Tone");
    c |= prop_rows::slider_typed(
        u,
        "Exposure offset",
        "Brightness offset in stops added to the scene exposure (+1 doubles the image). The slider covers ±5 EV; type up to ±10 EV.",
        &mut g.exposure_compensation,
        d.exposure_compensation,
        -5.0..=5.0,
        -10.0..=10.0,
        " EV",
    );
    c |= prop_rows::slider(
        u,
        "Contrast",
        "Contrast around middle grey (scene-linear). 1 = neutral.",
        &mut g.contrast,
        d.contrast,
        0.0..=2.0,
        "",
    );
    c |= prop_rows::slider(
        u,
        "Saturation",
        "0 = black and white, 1 = neutral, 2 = twice as colourful.",
        &mut g.saturation,
        d.saturation,
        0.0..=2.0,
        "",
    );
    subheading(u, "Colour wheels");
    c |= color_wheels::lift_gamma_gain(u, ("grading", salt), g);
    subheading(u, "Look-up table");
    c |= lut(u);
    c |= prop_rows::slider(
        u,
        "LUT strength",
        "Blend of the scene's colour look-up table (0 = off, 1 = full).",
        &mut g.lut_strength,
        d.lut_strength,
        0.0..=1.0,
        "",
    );
    subheading(u, "Lens");
    c |= prop_rows::slider(
        u,
        "Vignette",
        "Darkening of the image corners (0 = none).",
        &mut g.vignette_intensity,
        d.vignette_intensity,
        0.0..=1.0,
        "",
    );
    let vignette = g.vignette_intensity > 0.0;
    u.add_enabled_ui(vignette, |u| {
        c |= prop_rows::slider(
            u,
            "Vignette softness",
            "Width of the vignette's falloff (only with a vignette).",
            &mut g.vignette_smoothness,
            d.vignette_smoothness,
            0.01..=1.0,
            "",
        );
    });
    c |= prop_rows::slider(
        u,
        "Chromatic aberration",
        "Red and blue colour fringes towards the image edges, like a cheap lens.",
        &mut g.chromatic_aberration,
        d.chromatic_aberration,
        0.0..=1.0,
        "",
    );
    c |= prop_rows::slider(
        u,
        "Film grain",
        "Animated film grain.",
        &mut g.grain_intensity,
        d.grain_intensity,
        0.0..=1.0,
        "",
    );
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawing_a_custom_grade_changes_nothing() {
        let ctx = egui::Context::default();
        let mut g = ColorGradingSettings {
            temperature: 12.0,
            lift: glam::Vec3::new(0.0, 0.0, 0.02),
            gain: glam::Vec3::new(1.03, 1.0, 1.0),
            vignette_intensity: 0.0,
            ..ColorGradingSettings::default()
        };
        let before = g;
        let mut lut_called = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |u| {
                assert!(!grading_rows(u, "t", &mut g, |_| {
                    lut_called = true;
                    false
                }));
            });
        });
        out.textures_delta.clear();
        assert_eq!(g, before);
        assert!(lut_called, "the LUT picker is drawn in its group");
    }
}
