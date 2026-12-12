//! Sky & Ambient Light: presets (Day, Sunset, Night, Overcast, Space,
//! Studio), how the sky is made (physical and following the sun, one sky
//! colour, a gradient, an environment map), its brightness, the image-based
//! (ambient) light it gives (strength, tint and the clamp that keeps an
//! HDRI's sun out of it), the flat ambient light, and the background.

use egui::Ui;
use ember_runtime::core::atmosphere::PhysicalSky;
use ember_runtime::core::scene::{
    AUTO_IBL_MAX_RADIANCE, EnvironmentSettings, MAX_FLAT_AMBIENT_INTENSITY, MAX_IBL_RADIANCE,
    MIN_IBL_RADIANCE, SkyGradient,
};

use super::super::icons;
use super::super::prop_rows;
use super::super::reflect;
use super::super::simple_mode;
use super::super::widgets;
use super::section::{PanelAction, Section, SectionCtx};
use crate::core::SkyPreset;

/// Background choices (`show_skybox`).
const BACKGROUNDS: [(bool, &str, &str); 2] = [
    (true, "Sky", "Draw the environment behind everything."),
    (
        false,
        "Solid colour",
        "Draw a flat colour behind everything; the environment still lights the scene.",
    ),
];

/// How the scene's sky is made (the "Sky" row).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkyMode {
    /// Ember's default blue gradient.
    Default,
    /// Computed from the sun ([`PhysicalSky`]).
    Physical,
    /// One colour, the rest derived ([`SkyGradient::from_sky_color`]).
    SkyColour,
    /// Four colours and two curves ([`SkyGradient`]).
    Gradient,
    /// An HDRI environment map.
    Map,
}

/// The sky choices, in menu order.
const SKY_MODES: [(SkyMode, &str, &str); 5] = [
    (
        SkyMode::Physical,
        "Physical",
        "Computed from the sun's direction like a real sky: blue by day, red at sunset, stars and the moon at night. Move the sun (Sun section) to change the time of day; the ambient light and the sun's colour follow.",
    ),
    (
        SkyMode::SkyColour,
        "Sky colour",
        "Pick one colour: the horizon and the ground follow it.",
    ),
    (
        SkyMode::Gradient,
        "Gradient",
        "Top, horizon and ground colours with their curves (Godot's ProceduralSkyMaterial).",
    ),
    (
        SkyMode::Map,
        "HDRI map",
        "An equirectangular .hdr photo of a sky.",
    ),
    (SkyMode::Default, "Default", "Ember's default blue sky."),
];

/// The sky mode `env` shows (`map_pending`: Environment map was chosen and
/// no file is picked yet).
pub fn sky_mode(env: &EnvironmentSettings, map_pending: bool) -> SkyMode {
    if env.hdri.is_some() || map_pending {
        SkyMode::Map
    } else if env.physical_sky.is_some() {
        SkyMode::Physical
    } else {
        match env.sky_gradient {
            Some(g) if g.is_sky_color() => SkyMode::SkyColour,
            Some(_) => SkyMode::Gradient,
            None => SkyMode::Default,
        }
    }
}

/// Switches `env` to `mode`, keeping what it can (a gradient becoming a
/// single colour keeps its top colour).
pub fn set_sky_mode(env: &mut EnvironmentSettings, mode: SkyMode) {
    if mode != SkyMode::Map {
        env.hdri = None;
    }
    match mode {
        SkyMode::Default => {
            env.physical_sky = None;
            env.sky_gradient = None;
        }
        SkyMode::Physical => {
            env.physical_sky = Some(env.physical_sky.unwrap_or_default());
        }
        SkyMode::SkyColour => {
            env.physical_sky = None;
            let g = env.sky_gradient.unwrap_or_default();
            env.sky_gradient = Some(SkyGradient::from_sky_color(g.top, g.energy));
        }
        SkyMode::Gradient => {
            env.physical_sky = None;
            env.sky_gradient = Some(env.sky_gradient.unwrap_or_default());
        }
        SkyMode::Map => {}
    }
}

