//! The depth prepass and shadow casters of opaque rigid meshes read the slim vertex stream
//! (`SlimVertex`: position and normal) instead of the whole vertex. That must change
//! nothing on screen: the prepass depth has to be the forward pass's to the bit (the
//! forward pass tests against it), shadows must fall where they did, and SSAO (which
//! reads the prepass normals) must look the same. Masked materials, fading draws and
//! skinned meshes keep the whole vertex and mix with slim draws in the same passes.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::{
    AlphaMode, CameraDesc, DebugView, DirectionalLightDesc, FrameDesc, FrameStats, GpuContext,
    MeshData, PointLightDesc, RenderSettings, Renderer,
};

const SIZE: u32 = 128;

struct Shots {
    lit: Image,
    ao: Image,
    stats: FrameStats,
}

/// A small scene of every kind of caster, rendered lit (sun and point shadows) and as
/// ambient occlusion by a fresh renderer.
fn shots(ctx: &GpuContext, slim: bool) -> Shots {
    let mut renderer = Renderer::new(ctx, FORMAT).expect("renderer creation");
    renderer.set_slim_vertex_streams(slim);
    let floor = renderer.create_mesh(ctx, &MeshData::plane(Vec2::splat(8.0), 4));
    let cube = renderer.create_mesh(ctx, &MeshData::cube(1.0));
    let sphere = renderer.create_mesh(ctx, &MeshData::uv_sphere(0.6, 24, 16));
    let wedge = renderer.create_mesh(ctx, &MeshData::wedge(Vec3::new(1.0, 0.8, 1.2)));

    let mut masked = gray(0.7, 0.6);
    masked.alpha_mode = AlphaMode::Mask(0.5);
    masked.base_color = Vec4::new(0.7, 0.7, 0.7, 1.0);
    let mut faded = draw(
        sphere,
        gray(0.6, 0.4),
        Mat4::from_translation(Vec3::new(1.6, 0.1, 1.2)),
        true,
    );
    faded.fade = 0.4;
    let mut single_sided = draw(
        cube,
        gray(0.5, 0.5),
        Mat4::from_translation(Vec3::new(0.2, 0.0, 1.8)) * Mat4::from_scale(Vec3::splat(0.5)),
        true,
    );
    single_sided.single_sided_shadows = true;
    let draws = [
        draw(
            floor,
            gray(0.5, 0.8),
            Mat4::from_translation(Vec3::new(0.0, -0.5, 0.0)),
            true,
        ),
        draw(
            cube,
            gray(0.8, 0.5),
            Mat4::from_rotation_translation(Quat::from_rotation_y(0.5), Vec3::new(-1.2, 0.0, 0.0)),
            true,
        ),
        // A mirrored transform flips the winding the closed shadow pipelines cull.
        draw(
            wedge,
            gray(0.6, 0.3),
            Mat4::from_translation(Vec3::new(0.4, 0.0, -1.2))
                * Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)),
            true,
        ),
        draw(
            sphere,
            gray(0.9, 0.2),
            Mat4::from_translation(Vec3::new(0.6, 0.3, 0.2)),
            true,
        ),
        draw(
            cube,
            masked,
            Mat4::from_translation(Vec3::new(-0.6, -0.2, 1.4)) * Mat4::from_scale(Vec3::splat(0.6)),
            true,
        ),
        faded,
        single_sided,
    ];
    let mut settings = RenderSettings::default();
    settings.bloom.enabled = false;
    settings.ssao.enabled = true;
    settings.shadows.enabled = true;
    let camera = CameraDesc::look_at(Vec3::new(1.5, 3.0, 5.5), Vec3::ZERO, 0.8, 0.1, 100.0);
    let points = [PointLightDesc {
        position: Vec3::new(-0.5, 1.6, 1.5),
        intensity: 6.0,
        range: 6.0,
        cast_shadows: true,
        ..Default::default()
    }];
    let frame = |debug_view| FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(-0.4, -1.0, -0.3),
            color: Vec3::ONE,
            intensity: 3.0,
            cast_shadows: true,
            ..Default::default()
        }),
        point_lights: &points,
        draws: &draws,
        debug_view,
        ..FrameDesc::new(camera, &settings)
    };
    let lit = render(&mut renderer, ctx, &frame(DebugView::Lit), SIZE, SIZE);
    let stats = renderer.frame_stats();
    let ao = render(
        &mut renderer,
        ctx,
        &frame(DebugView::AmbientOcclusion),
        SIZE,
        SIZE,
    );
    Shots { lit, ao, stats }
}

/// The largest channel difference and how many pixels differ at all.
fn difference(a: &Image, b: &Image) -> (u8, usize) {
    let mut max = 0;
    let mut pixels = 0;
    for (x, y) in a.pixels.chunks(4).zip(b.pixels.chunks(4)) {
        let d = x
            .iter()
            .zip(y)
            .map(|(p, q)| p.abs_diff(*q))
            .max()
            .unwrap_or(0);
        max = max.max(d);
        pixels += usize::from(d > 0);
    }
    (max, pixels)
}

#[test]
fn slim_streams_draw_the_same_image_as_whole_vertices() {
    let Some(ctx) = gpu() else {
        return;
    };
    let slim = shots(&ctx, true);
    let whole = shots(&ctx, false);
    slim.lit.save("slim_streams_lit");
    whole.lit.save("slim_streams_lit_whole");
    slim.ao.save("slim_streams_ao");

    // The same draws, and the opaque rigid ones of the prepass and the shadow views read
    // the slim stream (the masked and fading draws do not).
    assert_eq!(slim.stats.draw_calls, whole.stats.draw_calls);
    assert_eq!(whole.stats.slim_draw_calls, 0);
    assert!(
        slim.stats.slim_draw_calls >= 8,
        "slim draws: {} of {}",
        slim.stats.slim_draw_calls,
        slim.stats.draw_calls
    );
    assert!(slim.stats.slim_draw_calls < slim.stats.draw_calls);

    // Positions are exact, so depth, shadows and the forward pass's depth test agree to
    // the pixel; only the 16-bit normals SSAO reads can move a channel by a step.
    let (lit_max, lit_pixels) = difference(&slim.lit, &whole.lit);
    assert!(
        lit_max <= 2 && lit_pixels < (SIZE * SIZE / 100) as usize,
        "lit images differ: max {lit_max}, {lit_pixels} pixels"
    );
    let (ao_max, ao_pixels) = difference(&slim.ao, &whole.ao);
    assert!(
        ao_max <= 2 && ao_pixels < (SIZE * SIZE / 100) as usize,
        "ambient occlusion differs: max {ao_max}, {ao_pixels} pixels"
    );
    // The scene is lit and occluded at all (a black frame would also match).
    assert!(slim.lit.total_luma() > 20.0, "{}", slim.lit.total_luma());
}
