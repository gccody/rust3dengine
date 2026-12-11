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
        ..Default::default()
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

/// Where the ray through the centre of pixel (`x`, `y`) meets the floor (y = 0).
fn floor_at_pixel(x: u32, y: u32) -> Vec3 {
    let cam = camera();
    let inverse = (cam.projection(W as f32 / H as f32) * cam.view).inverse();
    let ndc_x = (x as f32 + 0.5) / W as f32 * 2.0 - 1.0;
    let ndc_y = 1.0 - (y as f32 + 0.5) / H as f32 * 2.0;
    let near = inverse.project_point3(Vec3::new(ndc_x, ndc_y, 1.0));
    let far = inverse.project_point3(Vec3::new(ndc_x, ndc_y, 0.5));
    let t = near.y / (near.y - far.y);
    near + (far - near) * t
}

#[test]
fn decal_edges_are_sampled_at_pixel_centres() {
    // Regression: the decal pass added half a pixel to the fragment position (which is
    // already the pixel centre), so it reconstructed the surface one half pixel off and
    // shifted every decal edge. Put the box's right edge 0.3 px beyond the centre of one
    // column: that column is inside, the next one outside, on every row.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let column = W / 2 + 10;
    let row = H / 2;
    let centre = floor_at_pixel(column, row);
    let pixel = floor_at_pixel(column + 1, row).x - centre.x;
    assert!(pixel > 0.0);
    let edge = centre.x + 0.3 * pixel;
    let decal = floor_decal(
        Vec3::new(edge - 1.0, 0.0, 0.0),
        2.0,
        Vec4::new(1.0, 0.0, 0.0, 1.0),
    );
    let img = shoot(&mut renderer, &ctx, &[decal], 1);
    img.save("decal_edge");
    let mut inside = 0;
    let mut outside = 0;
    for y in row - 5..row + 5 {
        inside += usize::from(reddish(img.pixel(column, y)));
        outside += usize::from(!reddish(img.pixel(column + 1, y)));
    }
    assert_eq!((inside, outside), (10, 10), "edge column misplaced");
}

#[test]
fn cull_masks_limit_decals_to_matching_layers() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // Two floor halves: the left one on layer 1 (the default), the right one on layers 2
    // and 8.
    let half = renderer.create_mesh(
        &ctx,
        &ember_renderer::MeshData::plane(glam::Vec2::new(10.0, 20.0), 0),
    );
    let left = draw(
        half,
        gray(0.8, 0.8),
        Mat4::from_translation(Vec3::new(-5.0, 0.0, 0.0)),
        false,
    );
    let mut right = draw(
        half,
        gray(0.8, 0.8),
        Mat4::from_translation(Vec3::new(5.0, 0.0, 0.0)),
        false,
    );
    right.decal_layers = 0b1000_0010;
    let draws = [left, right];
    let s = settings();
    let shoot = |renderer: &mut Renderer, mask: u8| {
        let mut red = floor_decal(Vec3::ZERO, 4.0, Vec4::new(1.0, 0.0, 0.0, 1.0));
        red.cull_mask = mask;
        let decals = [red];
        let frame = FrameDesc {
            draws: &draws,
            sun: Some(sun()),
            decals: &decals,
            ..FrameDesc::new(camera(), &s)
        };
        render(renderer, &ctx, &frame, W, H)
    };
    let (l, r) = (Vec3::new(-1.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0));
    let all = shoot(&mut renderer, u8::MAX);
    assert!(
        reddish(px(&all, l)) && reddish(px(&all, r)),
        "the default mask paints every layer"
    );
    let first = shoot(&mut renderer, 0b1);
    first.save("decal_cull_mask_layer1");
    assert!(
        reddish(px(&first, l)),
        "layer 1 receives it: {:?}",
        px(&first, l)
    );
    assert!(
        !reddish(px(&first, r)),
        "layers 2 and 8 do not: {:?}",
        px(&first, r)
    );
    let last = shoot(&mut renderer, 0b1000_0000);
    assert!(
        !reddish(px(&last, l)) && reddish(px(&last, r)),
        "layer 8 only on the right"
    );
    let none = shoot(&mut renderer, 0);
    assert!(
        !reddish(px(&none, l)) && !reddish(px(&none, r)),
        "an empty mask paints nothing"
    );
}

/// [`shoot`] in a debug view.
fn shoot_view(
    renderer: &mut Renderer,
    ctx: &GpuContext,
    decals: &[DecalDesc],
    view: ember_renderer::DebugView,
) -> Image {
    let floor = ground(renderer, ctx, 20.0);
    let draws = [draw(floor, gray(0.8, 0.8), Mat4::IDENTITY, false)];
    let s = settings();
    let frame = FrameDesc {
        draws: &draws,
        sun: Some(sun()),
        decals,
        debug_view: view,
        ..FrameDesc::new(camera(), &s)
    };
    render(renderer, ctx, &frame, W, H)
}

