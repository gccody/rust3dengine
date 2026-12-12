//! GPU tests for alpha-blended and alpha-masked materials. Skip without an adapter.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::{
    AlphaMode, CameraDesc, DirectionalLightDesc, FrameDesc, MaterialParams, MeshData,
    RenderSettings, Tonemapper,
};

/// Unlit settings: no IBL, no sky, no post effects, linear clamp tonemapping.
fn flat_settings(background: Vec3) -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = background;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

/// A purely emissive (unlit) material with the given color and alpha.
fn glow(color: Vec3, alpha: f32, alpha_mode: AlphaMode) -> MaterialParams {
    MaterialParams {
        base_color: Vec4::new(0.0, 0.0, 0.0, alpha),
        emissive: color,
        alpha_mode,
        ..MaterialParams::default()
    }
}

/// A unit quad facing +Z at depth `z`.
fn quad_at(z: f32, size: f32) -> Mat4 {
    Mat4::from_scale_rotation_translation(
        Vec3::splat(size),
        Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
        Vec3::new(0.0, 0.0, z),
    )
}

fn front_camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 50.0)
}

#[test]
fn half_transparent_red_over_blue_is_purple() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let quad = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::ONE, 0));
    let settings = flat_settings(Vec3::new(0.0, 0.0, 1.0));
    let draws = [draw(
        quad,
        glow(Vec3::X, 0.5, AlphaMode::Blend),
        quad_at(0.0, 2.0),
        false,
    )];
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(front_camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    img.save("alpha_purple");
    // Linear 0.5 red + 0.5 blue, sRGB encoded: ~188.
    let p = img.pixel(32, 32);
    assert!(
        p[0].abs_diff(188) <= 3 && p[2].abs_diff(188) <= 3 && p[1] < 3,
        "{p:?}"
    );
    // Outside the quad the background is untouched.
    assert_eq!(img.pixel(1, 1)[..3], [0, 0, 255]);

    // The same material as Opaque ignores alpha (alpha < 1 does not switch modes).
    let opaque = [draw(
        quad,
        glow(Vec3::X, 0.5, AlphaMode::Opaque),
        quad_at(0.0, 2.0),
        false,
    )];
    let frame = FrameDesc {
        draws: &opaque,
        ..FrameDesc::new(front_camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    assert_eq!(img.pixel(32, 32)[..3], [255, 0, 0]);
}

#[test]
fn overlapping_transparent_quads_blend_back_to_front() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let quad = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::ONE, 0));
    let settings = flat_settings(Vec3::ZERO);
    let near = draw(
        quad,
        glow(Vec3::Y, 0.5, AlphaMode::Blend),
        quad_at(0.5, 2.0),
        false,
    );
    let far = draw(
        quad,
        glow(Vec3::X, 0.5, AlphaMode::Blend),
        quad_at(-0.5, 2.0),
        false,
    );
    let mut images = Vec::new();
    // Submission order must not matter: the renderer sorts by camera distance.
    for draws in [[near, far], [far, near]] {
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(front_camera(), &settings)
        };
        images.push(render(&mut renderer, &ctx, &frame, 64, 64));
    }
    images[0].save("alpha_order");
    assert_eq!(images[0].pixels, images[1].pixels);
    // Back to front: green * 0.5 + (red * 0.5) * 0.5 = (0.25, 0.5, 0) linear.
    let p = images[0].pixel(32, 32);
    assert!(p[1] > p[0] + 40, "near (green) layer must be on top: {p:?}");
    assert!(p[0].abs_diff(137) <= 4 && p[1].abs_diff(188) <= 4, "{p:?}");
}

/// Floor plus a slab above it lit straight from above; returns floor luma under the slab.
fn shadow_under(alpha: f32, mode: AlphaMode) -> Option<(f32, f32, f32)> {
    let (ctx, mut renderer) = setup()?;
    let floor = ground(&mut renderer, &ctx, 20.0);
    let slab = renderer.create_mesh(&ctx, &MeshData::cuboid(Vec3::new(1.5, 0.1, 1.5)));
    let mut settings = plain_settings();
    settings.shadows.enabled = true;
    let material = MaterialParams {
        base_color: Vec4::new(0.8, 0.8, 0.8, alpha),
        alpha_mode: mode,
        ..MaterialParams::default()
    };
    let draws = [
        draw(floor, gray(0.7, 0.9), Mat4::IDENTITY, true),
        draw(
            slab,
            material,
            Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
            true,
        ),
    ];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::NEG_Y,
            color: Vec3::ONE,
            intensity: 4.0,
            cast_shadows: true,
            ..Default::default()
        }),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (160, 120);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save(&format!("alpha_shadow_{mode:?}_{alpha}"));
    let (xs, ys) = project(&camera, w, h, Vec3::new(0.0, 0.0, 0.5));
    let (xl, yl) = project(&camera, w, h, Vec3::new(3.0, 0.0, 0.5));
    let (xo, yo) = project(&camera, w, h, Vec3::new(0.0, 1.55, 0.0));
    Some((
        img.mean_luma(xs, ys, 2),
        img.mean_luma(xl, yl, 2),
        img.mean_luma(xo, yo, 1),
    ))
}

