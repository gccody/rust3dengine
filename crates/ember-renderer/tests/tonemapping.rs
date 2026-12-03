//! GPU test of the hue-preserving tonemapper: a bright saturated emissive wall keeps its
//! hue, where ACES turns it yellow-white, and the shader matches its CPU reference
//! (`color::hue_preserving_tonemap`). Skips without a GPU adapter.

mod common;

use common::{draw, plain_settings, render, setup};
use ember_renderer::color::hue_preserving_tonemap;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::{CameraDesc, FrameDesc, MaterialParams, MeshData, Tonemapper};

/// The mean sRGB colour (0-255) of an emissive wall of `radiance` filling the view.
fn wall_color(tonemapper: Tonemapper, radiance: Vec3) -> Option<Vec3> {
    let (ctx, mut renderer) = setup()?;
    let mut settings = plain_settings();
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    settings.ibl_intensity = 0.0;
    settings.tonemapper = tonemapper;
    let wall = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(50.0), 0));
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
    renderer.destroy_mesh(wall);
    Some(img.mean_rgb(16, 16, 3))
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
