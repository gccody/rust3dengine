//! GPU tests of projected box decals: colour inside the box only, sort order, angle fade on
//! steep surfaces, normal-only decals, frames with and without decals (placeholder buffer),
//! MSAA and hostile transforms. Every test skips without a GPU adapter.

mod common;

use common::{Image, draw, gray, ground, plain_settings, project, render, setup};
use ember_renderer::glam::{Mat4, Quat, Vec3, Vec4};
use ember_renderer::{
    CameraDesc, DecalDesc, DirectionalLightDesc, FrameDesc, GpuContext, RenderSettings, Renderer,
    Tonemapper,
};

const W: u32 = 96;
const H: u32 = 96;

fn settings() -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = Vec3::ZERO;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 8.0, 0.01), Vec3::ZERO, 0.9, 0.1, 50.0)
}

fn sun() -> DirectionalLightDesc {
    DirectionalLightDesc {
        direction: Vec3::new(0.2, -1.0, 0.1),
        color: Vec3::ONE,
        intensity: 2.0,
        cast_shadows: false,
    }
}

/// A `size`×`size` decal at `at` on the floor, projecting straight down (local +Z up).
fn floor_decal(at: Vec3, size: f32, color: Vec4) -> DecalDesc {
    DecalDesc {
        transform: Mat4::from_scale_rotation_translation(
            Vec3::new(size, size, 1.0),
            Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            at,
        ),
        color,
        ..DecalDesc::default()
    }
}

fn shoot(renderer: &mut Renderer, ctx: &GpuContext, decals: &[DecalDesc], samples: u32) -> Image {
    let floor = ground(renderer, ctx, 20.0);
    let draws = [draw(floor, gray(0.8, 0.8), Mat4::IDENTITY, false)];
    let mut s = settings();
    s.msaa_samples = samples;
    let frame = FrameDesc {
        draws: &draws,
        sun: Some(sun()),
        decals,
        ..FrameDesc::new(camera(), &s)
    };
    render(renderer, ctx, &frame, W, H)
}

fn px(img: &Image, at: Vec3) -> [u8; 4] {
    let (x, y) = project(&camera(), W, H, at);
    img.pixel(x, y)
}

fn reddish(p: [u8; 4]) -> bool {
    p[0] > 60 && p[1] < p[0] / 3 && p[2] < p[0] / 3
}

#[test]
fn decals_colour_the_surface_inside_their_box_only() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let reference = shoot(&mut renderer, &ctx, &[], 1);
    let red = floor_decal(Vec3::ZERO, 2.0, Vec4::new(1.0, 0.0, 0.0, 1.0));
    let img = shoot(&mut renderer, &ctx, &[red], 1);
    img.save("decal_red");
    assert_eq!(renderer.drawn_decal_count(), 1);
    assert!(reddish(px(&img, Vec3::ZERO)), "{:?}", px(&img, Vec3::ZERO));
    let outside = Vec3::new(3.0, 0.0, 0.0);
    assert_eq!(
        px(&img, outside),
        px(&reference, outside),
        "outside the box"
    );
    // Lit like the surface: the decal's red is the floor's lighting times red.
    let lit = px(&reference, Vec3::ZERO);
    assert!(px(&img, Vec3::ZERO)[0] >= lit[0].saturating_sub(10));

    // Back to no decals: the placeholder is bound and the image is the reference again.
    let again = shoot(&mut renderer, &ctx, &[], 1);
    assert_eq!(renderer.drawn_decal_count(), 0);
    assert_eq!(again.pixels, reference.pixels);

    // Half opacity mixes.
    let half = floor_decal(Vec3::ZERO, 2.0, Vec4::new(1.0, 0.0, 0.0, 0.5));
    let img = shoot(&mut renderer, &ctx, &[half], 1);
    let p = px(&img, Vec3::ZERO);
    assert!(p[1] > 20 && p[0] > p[1], "half-transparent decal: {p:?}");
}

#[test]
fn sort_order_layers_decals() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut red = floor_decal(Vec3::ZERO, 2.0, Vec4::new(1.0, 0.0, 0.0, 1.0));
    let mut blue = floor_decal(Vec3::ZERO, 2.0, Vec4::new(0.0, 0.0, 1.0, 1.0));
    red.sort = 1;
    blue.sort = 0;
    let img = shoot(&mut renderer, &ctx, &[red, blue], 1);
    assert!(reddish(px(&img, Vec3::ZERO)), "higher sort on top");
    red.sort = -1;
    let img = shoot(&mut renderer, &ctx, &[red, blue], 4);
    let p = px(&img, Vec3::ZERO);
    assert!(
        p[2] > 60 && u16::from(p[2]) > 3 * u16::from(p[0]),
        "blue on top now (with MSAA): {p:?}"
    );
}

#[test]
fn steep_surfaces_and_bad_transforms_are_skipped() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let reference = shoot(&mut renderer, &ctx, &[], 1);
    // Projected sideways (+Z along +X): the floor is parallel to the projection.
    let sideways = DecalDesc {
        transform: Mat4::from_scale_rotation_translation(
            Vec3::splat(2.0),
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            Vec3::ZERO,
        ),
        color: Vec4::new(1.0, 0.0, 0.0, 1.0),
        ..DecalDesc::default()
    };
    let mut nan = floor_decal(Vec3::ZERO, 2.0, Vec4::new(1.0, 0.0, 0.0, 1.0));
    nan.transform.w_axis.x = f32::NAN;
    let flat = DecalDesc {
        transform: Mat4::from_scale(Vec3::new(2.0, 0.0, 2.0)),
        ..nan
    };
    let img = shoot(&mut renderer, &ctx, &[sideways, nan, flat], 1);
    assert_eq!(
        renderer.drawn_decal_count(),
        1,
        "only the sideways decal is valid"
    );
    let p = px(&img, Vec3::ZERO);
    let r = px(&reference, Vec3::ZERO);
    assert!(
        p[0].abs_diff(r[0]) <= 2 && p[1].abs_diff(r[1]) <= 2,
        "{p:?} vs {r:?}"
    );

    // A mirrored transform still draws.
    let mut mirrored = floor_decal(Vec3::ZERO, 2.0, Vec4::new(1.0, 0.0, 0.0, 1.0));
    mirrored.transform *= Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    let img = shoot(&mut renderer, &ctx, &[mirrored], 1);
    assert!(reddish(px(&img, Vec3::ZERO)));
}

#[test]
fn normal_only_decals_change_shading_not_colour() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let reference = shoot(&mut renderer, &ctx, &[], 1);
    // A normal map tilted strongly to +X (away from the light's horizontal direction).
    let pixel = [230u8, 128, 160, 255];
    let normal = renderer
        .create_texture_rgba8(&ctx, 2, 2, &pixel.repeat(4), false)
        .unwrap();
    let dent = DecalDesc {
        normal_texture: Some(normal),
        normal_strength: 2.0,
        affect_color: false,
        ..floor_decal(Vec3::ZERO, 2.0, Vec4::ONE)
    };
    let img = shoot(&mut renderer, &ctx, &[dent], 1);
    let p = px(&img, Vec3::ZERO);
    let r = px(&reference, Vec3::ZERO);
    assert!(
        p[0].abs_diff(r[0]) > 5,
        "the tilted normal changes the lighting: {p:?} vs {r:?}"
    );
    assert!(
        p[0].abs_diff(p[1]) <= 3 && p[1].abs_diff(p[2]) <= 3,
        "still grey: {p:?}"
    );
}
