//! Sky & Ambient Light: the environment map, its rotation and brightness,
//! the procedural sky's colours when there is no map, the image-based
//! (ambient) light it gives (strength, tint and the clamp that keeps an
//! HDRI's sun out of it), the flat ambient light, and the background.

use egui::Ui;
use ember_runtime::core::scene::{
    AUTO_IBL_MAX_RADIANCE, MAX_FLAT_AMBIENT_INTENSITY, MAX_IBL_RADIANCE, MIN_IBL_RADIANCE,
    SkyGradient,
};

use super::super::icons;
use super::super::prop_rows;
use super::super::reflect;
use super::section::{Section, SectionCtx};

/// Background choices (`show_skybox`).
const BACKGROUNDS: [(bool, &str, &str); 2] = [
    (true, "Sky", "Draw the environment behind everything."),
    (
        false,
        "Solid colour",
        "Draw a flat colour behind everything; the environment still lights the scene.",
    ),
];

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment;
    let env = &mut ctx.settings.environment;
    let mut c = false;
    let (changed, reset) = prop_rows::prop(
        u,
        "Environment map",
        "An equirectangular .hdr image for the sky, ambient light and reflections. None uses the procedural sky.",
        env.hdri.is_some(),
        |u| reflect::asset_field(u, "scene_hdri", &mut env.hdri, &[".hdr"], ctx.fields),
    );
    if reset {
        env.hdri = None;
    }
    c |= changed || reset;
    u.add_enabled_ui(env.hdri.is_some(), |u| {
        c |= prop_rows::slider(
            u,
            "Rotation",
            "Turns the environment map around the vertical axis (moves the sun in the HDRI).",
            &mut env.hdri_rotation,
            d.hdri_rotation,
            -180.0..=180.0,
            "°",
        );
    });
    u.add_enabled_ui(env.hdri.is_none(), |u| {
        c |= gradient_rows(u, &mut env.sky_gradient);
    });
    c |= prop_rows::slider_typed(
        u,
        "Sky intensity",
        "Brightness of the visible sky relative to the ambient light (1 = as lit). The slider covers 0–4; type up to 16.",
        &mut env.sky_intensity,
        d.sky_intensity,
        0.0..=4.0,
        0.0..=16.0,
        "×",
    );
    c |= prop_rows::color(
        u,
        "Sky tint",
        "Colour multiplied into the sky and the ambient light it gives (white = unchanged).",
        &mut env.sky_tint,
        d.sky_tint,
    );
    c |= prop_rows::slider_typed(
        u,
        "Ambient intensity",
        "Strength of the light and reflections the environment gives the scene (image-based lighting). 0 = only lamps and the sun. The slider covers 0–4; type up to 16.",
        &mut env.ibl_intensity,
        d.ibl_intensity,
        0.0..=4.0,
        0.0..=16.0,
        "×",
    );
    c |= prop_rows::color(
        u,
        "Ambient tint",
        "Colour multiplied into the ambient light and reflections the environment gives, on top of the sky tint. The visible sky keeps its colour.",
        &mut env.ibl_tint,
        d.ibl_tint,
    );
    c |= sun_clamp_rows(u, &mut env.ibl_max_radiance);
    prop_rows::subheading(u, "Flat ambient light");
    c |= prop_rows::color(
        u,
        "Flat ambient colour",
        "Colour of a constant light arriving from every direction (Bevy's ambient light), independent of the sky.",
        &mut env.flat_ambient_color,
        d.flat_ambient_color,
    );
    c |= prop_rows::log_slider_typed(
        u,
        "Flat ambient intensity",
        "Brightness of the flat ambient light in light units (1 = 39,321.6 cd/m²; 0.002 is Bevy's default of 80 cd/m²). 0 = off. Lights every surface evenly, also where the sky cannot reach.",
        &mut env.flat_ambient_intensity,
        d.flat_ambient_intensity,
        0.0001..=1.0,
        0.0..=MAX_FLAT_AMBIENT_INTENSITY,
        "",
        5,
    );
    c |= prop_rows::choice(
        u,
        "Background",
        "What is drawn behind the scene.",
        "scene_background",
        &mut env.show_skybox,
        d.show_skybox,
        &BACKGROUNDS,
    );
    u.add_enabled_ui(!env.show_skybox, |u| {
        c |= prop_rows::color(
            u,
            "Solid colour",
            "The flat background colour, used when Background is Solid colour.",
            &mut env.clear_color,
            d.clear_color,
        );
    });
    c
}