#[test]
fn decals_paint_roughness_metalness_and_emission() {
    use ember_renderer::DebugView::{Metallic, Roughness};
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // Polished metal on the rough, dielectric grey floor (roughness 0.8), seen through the
    // roughness and metalness views (greyscale, sRGB-encoded values).
    let metal = DecalDesc {
        affect_color: false,
        affect_surface: true,
        roughness: 0.25,
        metallic: 1.0,
        ..floor_decal(Vec3::ZERO, 2.0, Vec4::ONE)
    };
    let outside = Vec3::new(3.0, 0.0, 0.0);
    let value = |renderer: &mut Renderer, decal: DecalDesc, view, at| {
        px(&shoot_view(renderer, &ctx, &[decal], view), at)[0]
    };
    let near = |got: u8, want: f32| (f32::from(got) - want * 255.0).abs() <= 3.0;
    let r = value(&mut renderer, metal, Roughness, Vec3::ZERO);
    assert!(near(r, 0.25), "painted roughness: {r}");
    let m = value(&mut renderer, metal, Metallic, Vec3::ZERO);
    assert!(near(m, 1.0), "painted metalness: {m}");
    let r = value(&mut renderer, metal, Roughness, outside);
    assert!(near(r, 0.8), "the floor's own outside the box: {r}");
    // Half opacity blends halfway; `affect_surface` off leaves the surface alone.
    let half = DecalDesc {
        color: Vec4::new(1.0, 1.0, 1.0, 0.5),
        ..metal
    };
    let r = value(&mut renderer, half, Roughness, Vec3::ZERO);
    assert!(near(r, 0.525), "half: {r}");
    let m = value(&mut renderer, half, Metallic, Vec3::ZERO);
    assert!(near(m, 0.5), "half: {m}");
    let off = DecalDesc {
        affect_surface: false,
        ..metal
    };
    let m = value(&mut renderer, off, Metallic, Vec3::ZERO);
    assert!(near(m, 0.0), "off: {m}");

    // Emission adds light of its own on top of the lit surface, without painting colour.
    let reference = shoot(&mut renderer, &ctx, &[], 1);
    let r = px(&reference, Vec3::ZERO);
    let glow = DecalDesc {
        affect_color: false,
        emission: Vec3::new(0.0, 2.0, 0.0),
        ..floor_decal(Vec3::ZERO, 2.0, Vec4::ONE)
    };
    let img = shoot(&mut renderer, &ctx, &[glow], 4);
    img.save("decal_glow");
    let g = px(&img, Vec3::ZERO);
    assert!(g[1] > 250 && g[0].abs_diff(r[0]) <= 4, "{g:?} vs {r:?}");
    assert_eq!(px(&img, outside)[1], px(&reference, outside)[1]);
}

/// A 2×2 texture of one colour (`srgb`: a colour map, else linear data).
fn solid(
    renderer: &mut Renderer,
    ctx: &GpuContext,
    rgba: [u8; 4],
    srgb: bool,
) -> ember_renderer::TextureHandle {
    let image = ember_renderer::image_data::Rgba8Image {
        width: 2,
        height: 2,
        pixels: rgba.repeat(4),
    };
    renderer
        .create_texture_image_with(ctx, image, &ember_renderer::TextureOptions::new(srgb))
        .unwrap()
}

#[test]
fn surface_and_emission_maps_scale_the_decal_values() {
    use ember_renderer::DebugView::{Metallic, Roughness};
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // Roughness from G (0.5), metalness from B (0.25), as in a glTF metallic-roughness map.
    let map = solid(&mut renderer, &ctx, [0, 128, 64, 255], false);
    let painted = DecalDesc {
        affect_color: false,
        affect_surface: true,
        roughness: 1.0,
        metallic: 1.0,
        surface_texture: Some(map),
        ..floor_decal(Vec3::ZERO, 2.0, Vec4::ONE)
    };
    let near = |got: u8, want: f32| (f32::from(got) - want * 255.0).abs() <= 4.0;
    let r = px(
        &shoot_view(&mut renderer, &ctx, &[painted], Roughness),
        Vec3::ZERO,
    )[0];
    assert!(near(r, 0.5), "roughness × map: {r}");
    let m = px(
        &shoot_view(&mut renderer, &ctx, &[painted], Metallic),
        Vec3::ZERO,
    )[0];
    assert!(near(m, 0.25), "metalness × map: {m}");

    // An emission map gives the glow its colour (the colour texture would be white here).
    let red = solid(&mut renderer, &ctx, [255, 0, 0, 255], true);
    let glow = DecalDesc {
        affect_color: false,
        emission: Vec3::splat(2.0),
        emission_texture: Some(red),
        ..floor_decal(Vec3::ZERO, 2.0, Vec4::ONE)
    };
    let reference = px(&shoot(&mut renderer, &ctx, &[], 1), Vec3::ZERO);
    let g = px(&shoot(&mut renderer, &ctx, &[glow], 1), Vec3::ZERO);
    assert!(g[0] > 250, "red glow: {g:?}");
    assert!(
        g[1].abs_diff(reference[1]) <= 4 && g[2].abs_diff(reference[2]) <= 4,
        "only red added: {g:?} vs {reference:?}"
    );
    // A destroyed map falls back to the constants.
    renderer.destroy_texture(map);
    let r = px(
        &shoot_view(&mut renderer, &ctx, &[painted], Roughness),
        Vec3::ZERO,
    )[0];
    assert!(near(r, 1.0), "constant roughness: {r}");
}