#[test]
fn blended_surfaces_cast_no_shadow_but_masked_ones_do() {
    let Some((blend_floor, lit, _)) = shadow_under(0.5, AlphaMode::Blend) else {
        return;
    };
    let Some((mask_floor, _, _)) = shadow_under(1.0, AlphaMode::Mask(0.5)) else {
        return;
    };
    let Some((cut_floor, _, cut_top)) = shadow_under(0.2, AlphaMode::Mask(0.5)) else {
        return;
    };
    let Some((_, _, floor_top)) = shadow_under(0.0, AlphaMode::Blend) else {
        return;
    };
    assert!(
        (blend_floor - lit).abs() < 4.0,
        "blend: {blend_floor} vs lit {lit}"
    );
    assert!(mask_floor < lit - 40.0, "mask: {mask_floor} vs lit {lit}");
    // Below the cutoff the masked slab disappears entirely: no shadow, floor visible.
    assert!(
        (cut_floor - lit).abs() < 4.0,
        "cut out: {cut_floor} vs lit {lit}"
    );
    assert!(
        (cut_top - floor_top).abs() < 4.0,
        "cut-out slab invisible: {cut_top} vs {floor_top}"
    );
}

#[test]
fn opaque_wall_hides_transparent_quad_behind_it() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let quad = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::ONE, 0));
    let settings = flat_settings(Vec3::ZERO);
    let wall = draw(
        quad,
        glow(Vec3::new(0.0, 0.0, 0.6), 1.0, AlphaMode::Opaque),
        quad_at(0.5, 1.0),
        false,
    );
    let ghost = draw(
        quad,
        glow(Vec3::X, 0.7, AlphaMode::Blend),
        quad_at(-0.5, 3.0),
        false,
    );
    let mut images = Vec::new();
    for draws in [vec![wall], vec![ghost, wall]] {
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(front_camera(), &settings)
        };
        images.push(render(&mut renderer, &ctx, &frame, 64, 64));
    }
    images[1].save("alpha_behind_wall");
    // Behind the wall: identical to the wall alone (depth test on).
    assert_eq!(images[1].pixel(32, 32), images[0].pixel(32, 32));
    // Beside the wall the ghost is visible.
    assert!(images[1].pixel(8, 32)[0] > 150 && images[0].pixel(8, 32)[0] == 0);

    // A transparent quad in front of the wall blends over it, and does not write depth:
    // an opaque object behind it drawn later still shows through.
    let front_ghost = draw(
        quad,
        glow(Vec3::X, 0.5, AlphaMode::Blend),
        quad_at(1.0, 3.0),
        false,
    );
    let draws = [front_ghost, wall];
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(front_camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    let p = img.pixel(32, 32);
    assert!(p[0] > 150 && p[2] > 100, "red over blue wall: {p:?}");
}

#[test]
fn emissive_transparent_surfaces_still_bloom() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.4, 32, 16));
    let mut results = Vec::new();
    for bloom in [false, true] {
        let mut settings = flat_settings(Vec3::ZERO);
        settings.bloom.enabled = bloom;
        settings.bloom.intensity = 0.5;
        settings.tonemapper = Tonemapper::Aces;
        let draws = [draw(
            sphere,
            MaterialParams {
                emissive_strength: 40.0,
                ..glow(Vec3::new(1.0, 0.5, 0.1), 0.5, AlphaMode::Blend)
            },
            Mat4::IDENTITY,
            false,
        )];
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(front_camera(), &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, 96, 96);
        img.save(&format!("alpha_bloom_{bloom}"));
        results.push(img.mean_luma(48, 20, 1));
    }
    assert!(
        results[1] > results[0] + 10.0,
        "glow around a transparent emitter: {results:?}"
    );
}
