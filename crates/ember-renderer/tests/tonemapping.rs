//! GPU tests of the tone mappers and HDR LUTs: a bright saturated emissive wall keeps its
//! hue under hue-preserving tonemapping, where ACES turns it yellow-white; Tony McMapface
//! and HDR (ACEScct) LUTs match their CPU references (`color::hue_preserving_tonemap`,
//! `color::tony_mc_mapface`, `ColorLut::apply`), and the ACES curve baked into an HDR LUT
//! renders like the ACES tone mapper. Skips without a GPU adapter.

mod common;

use common::{draw, plain_settings, render, setup};
use ember_renderer::color::{aces_fitted, hue_preserving_tonemap, tony_mc_mapface};
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::lut::{acescct_from_linear, linear_from_acescct};
use ember_renderer::{
    CameraDesc, ColorLut, FrameDesc, LutInput, MaterialParams, MeshData, Tonemapper,
};

/// The mean sRGB colour (0-255) of an emissive wall of `radiance` filling the view.
fn wall_color(tonemapper: Tonemapper, radiance: Vec3) -> Option<Vec3> {
    wall_colors(tonemapper, None, 1.0, &[radiance]).map(|c| c[0])
}

/// [`wall_color`] for several radiances on one renderer, with an optional grading LUT at
/// `strength`.
fn wall_colors(
    tonemapper: Tonemapper,
    lut: Option<&ColorLut>,
    strength: f32,
    radiances: &[Vec3],
) -> Option<Vec<Vec3>> {
    let (ctx, mut renderer) = setup()?;
    renderer.set_color_lut(&ctx, lut);
    let mut settings = plain_settings();
    settings.grading.lut_strength = strength;
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    settings.ibl_intensity = 0.0;
    settings.tonemapper = tonemapper;
    let wall = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(50.0), 0));
    let mut colors = Vec::new();
    for &radiance in radiances {
        let material = MaterialParams {
            emissive: radiance,
            ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
        };
        let draws = [draw(
            wall,
            material,
            Mat4::from_rotation_translation(
                Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
                Vec3::new(0.0, 0.0, -5.0),
            ),
            false,
        )];
        let camera = CameraDesc::look_at(Vec3::ZERO, Vec3::NEG_Z, 0.8, 0.1, 100.0);
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(camera, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, 32, 32);
        colors.push(img.mean_rgb(16, 16, 3));
    }
    renderer.destroy_mesh(wall);
    Some(colors)
}

/// The 8-bit sRGB values of a display-linear colour.
fn srgb8(c: Vec3) -> Vec3 {
    Vec3::from_array(c.to_array().map(|v| srgb_encode(v.clamp(0.0, 1.0)) * 255.0))
}

fn assert_close(got: &[Vec3], want: &[Vec3], tolerance: f32, what: &str) {
    for (g, w) in got.iter().zip(want) {
        assert!(
            (*g - *w).abs().max_element() < tolerance,
            "{what}: rendered {g}, expected {w}"
        );
    }
}

/// Test radiances: black, a dark and a mid grey, a bright orange emissive, a saturated
/// blue, a very bright white.
const RADIANCES: [Vec3; 6] = [
    Vec3::ZERO,
    Vec3::splat(0.02),
    Vec3::splat(0.18),
    Vec3::new(20.0, 5.0, 0.5),
    Vec3::new(0.05, 0.1, 3.0),
    Vec3::splat(40.0),
];

#[test]
fn tony_mc_mapface_matches_its_lut() {
    let Some(tony) = wall_colors(Tonemapper::TonyMcMapface, None, 1.0, &RADIANCES) else {
        return;
    };
    let expected: Vec<Vec3> = RADIANCES
        .iter()
        .map(|r| srgb8(tony_mc_mapface(*r)))
        .collect();
    assert_close(&tony, &expected, 3.0, "Tony McMapface");
    // Middle grey stays close to linear; the bright orange desaturates towards white but
    // keeps red above green above blue (no hue skew to yellow-green).
    let grey = tony_mc_mapface(Vec3::splat(0.18)).x;
    assert!((0.13..0.2).contains(&grey), "{grey}");
    let orange = tony[3];
    assert!(orange.x > orange.y && orange.y > orange.z, "{orange}");
    assert!(tony[5].min_element() > 250.0, "bright white: {}", tony[5]);
}

/// The ACES tone mapper baked into an HDR (ACEScct) LUT of `size`³.
fn baked_aces(size: u32) -> ColorLut {
    let max = (size - 1) as f32;
    let mut entries = Vec::new();
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let cct = Vec3::new(r as f32, g as f32, b as f32) / max;
                let display = aces_fitted(linear_from_acescct(cct).max(Vec3::ZERO));
                entries.push(Vec3::from_array(display.to_array().map(srgb_encode)));
            }
        }
    }
    ColorLut::from_entries(size, entries)
        .expect("valid lut")
        .with_input(LutInput::AcesCct)
}

#[test]
fn hdr_luts_replace_the_tone_mapper() {
    let lut = baked_aces(65);
    // `None` underneath: the LUT alone has to compress the highlights.
    let Some(graded) = wall_colors(Tonemapper::None, Some(&lut), 1.0, &RADIANCES) else {
        return;
    };
    let aces = wall_colors(Tonemapper::Aces, None, 1.0, &RADIANCES).expect("second renderer");
    // The shader encodes like the CPU twin...
    let expected: Vec<Vec3> = RADIANCES.iter().map(|r| srgb8(lut.apply(*r))).collect();
    assert_close(&graded, &expected, 3.0, "HDR LUT vs CPU");
    // ...and a 65³ ACEScct LUT reproduces the curve it was baked from.
    assert_close(&graded, &aces, 4.0, "baked ACES vs ACES");
    assert!(
        graded[5].min_element() > 250.0,
        "highlights roll off, not clip"
    );
    // At half strength the LUT blends with the tone mapper underneath (in display values).
    let half = wall_colors(Tonemapper::None, Some(&lut), 0.5, &RADIANCES[2..3]).expect("third");
    let clamp = srgb8(Vec3::splat(0.18));
    let mid = (clamp + expected[2]) * 0.5;
    assert_close(&half, &[mid], 3.0, "half strength");
    // The encoding round-trips inside the gamut.
    for c in RADIANCES {
        let back = linear_from_acescct(acescct_from_linear(c));
        assert!(
            (back - c).abs().max_element() < 1e-3 * (1.0 + c.max_element()),
            "{c} {back}"
        );
    }
}

fn srgb_encode(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

#[test]
fn hue_preserving_tonemapping_keeps_bright_emissive_colours() {
    let orange = Vec3::new(20.0, 5.0, 0.5);
    let Some(aces) = wall_color(Tonemapper::Aces, orange) else {
        return;
    };
    let hue = wall_color(Tonemapper::HuePreserving, orange).expect("second render");
    // ACES: green climbs close to red (yellow-white). Hue-preserving: clearly orange.
    assert!(aces.y / aces.x > 0.9, "ACES {aces}");
    assert!(hue.y / hue.x < 0.75, "hue-preserving {hue}");
    assert!(hue.x > 240.0, "still at full brightness: {hue}");
    // The shader matches the CPU reference (within 8-bit rounding).
    let expected = hue_preserving_tonemap(orange)
        .to_array()
        .map(|c| srgb_encode(c) * 255.0);
    for (got, want) in hue.to_array().into_iter().zip(expected) {
        assert!((got - want).abs() < 3.0, "{hue} vs {expected:?}");
    }
}