/// The id of the "Environment map chosen, no file yet" flag.
fn map_pending_id() -> egui::Id {
    egui::Id::unique("ember_sky_map_pending")
}

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment;
    let env = &mut ctx.settings.environment;
    let mut c = false;
    preset_row(u, ctx.actions);
    let pending_id = map_pending_id();
    let pending = u.data(|m| m.get_temp::<bool>(pending_id)).unwrap_or(false) && env.hdri.is_none();
    let mut mode = sky_mode(env, pending);
    let before = mode;
    prop_rows::choice(
        u,
        "Sky",
        "How the sky is made. It also lights the scene (ambient light and reflections).",
        "scene_sky_mode",
        &mut mode,
        SkyMode::Default,
        &SKY_MODES,
    );
    if mode != before {
        set_sky_mode(env, mode);
        u.data_mut(|m| m.insert_temp(pending_id, mode == SkyMode::Map));
        c = true;
    }
    match mode {
        SkyMode::Map => {
            let (changed, reset) = prop_rows::prop(
                u,
                "Environment map",
                "An equirectangular .hdr image for the sky, ambient light and reflections.",
                env.hdri.is_some(),
                |u| reflect::asset_field(u, "scene_hdri", &mut env.hdri, &[".hdr"], ctx.fields),
            );
            if reset {
                env.hdri = None;
            }
            c |= changed || reset;
            c |= prop_rows::slider(
                u,
                "Rotation",
                "Turns the environment map around the vertical axis (moves the sun in the HDRI).",
                &mut env.hdri_rotation,
                d.hdri_rotation,
                -180.0..=180.0,
                "°",
            );
        }
        SkyMode::Physical => {
            if let Some(sky) = &mut env.physical_sky {
                c |= physical_rows(u, sky, ctx.sun.is_some());
            }
        }
        SkyMode::SkyColour => {
            if let Some(g) = &mut env.sky_gradient {
                let mut top = g.top;
                let mut energy = g.energy;
                let d = SkyGradient::default();
                let mut edited = prop_rows::color(
                    u,
                    "Sky colour",
                    "The colour straight up; the horizon is a paler band of it and the ground a darker, warmer shade.",
                    &mut top,
                    d.top,
                );
                edited |= prop_rows::slider(
                    u,
                    "Sky energy",
                    "Brightness of the sky.",
                    &mut energy,
                    d.energy,
                    0.0..=16.0,
                    "×",
                );
                if edited {
                    *g = SkyGradient::from_sky_color(top, energy);
                    c = true;
                }
            }
        }
        SkyMode::Gradient => {
            c |= gradient_rows(u, &mut env.sky_gradient);
        }
        SkyMode::Default => {}
    }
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
    if simple_mode::show_advanced(u, env.ibl_max_radiance == d.ibl_max_radiance) {
        c |= sun_clamp_rows(u, &mut env.ibl_max_radiance);
    }
    if simple_mode::show_advanced(
        u,
        env.flat_ambient_color == d.flat_ambient_color
            && env.flat_ambient_intensity == d.flat_ambient_intensity,
    ) {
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
    }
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

/// The preset buttons (see [`crate::core::SkyPreset`]).
fn preset_row(u: &mut Ui, actions: &mut Vec<PanelAction>) {
    u.horizontal_wrapped(|u| {
        u.spacing_mut().item_spacing.x = 4.0;
        u.label(
            egui::RichText::new("Presets")
                .small()
                .color(super::super::theme::PALETTE.text_dim),
        );
        for p in SkyPreset::ALL {
            if u.small_button(p.label())
                .on_hover_text(format!(
                    "{}\n\nSets the sky, the exposure and the sun (one undo step).",
                    p.description()
                ))
                .clicked()
            {
                actions.push(PanelAction::SkyPreset(p));
            }
        }
    });
}