/// The clamp on the sky radiance counted in the ambient light
/// (`ibl_max_radiance`): automatic, or a limit the user sets.
fn sun_clamp_rows(u: &mut Ui, limit: &mut Option<f32>) -> bool {
    let mut c = false;
    let mut automatic = limit.is_none();
    if prop_rows::toggle(
        u,
        "Automatic sun clamp",
        "On: with a directional light in the scene, the brightest parts of the sky (an HDRI's sun) are clamped out of the ambient light, because the light already represents the sun. Off: choose the limit yourself.",
        &mut automatic,
        true,
    ) {
        *limit = (!automatic).then_some(AUTO_IBL_MAX_RADIANCE);
        c = true;
    }
    if let Some(v) = limit {
        c |= prop_rows::log_slider_typed(
            u,
            "Ambient radiance limit",
            "Sky texels brighter than this are clamped in the ambient light and reflections (never in the visible sky). Raise it to keep an HDRI sun's warm bounce, as Godot does; the maximum does not clamp at all.",
            v,
            AUTO_IBL_MAX_RADIANCE,
            1.0..=MAX_IBL_RADIANCE,
            MIN_IBL_RADIANCE..=MAX_IBL_RADIANCE,
            "",
            1,
        );
    }
    c
}

/// The colours of the procedural sky (used without an environment map).
fn gradient_rows(u: &mut Ui, gradient: &mut Option<SkyGradient>) -> bool {
    let mut c = false;
    let mut custom = gradient.is_some();
    if prop_rows::toggle(
        u,
        "Custom sky colours",
        "Choose the colours of the procedural sky (Godot's ProceduralSkyMaterial). Off uses Ember's default blue sky.",
        &mut custom,
        false,
    ) {
        *gradient = custom.then(SkyGradient::default);
        c = true;
    }
    let Some(g) = gradient else { return c };
    let d = SkyGradient::default();
    c |= prop_rows::color(u, "Top", "Colour straight up.", &mut g.top, d.top);
    c |= prop_rows::color(
        u,
        "Horizon",
        "Colour at the horizon.",
        &mut g.horizon,
        d.horizon,
    );
    c |= prop_rows::slider(
        u,
        "Sky curve",
        "How fast the horizon colour gives way to the top colour (small = thin horizon band).",
        &mut g.curve,
        d.curve,
        0.001..=1.0,
        "",
    );
    c |= prop_rows::color(
        u,
        "Ground horizon",
        "Colour just below the horizon.",
        &mut g.ground_horizon,
        d.ground_horizon,
    );
    c |= prop_rows::color(
        u,
        "Ground",
        "Colour straight down.",
        &mut g.ground_bottom,
        d.ground_bottom,
    );
    c |= prop_rows::slider(
        u,
        "Ground curve",
        "How fast the ground horizon colour gives way to the ground colour.",
        &mut g.ground_curve,
        d.ground_curve,
        0.001..=1.0,
        "",
    );
    c |= prop_rows::slider(
        u,
        "Sky energy",
        "Brightness of the whole gradient.",
        &mut g.energy,
        d.energy,
        0.0..=16.0,
        "×",
    );
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "sky",
    title: "Sky & Ambient Light",
    icon: icons::SUN_HORIZON,
    keywords: "gradient procedural sky colours colors top horizon ground curve hdri environment map ibl image based lighting rotation sky intensity tint ambient flat constant sun clamp radiance limit background clear colour color skybox",
    owns: &[
        "environment.hdri",
        "environment.hdri_rotation",
        "environment.sky_gradient",
        "environment.sky_intensity",
        "environment.sky_tint",
        "environment.ibl_intensity",
        "environment.ibl_tint",
        "environment.ibl_max_radiance",
        "environment.flat_ambient_color",
        "environment.flat_ambient_intensity",
        "environment.show_skybox",
        "environment.clear_color",
    ],
    enabled: None,
    default_open: true,
    body,
};
