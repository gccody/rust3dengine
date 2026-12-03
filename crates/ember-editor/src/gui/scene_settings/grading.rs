//! Colour Grading: the scene's base grade (white balance, tone, lift /
//! gamma / gain wheels, look-up table, lens effects). The rows are the same
//! as a post-process volume's ([`super::super::grading_ui`]); volumes blend
//! over this grade.

use egui::Ui;

use super::super::grading_ui;
use super::super::icons;
use super::super::prop_rows;
use super::super::reflect;
use super::section::{Section, SectionCtx};

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let env = &mut ctx.settings.environment;
    let fields = &mut *ctx.fields;
    let lut = &mut env.color_lut;
    grading_ui::grading_rows(u, "scene", &mut env.grading, |u| {
        let (changed, reset) = prop_rows::prop(
            u,
            "LUT",
            "A 3D colour look-up table applied after the other grading: a .cube file or a PNG strip (size² × size pixels). Post-process volumes blend its strength.",
            lut.is_some(),
            |u| reflect::asset_field(u, "scene_lut", lut, &[".cube", ".png"], fields),
        );
        if reset {
            *lut = None;
        }
        changed || reset
    })
}

/// The section.
pub const SECTION: Section = Section {
    id: "grading",
    title: "Colour Grading",
    icon: icons::PALETTE,
    keywords: "color colour grading white balance temperature tint contrast saturation lift gamma gain wheels lut look up table vignette chromatic aberration grain lens exposure offset",
    owns: &["environment.grading", "environment.color_lut"],
    enabled: None,
    default_open: false,
    body,
};