/// The physical sky's rows. `has_sun`: the scene has a sun to follow.
fn physical_rows(u: &mut Ui, sky: &mut PhysicalSky, has_sun: bool) -> bool {
    let d = PhysicalSky::default();
    let mut c = false;
    if !has_sun {
        widgets::hint(
            u,
            "No sun in the scene: the sky is computed for a default sun. Create one in the Sun section to set the time of day.",
        );
    } else {
        widgets::hint(
            u,
            "Time of day: the Sun section's Elevation (negative = night).",
        );
    }
    c |= prop_rows::slider(
        u,
        "Air density",
        "Rayleigh scattering (1 = Earth): more is a deeper blue and redder sunsets, 0 is space.",
        &mut sky.air,
        d.air,
        0.0..=4.0,
        "×",
    );
    c |= prop_rows::log_slider_typed(
        u,
        "Haze",
        "Dust and moisture (Mie scattering): 1 a clear day, 5–10 hazy, 30+ overcast grey. Whitens the sky and spreads a glow around the sun.",
        &mut sky.haze,
        d.haze,
        0.0..=100.0,
        0.0..=100.0,
        "",
        2,
    );
    c |= prop_rows::slider(
        u,
        "Sun glow size",
        "How tightly haze gathers around the sun (0.99 a small bright halo, 0 spread evenly).",
        &mut sky.haze_anisotropy,
        d.haze_anisotropy,
        0.0..=0.99,
        "",
    );
    c |= prop_rows::color(
        u,
        "Ground colour",
        "The colour of the ground below the horizon (lit by the sun and the sky, so it darkens at night).",
        &mut sky.ground_color,
        d.ground_color,
    );
    c |= prop_rows::slider_typed(
        u,
        "Sky brightness",
        "Multiplies the sky (1 = physical).",
        &mut sky.intensity,
        d.intensity,
        0.0..=4.0,
        0.0..=100.0,
        "×",
    );
    c |= prop_rows::toggle(
        u,
        "Sun disk",
        "Draw the sun in the sky.",
        &mut sky.sun_disk,
        d.sun_disk,
    );
    u.add_enabled_ui(sky.sun_disk, |u| {
        c |= prop_rows::slider(
            u,
            "Sun size",
            "Drawn diameter of the sun in degrees (the real sun is 0.53°).",
            &mut sky.sun_size,
            d.sun_size,
            0.1..=10.0,
            "°",
        );
    });
    c |= prop_rows::toggle(
        u,
        "Sun light follows the sky",
        "The sun light is coloured and dimmed by the air it crosses: white at noon, orange at sunset, moonlight at night. Off: the sun keeps its own colour.",
        &mut sky.drive_sun,
        d.drive_sun,
    );
    prop_rows::subheading(u, "Night");
    c |= prop_rows::slider(
        u,
        "Stars",
        "Brightness of the stars once the sun is below the horizon (0 = none).",
        &mut sky.stars,
        d.stars,
        0.0..=10.0,
        "×",
    );
    c |= prop_rows::toggle(
        u,
        "Moon",
        "A full moon opposite the sun; with Sun light follows the sky, it lights the night.",
        &mut sky.moon,
        d.moon,
    );
    u.add_enabled_ui(sky.moon && sky.drive_sun, |u| {
        c |= prop_rows::slider(
            u,
            "Moonlight",
            "Strength of the moonlight relative to the sun's intensity.",
            &mut sky.moon_intensity,
            d.moon_intensity,
            0.0..=0.2,
            "×",
        );
    });
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "sky",
    title: "Sky & Ambient Light",
    icon: icons::SUN_HORIZON,
    keywords: "physical atmosphere sun sunset sunrise night stars moon day overcast space studio preset haze rayleigh mie gradient procedural sky colours colors top horizon ground curve hdri environment map ibl image based lighting rotation sky intensity tint ambient flat constant sun clamp radiance limit background clear colour color skybox",
    owns: &[
        "environment.hdri",
        "environment.hdri_rotation",
        "environment.sky_gradient",
        "environment.physical_sky",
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

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Vec3;

    #[test]
    fn the_sky_row_shows_and_switches_how_the_sky_is_made() {
        let mut env = EnvironmentSettings::default();
        assert_eq!(sky_mode(&env, false), SkyMode::Default);
        assert_eq!(
            sky_mode(&env, true),
            SkyMode::Map,
            "map chosen, no file yet"
        );
        set_sky_mode(&mut env, SkyMode::Physical);
        assert_eq!(env.physical_sky, Some(PhysicalSky::default()));
        assert_eq!(sky_mode(&env, false), SkyMode::Physical);
        // A gradient becoming one colour keeps its top colour.
        env.sky_gradient = Some(SkyGradient {
            top: Vec3::new(0.2, 0.3, 0.9),
            ..SkyGradient::default()
        });
        set_sky_mode(&mut env, SkyMode::SkyColour);
        assert_eq!(env.physical_sky, None);
        assert_eq!(sky_mode(&env, false), SkyMode::SkyColour);
        assert_eq!(env.sky_gradient.unwrap().top, Vec3::new(0.2, 0.3, 0.9));
        // Editing a gradient colour makes it a gradient.
        set_sky_mode(&mut env, SkyMode::Gradient);
        env.sky_gradient.as_mut().unwrap().ground_bottom = Vec3::ONE;
        assert_eq!(sky_mode(&env, false), SkyMode::Gradient);
        // An HDRI wins; choosing another sky clears it.
        env.hdri = Some("sky.hdr".into());
        assert_eq!(sky_mode(&env, false), SkyMode::Map);
        set_sky_mode(&mut env, SkyMode::Default);
        assert_eq!(
            (env.hdri.clone(), env.physical_sky, env.sky_gradient),
            (None, None, None)
        );
        // Every mode is offered.
        for (m, label, tip) in SKY_MODES {
            assert!(!label.is_empty() && !tip.is_empty(), "{m:?}");
        }
    }
}
