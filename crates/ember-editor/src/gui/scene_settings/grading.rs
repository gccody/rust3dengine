//! Colour Grading: the scene's base grade (white balance, tone, lift /
//! gamma / gain wheels, look-up table, lens effects). The rows are the same
//! as a post-process volume's ([`super::super::grading_ui`]); volumes blend
//! over this grade.

use egui::Ui;
use ember_runtime::core::scene::ColorLutInput;

use super::super::grading_ui;
use super::super::icons;
use super::super::prop_rows;
use super::super::reflect;
use super::section::{Section, SectionCtx};

/// What a LUT was made against, in menu order, with explanations.
pub const LUT_INPUTS: [(ColorLutInput, &str, &str); 2] = [
    (
        ColorLutInput::Display,
        "Display colours",
        "A grade on top of the tone mapper: made over a screenshot, or exported from a display-referred grade.",
    ),
    (
        ColorLutInput::AcesCct,
        "HDR scene (ACEScct)",
        "An HDR look that replaces the tone mapper: exported from an ACEScct timeline (Unity HDRP's External LUT convention). Its strength blends it with the tone mapper.",
    ),
];

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let env = &mut ctx.settings.environment;
    // The picker offers .cube tables and LUT strips only, not every image.
    let mut fields = reflect::FieldCtx {
        files: ctx.lut_files,
        dragging_asset: &mut *ctx.fields.dragging_asset,
        dragging_entities: &mut *ctx.fields.dragging_entities,
        entities: ctx.fields.entities,
    };
    let lut = &mut env.color_lut;
    let input = &mut env.color_lut_input;
    let default_input = ctx.defaults.environment.color_lut_input;
    grading_ui::grading_rows(u, "scene", &mut env.grading, |u| {
        let (changed, reset) = prop_rows::prop(
            u,
            "LUT",
            "A 3D colour look-up table: a .cube file or a PNG strip (size² × size pixels). Post-process volumes blend its strength.",
            lut.is_some(),
            |u| {
                reflect::asset_field(
                    u,
                    "scene_lut",
                    lut,
                    &[".cube", ".png", ".jpg", ".jpeg"],
                    &mut fields,
                )
            },
        );
        if reset {
            *lut = None;
        }
        let has_lut = lut.is_some();
        let picked = u
            .add_enabled_ui(has_lut, |u| {
                prop_rows::choice(
                    u,
                    "LUT input",
                    "What the LUT was made against: display colours (applied after the tone mapper) or the HDR scene in ACEScct (replaces the tone mapper).",
                    "scene_lut_input",
                    input,
                    default_input,
                    &LUT_INPUTS,
                )
            })
            .inner;
        changed || reset || picked
    })
}

/// The section.
pub const SECTION: Section = Section {
    id: "grading",
    title: "Colour Grading",
    icon: icons::PALETTE,
    keywords: "post-processing postprocessing color colour grading white balance temperature tint contrast saturation lift gamma gain wheels lut look up table hdr acescct cube vignette chromatic aberration grain lens exposure offset",
    owns: &[
        "environment.grading",
        "environment.color_lut",
        "environment.color_lut_input",
    ],
    enabled: None,
    default_open: false,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_lut_input_is_offered_once() {
        for i in [ColorLutInput::Display, ColorLutInput::AcesCct] {
            assert_eq!(LUT_INPUTS.iter().filter(|(x, _, _)| *x == i).count(), 1);
        }
        assert_eq!(LUT_INPUTS[0].0, ColorLutInput::default());
    }
}
