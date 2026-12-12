//! GPU tests of the look-development features: spot lights and local-light shadows (budget
//! included), multiple directional lights, fog against its analytic value, color grading and
//! LUTs, eye adaptation, environment controls, debug views, MSAA, orthographic cameras and
//! material samplers. They render headlessly and inspect pixels; every test skips without a
//! GPU adapter.

mod common;

use common::{Image, draw, gray, ground, plain_settings, project, render, setup};
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::{
    CameraDesc, ColorLut, DebugView, DirectionalLightDesc, FogMode, FrameDesc, MaterialParams,
    MeshData, PointLightDesc, RenderSettings, SamplerOptions, SpotLightDesc, TextureFilter,
    Tonemapper,
};

/// No sky, no image-based light, no tonemapping curve: pixel values are analytic.
fn dark_settings() -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = Vec3::ZERO;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

fn srgb_encode(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92 * 255.0
    } else {
        (1.055 * v.powf(1.0 / 2.4) - 0.055) * 255.0
    }
}

fn top_down_camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 9.0, 0.01), Vec3::ZERO, 0.9, 0.1, 50.0)
}

/// A spot light straight down from 4 units above the origin.
fn down_spot(cast_shadows: bool) -> SpotLightDesc {
    SpotLightDesc {
        position: Vec3::new(0.0, 4.0, 0.0),
        direction: Vec3::NEG_Y,
        color: Vec3::ONE,
        intensity: 16.0,
        range: 20.0,
        inner_angle: 15f32.to_radians(),
        outer_angle: 25f32.to_radians(),
        cast_shadows,
        ..Default::default()
    }
}

#[test]
fn spot_light_cone_falls_off_between_inner_and_outer_angle() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 30.0);
    let settings = dark_settings();
    let draws = [draw(floor, gray(1.0, 1.0), Mat4::IDENTITY, false)];
    let spots = [down_spot(false)];
    let camera = top_down_camera();
    let frame = FrameDesc {
        draws: &draws,
        spot_lights: &spots,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (200, 200);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save("spot_cone");
    let at = |deg: f32| {
        let r = 4.0 * deg.to_radians().tan();
        let (x, y) = project(&camera, w, h, Vec3::new(r, 0.0, 0.0));
        img.mean_luma(x, y, 1)
    };
    let (center, inner, mid, outside) = (at(0.0), at(12.0), at(20.0), at(30.0));
    // Inside the core: inverse-square and cosine only (Lambert: E/π at the center).
    let expected = srgb_encode(16.0 / 16.0 / std::f32::consts::PI);
    assert!(
        (center - expected).abs() < 25.0,
        "center {center} vs analytic {expected}"
    );
    assert!(inner > mid && mid > outside, "{inner} > {mid} > {outside}");
    assert!(mid > 10.0 && mid < inner - 10.0, "smooth falloff: {mid}");
    assert!(outside < 2.0, "no light outside the cone: {outside}");
}

/// IES profiles shape point lights, cookies project through spot lights and tile under
/// the sun, and an index past the renderer's light textures is ignored.
#[test]
fn light_textures_shape_point_spot_and_sun_light() {
    use ember_renderer::image_data::Rgba8Image;
    use ember_renderer::{IesProfile, LightTexture, LightTextureId, SunCookie};
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // Full intensity to 30° from the nadir, half at 45°, dark from 60°.
    let downlight = IesProfile::parse(
        b"TILT=NONE\n1 1000 1 5 1 1 2 0 0 0\n1 1 50\n0 30 45 60 90\n0\n400 400 200 0 0\n",
    )
    .unwrap();
    // Left half white, right half black.
    let halves = Rgba8Image {
        width: 2,
        height: 1,
        pixels: vec![255, 255, 255, 255, 0, 0, 0, 255],
    };
    renderer
        .set_light_textures(
            &ctx,
            &[
                LightTexture::Profile(downlight),
                LightTexture::Cookie(halves),
            ],
        )
        .unwrap();
    assert_eq!(renderer.light_texture_count(), 2);
    let floor = ground(&mut renderer, &ctx, 30.0);
    let settings = dark_settings();
    let draws = [draw(floor, gray(1.0, 1.0), Mat4::IDENTITY, false)];
    let camera = top_down_camera();
    let (w, h) = (200, 200);
    let shot = |renderer: &mut ember_renderer::Renderer,
                points: &[PointLightDesc],
                spots: &[SpotLightDesc],
                sun: Option<DirectionalLightDesc>| {
        let frame = FrameDesc {
            draws: &draws,
            point_lights: points,
            spot_lights: spots,
            sun,
            ..FrameDesc::new(camera, &settings)
        };
        render(renderer, &ctx, &frame, w, h)
    };
    let luma = |img: &Image, p: Vec3| {
        let (x, y) = project(&camera, w, h, p);
        img.mean_luma(x, y, 1)
    };
    // A point light 2 m up: the same below it, dark beyond 60° with the profile.
    let point = |profile| PointLightDesc {
        position: Vec3::new(0.0, 2.0, 0.0),
        intensity: 8.0,
        range: 30.0,
        profile,
        ..Default::default()
    };
    let bare = shot(&mut renderer, &[point(None)], &[], None);
    let shaped = shot(&mut renderer, &[point(Some(LightTextureId(0)))], &[], None);
    let below = Vec3::ZERO;
    let wide = Vec3::new(2.0 * 70f32.to_radians().tan(), 0.0, 0.0);
    assert!((luma(&bare, below) - luma(&shaped, below)).abs() < 3.0);
    assert!(luma(&bare, wide) > 10.0, "{}", luma(&bare, wide));
    assert!(luma(&shaped, wide) < 2.0, "{}", luma(&shaped, wide));
    // A missing texture leaves the light unshaped.
    let missing = shot(&mut renderer, &[point(Some(LightTextureId(7)))], &[], None);
    assert!((luma(&missing, wide) - luma(&bare, wide)).abs() < 2.0);
    // A spot cookie: the image's left half lights the floor on the light's -X side
    // (rotation identity, looking down: right is +X, so the left half falls on -X).
    let spot = SpotLightDesc {
        cookie: Some(LightTextureId(1)),
        ..down_spot(false)
    };
    let img = shot(&mut renderer, &[], &[spot], None);
    img.save("spot_cookie");
    let (left, right) = (
        luma(&img, Vec3::new(-1.2, 0.0, 0.0)),
        luma(&img, Vec3::new(1.2, 0.0, 0.0)),
    );
    assert!(left > 40.0 && right < 3.0, "left {left}, right {right}");
    // The sun's cookie repeats every 2 m along +X: lit on [0, 0.5], dark on [1.5, 2]
    // (the two pixels blend in between).
    let sun = DirectionalLightDesc {
        direction: Vec3::NEG_Y,
        intensity: 2.0,
        cast_shadows: false,
        cookie: Some(SunCookie {
            texture: LightTextureId(1),
            size: 2.0,
            origin: Vec3::ZERO,
            rotation: Quat::IDENTITY,
        }),
        ..Default::default()
    };
    let img = shot(&mut renderer, &[], &[], Some(sun));
    img.save("sun_cookie");
    for x in [0.5, 2.5, -1.5] {
        let (lit, dark) = (
            luma(&img, Vec3::new(x - 0.25, 0.0, 0.3)),
            luma(&img, Vec3::new(x + 1.25, 0.0, 0.3)),
        );
        assert!(lit > 40.0 && dark < 3.0, "at {x}: lit {lit}, dark {dark}");
    }
    // Clearing the textures drops every cookie.
    renderer.set_light_textures(&ctx, &[]).unwrap();
    let img = shot(&mut renderer, &[], &[spot], None);
    assert!(luma(&img, Vec3::new(1.2, 0.0, 0.0)) > 40.0);
}

/// Floor lit by a shadow-casting local light with a cube hovering between them. Returns the
/// luminance in the cube's shadow (floor center) and on the open floor.
fn local_shadow_scene(point: bool, cast_shadows: bool) -> Option<(f32, f32, Image)> {
    let (ctx, mut renderer) = setup()?;
    let floor = ground(&mut renderer, &ctx, 30.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let settings = dark_settings();
    let draws = [
        draw(floor, gray(1.0, 1.0), Mat4::IDENTITY, true),
        draw(
            cube,
            gray(1.0, 1.0),
            Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0)),
            true,
        ),
    ];
    let spots = [SpotLightDesc {
        outer_angle: 45f32.to_radians(),
        inner_angle: 40f32.to_radians(),
        ..down_spot(cast_shadows)
    }];
    let points = [PointLightDesc {
        position: Vec3::new(0.0, 4.0, 0.0),
        intensity: 16.0,
        range: 20.0,
        cast_shadows,
        ..PointLightDesc::default()
    }];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 7.0, 7.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let frame = FrameDesc {
        draws: &draws,
        spot_lights: if point { &[] } else { &spots },
        point_lights: if point { &points } else { &[] },
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (200, 200);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    let (sx, sy) = project(&camera, w, h, Vec3::new(0.0, 0.0, 0.0));
    let (ox, oy) = project(&camera, w, h, Vec3::new(2.2, 0.0, 0.0));
    Some((img.mean_luma(sx, sy, 2), img.mean_luma(ox, oy, 2), img))
}

#[test]
fn spot_light_shadows_darken_occluded_floor() {
    let Some((shadow, open, img)) = local_shadow_scene(false, true) else {
        return;
    };
    img.save("spot_shadow_on");
    let (unshadowed, _, img_off) = local_shadow_scene(false, false).expect("gpu");
    img_off.save("spot_shadow_off");
    assert!(open > 40.0, "lit floor {open}");
    assert!(shadow < 8.0, "occluded floor {shadow}");
    assert!(
        unshadowed > 60.0,
        "without shadows the floor is lit: {unshadowed}"
    );
}

#[test]
fn point_light_shadows_use_the_cube_faces() {
    let Some((shadow, open, img)) = local_shadow_scene(true, true) else {
        return;
    };
    img.save("point_shadow_on");
    let (unshadowed, open_off, _) = local_shadow_scene(true, false).expect("gpu");
    assert!(
        open > 30.0 && (open - open_off).abs() < 6.0,
        "{open} vs {open_off}"
    );
    assert!(shadow < 8.0, "occluded floor {shadow}");
    assert!(unshadowed > 60.0, "{unshadowed}");
}

/// Local shadow tiles are reused while nothing changes (`shadow_cache`): a renderer that
/// keeps drawing frames must show exactly what a fresh one shows, after casters move, a
/// light moves, a light leaves the frame and comes back, and the camera moves.
#[test]
fn reused_local_shadows_follow_casters_and_lights() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 30.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let settings = dark_settings();
    let scene = |cube_x: f32, light_x: f32, camera_x: f32, lights: bool| {
        let draws = vec![
            draw(floor, gray(1.0, 1.0), Mat4::IDENTITY, true),
            draw(
                cube,
                gray(1.0, 1.0),
                Mat4::from_translation(Vec3::new(cube_x, 2.0, 0.0)),
                true,
            ),
        ];
        let points = if lights {
            vec![PointLightDesc {
                position: Vec3::new(light_x, 4.0, 0.0),
                intensity: 16.0,
                range: 20.0,
                cast_shadows: true,
                ..PointLightDesc::default()
            }]
        } else {
            Vec::new()
        };
        let camera = CameraDesc::look_at(Vec3::new(camera_x, 7.0, 7.0), Vec3::ZERO, 0.9, 0.1, 50.0);
        (draws, points, camera)
    };
    let (w, h) = (160, 160);
    let fresh = |cube_x, light_x, camera_x| {
        let (other_ctx, mut other) = setup().expect("gpu");
        // Same creation order: the same mesh handles.
        assert_eq!(ground(&mut other, &other_ctx, 30.0), floor);
        assert_eq!(other.create_mesh(&other_ctx, &MeshData::cube(1.0)), cube);
        let (draws, points, camera) = scene(cube_x, light_x, camera_x, true);
        let frame = FrameDesc {
            draws: &draws,
            point_lights: &points,
            ..FrameDesc::new(camera, &settings)
        };
        render(&mut other, &other_ctx, &frame, w, h)
    };
    let steps = [
        // (cube x, light x, camera x, light present)
        (0.0, 0.0, 0.0, true),
        (0.0, 0.0, 0.0, true),
        (2.5, 0.0, 0.0, true),
        (2.5, 1.0, 0.0, true),
        (2.5, 1.0, 1.5, true),
        (2.5, 1.0, 1.5, false),
        (2.5, 1.0, 1.5, true),
    ];
    let mut shadow_at = Vec::new();
    for (i, &(cube_x, light_x, camera_x, lights)) in steps.iter().enumerate() {
        let (draws, points, camera) = scene(cube_x, light_x, camera_x, lights);
        let frame = FrameDesc {
            draws: &draws,
            point_lights: &points,
            ..FrameDesc::new(camera, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, w, h);
        if !lights {
            continue;
        }
        let expected = fresh(cube_x, light_x, camera_x);
        let differing = img
            .pixels
            .iter()
            .zip(&expected.pixels)
            .filter(|(a, b)| a.abs_diff(**b) > 2)
            .count();
        assert!(
            differing == 0,
            "step {i}: {differing} channels differ from a fresh render"
        );
        // The cube (2 units up) casts its shadow from the light (4 units up) onto the floor.
        let under = light_x + (cube_x - light_x) * 2.0;
        let (sx, sy) = project(&camera, w, h, Vec3::new(under, 0.0, 0.0));
        shadow_at.push(img.mean_luma(sx, sy, 1));
    }
    assert!(
        shadow_at.iter().all(|l| *l < 10.0),
        "shadows: {shadow_at:?}"
    );
}

/// Local shadow tiles are sized by screen coverage: in one frame a near, a middle and a far
/// spot light get large, medium and small tiles, and all three shadow their casters. As the
/// camera moves, lights change tile sizes and tiles overlap earlier frames' tiles of other
/// sizes; a renderer that keeps drawing must still show exactly what a fresh one shows.
#[test]
fn local_shadow_tiles_follow_screen_coverage() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 120.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let settings = dark_settings();
    let zs = [0.0f32, -12.0, -30.0];
    let draws: Vec<_> = std::iter::once(draw(floor, gray(1.0, 1.0), Mat4::IDENTITY, true))
        .chain(zs.iter().map(|&z| {
            draw(
                cube,
                gray(1.0, 1.0),
                Mat4::from_translation(Vec3::new(0.0, 2.0, z)),
                true,
            )
        }))
        .collect();
    let spots: Vec<SpotLightDesc> = zs
        .iter()
        .map(|&z| SpotLightDesc {
            position: Vec3::new(0.0, 4.0, z),
            range: 8.0,
            intensity: 30.0,
            outer_angle: 40f32.to_radians(),
            inner_angle: 35f32.to_radians(),
            ..down_spot(true)
        })
        .collect();
    let camera_at = |back: f32| {
        CameraDesc::look_at(
            Vec3::new(0.0, 6.0, 8.0 + back),
            Vec3::new(0.0, 0.0, -12.0),
            0.9,
            0.1,
            200.0,
        )
    };
    let (w, h) = (256, 256);
    let frame = |camera| FrameDesc {
        draws: &draws,
        spot_lights: &spots,
        ..FrameDesc::new(camera, &settings)
    };
    let camera = camera_at(0.0);
    let img = render(&mut renderer, &ctx, &frame(camera), w, h);
    img.save("local_shadow_tile_sizes");
    let sizes: Vec<u32> = renderer
        .frame_stats()
        .local_shadow_tiles
        .iter()
        .map(|t| t.size)
        .collect();
    assert_eq!(sizes, vec![512, 256, 128], "nearest light first");
    for &z in &zs {
        // In the shadow just in front of the cube (visible from the camera), and beside it.
        let (sx, sy) = project(&camera, w, h, Vec3::new(0.0, 0.0, z + 0.75));
        let (ox, oy) = project(&camera, w, h, Vec3::new(2.6, 0.0, z));
        let (shadow, open) = (img.mean_luma(sx, sy, 0), img.mean_luma(ox, oy, 1));
        assert!(shadow < 10.0 && open > 30.0, "z {z}: {shadow} vs {open}");
    }
    // Unchanged frames reuse every tile.
    render(&mut renderer, &ctx, &frame(camera), w, h);
    assert!(
        renderer
            .frame_stats()
            .local_shadow_tiles
            .iter()
            .all(|t| !t.rendered)
    );
    // Back and forth: sizes change, tiles move and overlap old ones.
    let mut seen = std::collections::BTreeSet::new();
    for back in [10.0, 60.0, 0.0, 10.0, 30.0, 0.0] {
        let camera = camera_at(back);
        let img = render(&mut renderer, &ctx, &frame(camera), w, h);
        seen.insert(
            renderer
                .frame_stats()
                .local_shadow_tiles
                .iter()
                .map(|t| t.size)
                .collect::<Vec<_>>(),
        );
        let expected = {
            let (other_ctx, mut other) = setup().expect("gpu");
            assert_eq!(ground(&mut other, &other_ctx, 120.0), floor);
            assert_eq!(other.create_mesh(&other_ctx, &MeshData::cube(1.0)), cube);
            render(&mut other, &other_ctx, &frame(camera), w, h)
        };
        let differing = img
            .pixels
            .iter()
            .zip(&expected.pixels)
            .filter(|(a, b)| a.abs_diff(**b) > 2)
            .count();
        assert_eq!(
            differing, 0,
            "camera back {back}: differs from a fresh render"
        );
    }
    assert!(
        seen.len() >= 3,
        "the sizes changed with the camera: {seen:?}"
    );
}

/// Hosts that submit frames themselves prepare a frame before its target exists
/// (`Renderer::prepare`) and may drop it (the swapchain image could not be acquired), or
/// prepare again before recording. Neither may leave shadow tiles remembered as drawn
/// when they never were, and a stale prepared frame records nothing.
#[test]
fn unrecorded_prepared_frames_do_not_break_shadow_reuse() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 30.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let settings = dark_settings();
    let draws = vec![
        draw(floor, gray(1.0, 1.0), Mat4::IDENTITY, true),
        draw(
            cube,
            gray(1.0, 1.0),
            Mat4::from_translation(Vec3::new(1.0, 2.0, 0.0)),
            true,
        ),
    ];
    let points = vec![PointLightDesc {
        position: Vec3::new(0.0, 4.0, 0.0),
        intensity: 16.0,
        range: 20.0,
        cast_shadows: true,
        ..PointLightDesc::default()
    }];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 7.0, 7.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let frame = FrameDesc {
        draws: &draws,
        point_lights: &points,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (96, 96);
    let expected = {
        let (other_ctx, mut other) = setup().expect("gpu");
        assert_eq!(ground(&mut other, &other_ctx, 30.0), floor);
        assert_eq!(other.create_mesh(&other_ctx, &MeshData::cube(1.0)), cube);
        render(&mut other, &other_ctx, &frame, w, h)
    };
    let matches = |img: &Image| {
        img.pixels
            .iter()
            .zip(&expected.pixels)
            .all(|(a, b)| a.abs_diff(*b) <= 2)
    };

    // Planned (tiles included), then dropped without recording.
    drop(renderer.prepare(&ctx, &frame, w, h).expect("prepared"));
    assert!(
        matches(&render(&mut renderer, &ctx, &frame, w, h)),
        "a dropped frame"
    );

    // Two frames prepared; only the second can be recorded.
    let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("target"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: renderer.output_format(),
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let stale = renderer.prepare(&ctx, &frame, w, h).expect("prepared");
    let latest = renderer.prepare(&ctx, &frame, w, h).expect("prepared");
    let stale = renderer.record(&ctx, stale, &view);
    let latest = renderer.record(&ctx, latest, &view);
    let start = std::time::Instant::now();
    ctx.queue.submit([stale.finish(), latest.finish()]);
    renderer.frame_submitted(start, start.elapsed());
    assert!(
        renderer.frame_stats().draw_calls > 0,
        "the latest frame was recorded"
    );
    assert!(
        matches(&render(&mut renderer, &ctx, &frame, w, h)),
        "after prepare, prepare, record"
    );
}

#[test]
fn shadow_budget_limits_shadowed_lights() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 40.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mut settings = dark_settings();
    settings.shadows.max_local_shadows = 1;
    let mut draws = vec![draw(floor, gray(1.0, 1.0), Mat4::IDENTITY, true)];
    let mut spots = Vec::new();
    for x in [-4.0f32, 4.0] {
        draws.push(draw(
            cube,
            gray(1.0, 1.0),
            Mat4::from_translation(Vec3::new(x, 2.0, 0.0)),
            true,
        ));
        spots.push(SpotLightDesc {
            position: Vec3::new(x, 4.0, 0.0),
            // The right light is brighter: it wins the single shadow slot.
            intensity: if x > 0.0 { 20.0 } else { 16.0 },
            outer_angle: 45f32.to_radians(),
            inner_angle: 40f32.to_radians(),
            ..down_spot(true)
        });
    }
    let camera = CameraDesc::look_at(Vec3::new(0.0, 12.0, 8.0), Vec3::ZERO, 0.9, 0.1, 80.0);
    let frame = FrameDesc {
        draws: &draws,
        spot_lights: &spots,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (240, 160);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save("shadow_budget");
    let luma = |x: f32| {
        let (px, py) = project(&camera, w, h, Vec3::new(x, 0.0, 0.0));
        img.mean_luma(px, py, 1)
    };
    assert!(
        luma(4.0) < 10.0,
        "budgeted light is shadowed: {}",
        luma(4.0)
    );
    assert!(
        luma(-4.0) > 50.0,
        "over-budget light is unshadowed: {}",
        luma(-4.0)
    );
}

#[test]
fn additional_directional_lights_are_shaded() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(2.0));
    let settings = dark_settings();
    let draws = [draw(cube, gray(0.8, 1.0), Mat4::IDENTITY, false)];
    let camera = CameraDesc::look_at(Vec3::new(4.0, 3.0, 4.0), Vec3::ZERO, 0.8, 0.1, 50.0);
    let (w, h) = (160, 160);
    let (rx, ry) = project(&camera, w, h, Vec3::new(1.0, 0.0, 0.0));
    let (fx, fy) = project(&camera, w, h, Vec3::new(0.0, 0.0, 1.0));
    let sun = DirectionalLightDesc {
        direction: Vec3::NEG_X,
        ..DirectionalLightDesc::default()
    };
    let extra = [
        DirectionalLightDesc {
            direction: Vec3::NEG_Z,
            cast_shadows: true,
            ..DirectionalLightDesc::default()
        },
        // Invalid lights are ignored.
        DirectionalLightDesc {
            direction: Vec3::NAN,
            ..DirectionalLightDesc::default()
        },
    ];
    let only_sun = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &draws,
            sun: Some(sun),
            ..FrameDesc::new(camera, &settings)
        },
        w,
        h,
    );
    let both = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &draws,
            sun: Some(sun),
            directional_lights: &extra,
            ..FrameDesc::new(camera, &settings)
        },
        w,
        h,
    );
    both.save("two_directional_lights");
    only_sun.save("one_directional_light");
    assert!(
        only_sun.mean_luma(rx, ry, 2) > 60.0,
        "+X face lit by the sun: {}",
        only_sun.mean_luma(rx, ry, 2)
    );
    assert!(
        // The 8-bit flat normal map (128, 128, 255) tilts normals by ~0.2°: a sliver of light.
        only_sun.mean_luma(fx, fy, 2) < 15.0,
        "+Z face dark with the sun only: {}",
        only_sun.mean_luma(fx, fy, 2)
    );
    assert!(
        both.mean_luma(fx, fy, 2) > 60.0,
        "+Z face lit by the extra light"
    );
}

/// A black wall `distance` units in front of the camera, fogged.
fn fog_wall(settings: &RenderSettings, distance: f32) -> Option<f32> {
    let (ctx, mut renderer) = setup()?;
    let wall = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(400.0), 0));
    let draws = [draw(
        wall,
        MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0),
        Mat4::from_rotation_translation(
            Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
            Vec3::new(0.0, 0.0, -distance),
        ),
        false,
    )];
    let camera = CameraDesc::look_at(Vec3::ZERO, Vec3::NEG_Z, 0.5, 0.1, 1000.0);
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    // Center pixels lie on the view axis: distance is exact there.
    Some(img.mean_rgb(32, 32, 0).x)
}

#[test]
fn fog_at_known_distance_matches_the_analytic_value() {
    let mut settings = dark_settings();
    settings.fog.enabled = true;
    settings.fog.color = Vec3::splat(0.5);
    settings.fog.sky_amount = 0.0;
    settings.fog.mode = FogMode::Exponential;
    settings.fog.density = 0.1;
    let Some(exp) = fog_wall(&settings, 10.0) else {
        return;
    };
    let expected = srgb_encode(0.5 * (1.0 - (-1.0f32).exp()));
    assert!(
        (exp - expected).abs() <= 2.5,
        "exponential {exp} vs {expected}"
    );

    settings.fog.mode = FogMode::ExponentialSquared;
    settings.fog.density = 0.05;
    let exp2 = fog_wall(&settings, 10.0).expect("gpu");
    let expected = srgb_encode(0.5 * (1.0 - (-0.25f32).exp()));
    assert!((exp2 - expected).abs() <= 2.5, "exp² {exp2} vs {expected}");

    settings.fog.mode = FogMode::Linear;
    settings.fog.start = 5.0;
    settings.fog.end = 25.0;
    let linear = fog_wall(&settings, 10.0).expect("gpu");
    let expected = srgb_encode(0.5 * 0.25);
    assert!(
        (linear - expected).abs() <= 2.5,
        "linear {linear} vs {expected}"
    );

    // Height fog alone along a horizontal ray at the reference height: τ = density · d.
    settings.fog.mode = FogMode::Exponential;
    settings.fog.density = 0.0;
    settings.fog.start = 0.0;
    settings.fog.height_fog = true;
    settings.fog.height = 0.0;
    settings.fog.height_density = 0.05;
    let height = fog_wall(&settings, 10.0).expect("gpu");
    let expected = srgb_encode(0.5 * (1.0 - (-0.5f32).exp()));
    assert!(
        (height - expected).abs() <= 2.5,
        "height {height} vs {expected}"
    );

    // Max opacity caps the fog.
    settings.fog.height_density = 10.0;
    settings.fog.max_opacity = 0.5;
    let capped = fog_wall(&settings, 10.0).expect("gpu");
    let expected = srgb_encode(0.25);
    assert!(
        (capped - expected).abs() <= 2.5,
        "capped {capped} vs {expected}"
    );
}

#[test]
fn fog_applies_to_the_sky_by_height() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = plain_settings();
    settings.fxaa = false;
    settings.fog.enabled = true;
    settings.fog.color = Vec3::new(1.0, 0.0, 0.0);
    settings.fog.density = 0.0;
    settings.fog.sky_amount = 0.0;
    settings.fog.height_fog = true;
    settings.fog.height_density = 0.1;
    settings.fog.height_falloff = 1.0;
    let camera = CameraDesc::look_at(Vec3::ZERO, Vec3::new(0.0, 0.3, -1.0), 1.4, 0.1, 100.0);
    let img = render(
        &mut renderer,
        &ctx,
        &FrameDesc::new(camera, &settings),
        64,
        64,
    );
    img.save("sky_height_fog");
    // Near the horizon (bottom) the sky is red fog; higher up it clears towards blue sky.
    let low = img.mean_rgb(32, 62, 1);
    let high = img.mean_rgb(32, 2, 1);
    assert!(low.x > low.z * 1.5, "horizon fogged: {low}");
    assert!(high.z > high.x, "zenith clear: {high}");
}

/// A colorful lit scene (spheres of several colors, HDRI sky) for grading comparisons.
fn grading_scene(settings: &RenderSettings, lut: Option<&ColorLut>) -> Option<Image> {
    let (ctx, mut renderer) = setup()?;
    renderer
        .set_environment_hdr(&ctx, Some(common::hdri()))
        .expect("hdri");
    renderer.set_color_lut(&ctx, lut);
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 32, 16));
    let floor = ground(&mut renderer, &ctx, 20.0);
    let colors = [
        Vec4::new(0.9, 0.1, 0.1, 1.0),
        Vec4::new(0.1, 0.8, 0.2, 1.0),
        Vec4::new(0.1, 0.2, 0.9, 1.0),
        Vec4::new(0.9, 0.9, 0.9, 1.0),
    ];
    let mut draws = vec![draw(floor, gray(0.5, 0.8), Mat4::IDENTITY, true)];
    for (i, c) in colors.iter().enumerate() {
        draws.push(draw(
            sphere,
            MaterialParams::color(*c, 0.0, 0.4),
            Mat4::from_translation(Vec3::new(i as f32 * 1.2 - 1.8, 0.5, 0.0)),
            true,
        ));
    }
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 1.5, 4.0),
        Vec3::new(0.0, 0.4, 0.0),
        0.9,
        0.1,
        100.0,
    );
    let frame = FrameDesc {
        draws: &draws,
        sun: Some(DirectionalLightDesc::default()),
        ..FrameDesc::new(camera, settings)
    };
    Some(render(&mut renderer, &ctx, &frame, 160, 96))
}

fn max_channel_diff(a: &Image, b: &Image) -> u8 {
    a.pixels
        .iter()
        .zip(&b.pixels)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

#[test]
fn identity_lut_is_a_no_op_and_other_luts_grade() {
    let mut settings = plain_settings();
    settings.fxaa = false;
    let Some(reference) = grading_scene(&settings, None) else {
        return;
    };
    for size in [2, 17, 33] {
        let with_lut = grading_scene(&settings, Some(&ColorLut::identity(size))).expect("gpu");
        let diff = max_channel_diff(&reference, &with_lut);
        assert!(
            diff <= 2,
            "identity LUT of size {size} changed pixels by {diff}"
        );
    }
    // An inverting LUT inverts; strength 0 turns it off.
    let invert = ColorLut::from_entries(
        2,
        (0..8)
            .map(|i| Vec3::new((i & 1) as f32, ((i >> 1) & 1) as f32, ((i >> 2) & 1) as f32))
            .map(|c| Vec3::ONE - c)
            .collect(),
    )
    .expect("lut");
    let inverted = grading_scene(&settings, Some(&invert)).expect("gpu");
    inverted.save("lut_inverted");
    let p = reference.pixel(80, 10);
    let q = inverted.pixel(80, 10);
    for c in 0..3 {
        assert!(
            (i32::from(p[c]) + i32::from(q[c]) - 255).abs() <= 3,
            "{p:?} vs {q:?}"
        );
    }
    settings.grading.lut_strength = 0.0;
    let off = grading_scene(&settings, Some(&invert)).expect("gpu");
    assert!(max_channel_diff(&reference, &off) <= 2);
}

#[test]
fn color_grading_controls_change_the_image_as_expected() {
    let mut settings = plain_settings();
    settings.fxaa = false;
    let Some(reference) = grading_scene(&settings, None) else {
        return;
    };
    let red_sphere = (39, 58);

    let mut grey = settings.clone();
    grey.grading.saturation = 0.0;
    let img = grading_scene(&grey, None).expect("gpu");
    let p = img.pixel(red_sphere.0, red_sphere.1);
    assert!(
        p[0].abs_diff(p[1]) <= 2 && p[1].abs_diff(p[2]) <= 2,
        "greyscale {p:?}"
    );

    let mut brighter = settings.clone();
    brighter.grading.exposure_compensation = 1.0;
    let img = grading_scene(&brighter, None).expect("gpu");
    assert!(img.total_luma() > reference.total_luma() * 1.15);

    let mut warm = settings.clone();
    warm.grading.temperature = 60.0;
    let img = grading_scene(&warm, None).expect("gpu");
    let (w, r) = (img.mean_rgb(80, 10, 3), reference.mean_rgb(80, 10, 3));
    assert!(w.x / w.z > r.x / r.z * 1.1, "warmer sky: {w} vs {r}");

    let mut vignette = settings.clone();
    vignette.grading.vignette_intensity = 0.8;
    vignette.grading.vignette_smoothness = 0.6;
    let img = grading_scene(&vignette, None).expect("gpu");
    img.save("vignette");
    assert!(
        img.mean_luma(2, 2, 1) < reference.mean_luma(2, 2, 1) * 0.6,
        "corner darkened"
    );
    assert!(
        (img.mean_luma(80, 48, 1) - reference.mean_luma(80, 48, 1)).abs() < 3.0,
        "center kept"
    );

    let mut contrast = settings.clone();
    contrast.grading.contrast = 1.6;
    let img = grading_scene(&contrast, None).expect("gpu");
    assert!(max_channel_diff(&reference, &img) > 10);

    let mut lgg = settings.clone();
    lgg.grading.gain = Vec3::new(1.0, 1.0, 0.5);
    let img = grading_scene(&lgg, None).expect("gpu");
    let (g, r) = (img.mean_rgb(80, 10, 3), reference.mean_rgb(80, 10, 3));
    assert!(
        g.z < r.z - 10.0 && (g.x - r.x).abs() < 3.0,
        "blue gain halved: {g} vs {r}"
    );

    // Lens effects run without disturbing the rest of the frame.
    let mut lens = settings.clone();
    lens.grading.chromatic_aberration = 1.0;
    lens.grading.grain_intensity = 0.5;
    let img = grading_scene(&lens, None).expect("gpu");
    assert!(max_channel_diff(&reference, &img) > 4);
    assert!((img.total_luma() - reference.total_luma()).abs() < reference.total_luma() * 0.1);
}

#[test]
fn per_camera_grading_overrides_the_settings() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = plain_settings();
    settings.fxaa = false;
    let mut camera = CameraDesc::look_at(Vec3::ZERO, Vec3::new(0.0, 0.4, -1.0), 1.0, 0.1, 100.0);
    let base = render(
        &mut renderer,
        &ctx,
        &FrameDesc::new(camera, &settings),
        32,
        32,
    );
    camera.exposure_compensation = -2.0;
    let darker = render(
        &mut renderer,
        &ctx,
        &FrameDesc::new(camera, &settings),
        32,
        32,
    );
    assert!(darker.total_luma() < base.total_luma() * 0.7);
    camera.exposure_compensation = 0.0;
    let mut grading = settings.grading;
    grading.saturation = 0.0;
    camera.grading = Some(grading);
    let grey = render(
        &mut renderer,
        &ctx,
        &FrameDesc::new(camera, &settings),
        32,
        32,
    );
    let p = grey.pixel(16, 16);
    assert!(p[0].abs_diff(p[2]) <= 2, "camera grading applied: {p:?}");
}

/// An emissive wall filling the view.
fn exposure_scene(
    renderer: &mut ember_renderer::Renderer,
    ctx: &ember_renderer::GpuContext,
    radiance: f32,
    settings: &RenderSettings,
    delta_time: f32,
) -> f32 {
    let wall = renderer.create_mesh(ctx, &MeshData::plane(Vec2::splat(50.0), 0));
    let material = MaterialParams {
        emissive: Vec3::splat(radiance),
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
        delta_time,
        ..FrameDesc::new(camera, settings)
    };
    let img = render(renderer, ctx, &frame, 64, 64);
    renderer.destroy_mesh(wall);
    img.mean_luma(32, 32, 4)
}

#[test]
fn eye_adaptation_meters_and_adapts_over_time() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = dark_settings();
    settings.tonemapper = Tonemapper::Aces;
    let dim_manual = exposure_scene(&mut renderer, &ctx, 0.05, &settings, 0.0);
    let bright_manual = exposure_scene(&mut renderer, &ctx, 4.0, &settings, 0.0);
    settings.auto_exposure.enabled = true;
    settings.auto_exposure.min_ev = -8.0;
    settings.auto_exposure.max_ev = 8.0;
    let dim = exposure_scene(&mut renderer, &ctx, 0.05, &settings, 0.0);
    let bright = exposure_scene(&mut renderer, &ctx, 4.0, &settings, 0.0);
    assert!(
        bright_manual - dim_manual > 100.0,
        "{dim_manual} / {bright_manual}"
    );
    // Both are brought to middle grey (0.18 → ~95 after ACES and sRGB).
    assert!((dim - bright).abs() < 12.0, "metered {dim} vs {bright}");
    assert!(dim > 60.0 && dim < 140.0, "{dim}");
    // Gradual adaptation: right after the switch to the bright scene, the image is brighter
    // than once adapted.
    let first = exposure_scene(&mut renderer, &ctx, 0.05, &settings, 0.0);
    let step = exposure_scene(&mut renderer, &ctx, 4.0, &settings, 1.0 / 60.0);
    assert!(step > first + 40.0, "still adapting: {step} vs {first}");
    // EV limits clamp the adaptation.
    settings.auto_exposure.min_ev = 0.0;
    settings.auto_exposure.max_ev = 0.0;
    let clamped = exposure_scene(&mut renderer, &ctx, 4.0, &settings, 0.0);
    assert!(
        (clamped - bright_manual).abs() < 3.0,
        "{clamped} vs {bright_manual}"
    );
}

#[test]
fn eye_adaptation_limits_bound_the_camera_whatever_the_fixed_exposure() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = dark_settings();
    settings.tonemapper = Tonemapper::Aces;
    // A dim scene, four stops brighter by the fixed exposure (a night's compensation).
    settings.exposure = 16.0;
    let manual = exposure_scene(&mut renderer, &ctx, 0.01, &settings, 0.0);
    // Limits at the fixed exposure's own camera exposure (EV −4 from the reference):
    // the meter cannot brighten it, however dark it is.
    settings.auto_exposure.enabled = true;
    settings.auto_exposure.min_ev = -4.0;
    settings.auto_exposure.max_ev = -4.0;
    let held = exposure_scene(&mut renderer, &ctx, 0.01, &settings, 0.0);
    assert!(
        (held - manual).abs() < 3.0,
        "held at the night's exposure: {held} vs {manual}"
    );
    // Two stops of room: at most four times brighter, not daylight.
    settings.auto_exposure.min_ev = -6.0;
    let room = exposure_scene(&mut renderer, &ctx, 0.01, &settings, 0.0);
    assert!(
        room > held + 10.0,
        "brightens within the limit: {room} vs {held}"
    );
    settings.auto_exposure.min_ev = -12.0;
    let unbounded = exposure_scene(&mut renderer, &ctx, 0.01, &settings, 0.0);
    assert!(unbounded > room + 10.0, "{unbounded} vs {room}");
}

#[test]
fn the_exposure_meter_reads_back_with_a_fixed_exposure() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = dark_settings();
    settings.tonemapper = Tonemapper::Aces;
    assert!(renderer.exposure_meter().is_none(), "off by default");
    renderer.set_exposure_metering(true);
    // Middle grey (0.18) fills the view: an average of 0 EV.
    exposure_scene(&mut renderer, &ctx, 0.18, &settings, 0.0);
    let grey = renderer
        .read_exposure_meter(&ctx)
        .expect("a reading")
        .clone();
    assert!(!grey.auto_exposure);
    assert!(grey.average_ev.abs() < 0.3, "{grey:?}");
    assert!(grey.exposure_stops.abs() < 1e-3);
    let total: f32 = grey.histogram.iter().sum();
    assert!((total - 1.0).abs() < 0.01, "shares sum to one: {total}");
    let peak = grey
        .histogram
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, _)| ember_renderer::ExposureMeter::bin_ev(i))
        .unwrap();
    assert!(peak.abs() < 0.5, "the histogram peaks at 0 EV: {peak}");
    // Sixteen times brighter: four stops more.
    exposure_scene(&mut renderer, &ctx, 0.18 * 16.0, &settings, 0.0);
    let bright = renderer
        .read_exposure_meter(&ctx)
        .expect("a reading")
        .clone();
    assert!((bright.average_ev - 4.0).abs() < 0.3, "{bright:?}");
    // The fixed exposure is reported, not metered.
    settings.exposure = 4.0;
    exposure_scene(&mut renderer, &ctx, 0.18, &settings, 0.0);
    let exposed = renderer
        .read_exposure_meter(&ctx)
        .expect("a reading")
        .clone();
    assert!((exposed.exposure_stops - 2.0).abs() < 1e-3 && exposed.average_ev.abs() < 0.3);
    assert!((exposed.applied_stops() - 2.0).abs() < 1e-3);
}

#[test]
fn false_colour_bands_the_exposure_in_stops() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let settings = dark_settings();
    let colour = |renderer: &mut ember_renderer::Renderer, radiance: f32| {
        let wall = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(50.0), 0));
        let material = MaterialParams {
            emissive: Vec3::splat(radiance),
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
            debug_view: DebugView::FalseColor,
            ..FrameDesc::new(camera, &settings)
        };
        let img = render(renderer, &ctx, &frame, 32, 32);
        renderer.destroy_mesh(wall);
        img.pixel(16, 16)
    };
    // Middle grey is green, ten times brighter (3.3 stops) yellow, far brighter red, far
    // darker blue or purple.
    let grey = colour(&mut renderer, 0.18);
    assert!(
        grey[1] > grey[0] + 60 && grey[1] > grey[2] + 60,
        "green: {grey:?}"
    );
    let yellow = colour(&mut renderer, 1.8);
    assert!(
        yellow[0] > 180 && yellow[1] > 180 && yellow[2] < 80,
        "yellow: {yellow:?}"
    );
    let clip = colour(&mut renderer, 100.0);
    assert!(
        clip[0] > 200 && clip[1] < 40 && clip[2] < 40,
        "red: {clip:?}"
    );
    let dark = colour(&mut renderer, 0.18 / 32.0);
    assert!(dark[2] > dark[1] && dark[2] > 100, "blue: {dark:?}");
}

#[test]
fn environment_rotation_intensity_and_tint() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    renderer
        .set_environment_hdr(&ctx, Some(common::hdri()))
        .expect("hdri");
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 32, 16));
    let draws = [draw(sphere, gray(0.8, 1.0), Mat4::IDENTITY, false)];
    let mut settings = plain_settings();
    settings.fxaa = false;
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 3.0), Vec3::ZERO, 1.2, 0.1, 100.0);
    fn frame<'a>(
        draws: &'a [ember_renderer::DrawItem],
        camera: CameraDesc,
        s: &'a RenderSettings,
    ) -> FrameDesc<'a> {
        FrameDesc {
            draws,
            ..FrameDesc::new(camera, s)
        }
    }
    let (w, h) = (96, 64);
    let base = render(&mut renderer, &ctx, &frame(&draws, camera, &settings), w, h);
    let mut rotated = settings.clone();
    rotated.environment_rotation = 2.0;
    let img = render(&mut renderer, &ctx, &frame(&draws, camera, &rotated), w, h);
    assert!(max_channel_diff(&base, &img) > 20, "the sky moved");
    let mut no_sky = settings.clone();
    no_sky.sky_intensity = 0.0;
    let img = render(&mut renderer, &ctx, &frame(&draws, camera, &no_sky), w, h);
    assert!(img.mean_luma(2, 2, 1) < 1.0, "sky hidden");
    assert!(
        img.mean_luma(48, 32, 2) > 20.0,
        "sphere still lit by the environment"
    );
    let mut tinted = settings.clone();
    tinted.sky_tint = Vec3::new(1.0, 0.2, 0.2);
    let img = render(&mut renderer, &ctx, &frame(&draws, camera, &tinted), w, h);
    let ratio = |c: Vec3| c.x / c.z.max(1.0);
    let (sky, base_sky) = (img.mean_rgb(2, 2, 1), base.mean_rgb(2, 2, 1));
    let (lit, base_lit) = (img.mean_rgb(48, 32, 2), base.mean_rgb(48, 32, 2));
    assert!(
        ratio(sky) > ratio(base_sky) * 1.8,
        "sky tinted: {sky} vs {base_sky}"
    );
    assert!(
        ratio(lit) > ratio(base_lit) * 1.5,
        "ambient tinted: {lit} vs {base_lit}"
    );
}

/// A plane with a known material seen from above, in a debug view.
fn debug_view_pixel(view: DebugView) -> Option<[u8; 4]> {
    let (ctx, mut renderer) = setup()?;
    let floor = ground(&mut renderer, &ctx, 20.0);
    let material = MaterialParams::color(Vec4::new(0.8, 0.2, 0.1, 1.0), 0.7, 0.3);
    let draws = [draw(floor, material, Mat4::IDENTITY, false)];
    let mut settings = RenderSettings::default();
    settings.ssao.enabled = false;
    let points = [PointLightDesc {
        position: Vec3::new(0.0, 1.0, 0.0),
        range: 30.0,
        ..PointLightDesc::default()
    }];
    let frame = FrameDesc {
        draws: &draws,
        point_lights: &points,
        debug_view: view,
        sun: Some(DirectionalLightDesc::default()),
        ..FrameDesc::new(top_down_camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 32, 32);
    Some(img.pixel(16, 16))
}

#[test]
fn debug_views_produce_expected_channels() {
    let Some(unlit) = debug_view_pixel(DebugView::Unlit) else {
        return;
    };
    let close = |p: [u8; 4], e: [f32; 3], tol: f32| {
        p.iter()
            .zip(e)
            .all(|(a, b)| (f32::from(*a) - b).abs() <= tol)
    };
    let albedo = [srgb_encode(0.8), srgb_encode(0.2), srgb_encode(0.1)];
    assert!(close(unlit, albedo, 2.0), "unlit {unlit:?} vs {albedo:?}");
    let normals = debug_view_pixel(DebugView::Normals).expect("gpu");
    assert!(
        close(normals, [127.5, 255.0, 127.5], 2.0),
        "normals {normals:?}"
    );
    let rough = debug_view_pixel(DebugView::Roughness).expect("gpu");
    assert!(close(rough, [76.5; 3], 2.0), "roughness {rough:?}");
    let metal = debug_view_pixel(DebugView::Metallic).expect("gpu");
    assert!(close(metal, [178.5; 3], 2.0), "metallic {metal:?}");
    let ao = debug_view_pixel(DebugView::AmbientOcclusion).expect("gpu");
    assert!(close(ao, [255.0; 3], 1.0), "unoccluded {ao:?}");
    let lighting = debug_view_pixel(DebugView::LightingOnly).expect("gpu");
    assert!(
        lighting[0].abs_diff(lighting[2]) <= 3,
        "lighting only ignores the red albedo: {lighting:?}"
    );
    let complexity = debug_view_pixel(DebugView::LightComplexity).expect("gpu");
    assert!(
        complexity[2] > 200 && complexity[0] < 60,
        "one light: blue {complexity:?}"
    );
    let lit = debug_view_pixel(DebugView::Lit).expect("gpu");
    assert!(lit[0] > lit[2], "lit keeps the albedo {lit:?}");
    // Indirect lighting: the sky's light alone on the grey material, so darker than all
    // the lights together and not tinted by the red albedo.
    let luma = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    let indirect = debug_view_pixel(DebugView::IndirectLighting).expect("gpu");
    assert!(
        luma(indirect) > 0 && luma(indirect) < luma(lighting),
        "indirect {indirect:?} vs all lighting {lighting:?}"
    );
    assert!(
        indirect[0] <= indirect[2] + 3,
        "indirect ignores the red albedo: {indirect:?}"
    );
    // Reflections: only the reflected sky, dimmer than the lit image.
    let reflections = debug_view_pixel(DebugView::Reflections).expect("gpu");
    assert!(
        luma(reflections) > 0 && luma(reflections) < luma(lit),
        "reflections {reflections:?} vs lit {lit:?}"
    );
}

#[test]
fn overdraw_counts_layers_and_wireframe_draws_edges() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let quad = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(2.0), 0));
    let blend = MaterialParams {
        alpha_mode: ember_renderer::AlphaMode::Blend,
        ..MaterialParams::color(Vec4::new(1.0, 1.0, 1.0, 0.5), 0.0, 1.0)
    };
    // Three stacked layers in the center (two opaque, one blended), one at the edge.
    let draws = [
        draw(quad, gray(0.5, 1.0), Mat4::IDENTITY, false),
        draw(
            quad,
            gray(0.5, 1.0),
            Mat4::from_translation(Vec3::new(0.0, 0.5, 0.0)),
            false,
        ),
        draw(
            quad,
            blend,
            Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
            false,
        ),
    ];
    let settings = plain_settings();
    let camera = top_down_camera();
    let frame = FrameDesc {
        draws: &draws,
        debug_view: DebugView::Overdraw,
        ..FrameDesc::new(camera, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    img.save("overdraw");
    let center = img.pixel(32, 32);
    let empty = img.pixel(1, 1);
    assert_eq!(&empty[..3], &[0, 0, 0], "nothing drawn");
    // Three layers: between blue (1) and green (4).
    assert!(
        center[1] > 100 && center[2] > 60 && center[0] < 60,
        "{center:?}"
    );

    let lit = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &draws[..1],
            ..FrameDesc::new(camera, &settings)
        },
        64,
        64,
    );
    let wire = render(
        &mut renderer,
        &ctx,
        &FrameDesc {
            draws: &draws[..1],
            debug_view: DebugView::Wireframe,
            ..FrameDesc::new(camera, &settings)
        },
        64,
        64,
    );
    wire.save("wireframe");
    // The quad's edges (outline and diagonal) are drawn in orange.
    let orange = wire
        .pixels
        .chunks(4)
        .filter(|p| p[0] > 200 && p[0] > p[2].saturating_add(60))
        .count();
    assert!(orange > 30, "edges drawn ({orange} pixels)");
    assert!(max_channel_diff(&lit, &wire) > 50);
}

/// Ambient occlusion (debug view, 0-255) at a box/floor crease, on the box's base, on open
/// floor and on the box's flat top.
fn ao_values(radius: f32, intensity: f32) -> Option<[f32; 4]> {
    let (ctx, mut renderer) = setup()?;
    let floor = ground(&mut renderer, &ctx, 30.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(2.0));
    let mut settings = RenderSettings::default();
    settings.ssao.radius = radius;
    settings.ssao.intensity = intensity;
    let draws = [
        draw(floor, gray(0.8, 1.0), Mat4::IDENTITY, false),
        draw(
            cube,
            gray(0.8, 1.0),
            Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
            false,
        ),
    ];
    let camera = CameraDesc::look_at(
        Vec3::new(3.0, 4.0, 6.0),
        Vec3::new(0.0, 0.5, 0.0),
        0.9,
        0.1,
        100.0,
    );
    let frame = FrameDesc {
        draws: &draws,
        debug_view: DebugView::AmbientOcclusion,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (320, 240);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save(&format!("ao_r{radius}_i{intensity}"));
    let at = |p: Vec3| {
        let (x, y) = project(&camera, w, h, p);
        img.mean_luma(x, y, 1)
    };
    Some([
        at(Vec3::new(0.0, 0.0, 1.06)),
        at(Vec3::new(0.0, 0.06, 1.0)),
        at(Vec3::new(4.0, 0.0, 3.0)),
        at(Vec3::new(0.0, 2.0, 0.0)),
    ])
}

#[test]
fn ssao_is_strong_in_creases_and_absent_on_flat_surfaces() {
    let Some([crease, base, open, top]) = ao_values(0.5, 1.0) else {
        return;
    };
    // Display values: 255 is unoccluded.
    assert!(crease < 150.0, "floor at the crease: {crease}");
    assert!(base < 170.0, "box base at the crease: {base}");
    assert!(open > 245.0, "open floor: {open}");
    assert!(top > 245.0, "flat box top: {top}");
    // Intensity is an exponent: higher values darken creases further, never flat areas.
    let [crease_strong, _, open_strong, _] = ao_values(0.5, 3.0).expect("gpu");
    assert!(crease_strong < crease * 0.7, "{crease_strong} vs {crease}");
    assert!(open_strong > 240.0, "{open_strong}");
    // A larger radius reaches further from the crease.
    let far_point = |r: f32| ao_values(r, 1.0).map(|v| v[0]).expect("gpu");
    assert!(far_point(1.5) <= far_point(0.5) + 1.0);
}

/// SSAO is computed at half resolution and upsampled with depth-aware weights: a panel
/// floating in front of a dark crease must not pick up the crease's occlusion along its
/// silhouette, wherever its edges fall on the half-resolution grid (four image widths).
#[test]
fn ssao_does_not_bleed_across_silhouettes() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 30.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(2.0));
    let panel = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mut settings = RenderSettings::default();
    settings.ssao.radius = 0.5;
    settings.ssao.intensity = 3.0;
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    // Two metres in front of the crease at the box's base, covering it on screen.
    let draws = [
        draw(floor, gray(0.3, 1.0), Mat4::IDENTITY, false),
        draw(
            cube,
            gray(0.3, 1.0),
            Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
            false,
        ),
        draw(
            panel,
            gray(1.0, 1.0),
            Mat4::from_scale_rotation_translation(
                Vec3::new(0.8, 0.4, 0.05),
                Quat::IDENTITY,
                Vec3::new(0.0, 1.0, 3.0),
            ),
            false,
        ),
    ];
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 3.0, 7.0),
        Vec3::new(0.0, 0.0, 1.0),
        0.9,
        0.1,
        100.0,
    );
    for w in 320..324 {
        let h = 240;
        let mut view = |debug_view| {
            let frame = FrameDesc {
                draws: &draws,
                debug_view,
                ..FrameDesc::new(camera, &settings)
            };
            render(&mut renderer, &ctx, &frame, w, h)
        };
        let unlit = view(DebugView::Unlit);
        let ao = view(DebugView::AmbientOcclusion);
        let is_panel = |x: u32, y: u32| unlit.luma(x, y) > 250.0;
        let mut checked = 0;
        let mut darkest = 255.0f32;
        for y in 0..h {
            for x in 0..w {
                // Pixels the panel covers completely (antialiased outline pixels are
                // darker in the unlit view).
                if is_panel(x, y) {
                    checked += 1;
                    darkest = darkest.min(ao.luma(x, y));
                }
            }
        }
        assert!(checked > 300, "width {w}: panel pixels: {checked}");
        // The crease behind it is dark; the floating panel is open.
        let (cx, cy) = project(&camera, w, h, Vec3::new(0.85, 0.0, 1.06));
        let crease = ao.mean_luma(cx, cy, 1);
        assert!(crease < 100.0, "width {w}: crease: {crease}");
        // (The crease reads below 100; a pixel that picked up its occlusion reads ~120.)
        assert!(
            darkest > 220.0,
            "width {w}: occlusion bled onto the panel: {darkest}"
        );
    }
}

/// Counts pixels that are neither background nor fully covered.
fn edge_pixels(img: &Image) -> usize {
    img.pixels
        .chunks(4)
        .filter(|p| p[0] > 20 && p[0] < 200)
        .count()
}

#[test]
fn msaa_antialiases_edges() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let draws = [draw(
        cube,
        MaterialParams {
            emissive: Vec3::ONE,
            ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
        },
        Mat4::from_rotation_z(0.3),
        false,
    )];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.6, 0.1, 50.0);
    let mut counts = Vec::new();
    for samples in [1, 2, 4, 8] {
        let mut settings = dark_settings();
        settings.msaa_samples = samples;
        settings.ssao.enabled = true;
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(camera, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, 96, 96);
        img.save(&format!("msaa_{samples}"));
        // The cube interior is fully covered either way.
        assert!(img.pixel(48, 48)[0] > 250, "{samples}x");
        counts.push(edge_pixels(&img));
    }
    assert!(counts[0] < 10, "aliased edges without MSAA: {}", counts[0]);
    assert!(
        counts[2] > counts[0] + 40,
        "4x MSAA smooths edges: {counts:?}"
    );
    // MSAA combines with transparency, debug lines and the wireframe overlay.
    let mut settings = dark_settings();
    settings.msaa_samples = 4;
    let lines = [ember_renderer::DebugLine {
        a: Vec3::new(-2.0, 0.0, 0.0),
        b: Vec3::new(2.0, 0.0, 0.0),
        color: Vec4::new(0.0, 1.0, 0.0, 1.0),
        depth_test: true,
    }];
    let frame = FrameDesc {
        draws: &draws,
        debug_lines: &lines,
        debug_triangles: &[],
        debug_view: DebugView::Wireframe,
        ..FrameDesc::new(camera, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 96, 96);
    img.save("msaa_lines");
    let green = (45..52).map(|y| img.pixel(4, y)[1]).max().unwrap_or(0);
    assert!(green > 200, "depth-tested line drawn with MSAA: {green}");
}

#[test]
fn orthographic_camera_keeps_sizes_constant_with_depth() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let white = MaterialParams {
        emissive: Vec3::ONE,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    };
    let draws = [
        draw(
            cube,
            white,
            Mat4::from_translation(Vec3::new(-2.0, 0.0, -2.0)),
            false,
        ),
        draw(
            cube,
            white,
            Mat4::from_translation(Vec3::new(2.0, 0.0, -20.0)),
            false,
        ),
    ];
    let settings = dark_settings();
    let camera = CameraDesc::orthographic(
        Vec3::new(0.0, 0.0, 5.0),
        Vec3::new(0.0, 0.0, 0.0),
        4.0,
        0.1,
        100.0,
    );
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 160, 80);
    img.save("orthographic");
    let width = |x0: u32, x1: u32| (x0..x1).filter(|&x| img.pixel(x, 40)[0] > 128).count();
    let near = width(0, 80);
    let far = width(80, 160);
    // Half height 4 over 80 pixels: a unit cube spans 10 pixels at any depth.
    assert!((9..=11).contains(&near) && near == far, "{near} vs {far}");
}

#[test]
fn material_samplers_filter_and_wrap() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // 2x2 checker magnified across the quad.
    let checker = [
        255u8, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255,
    ];
    let tex = renderer
        .create_texture_rgba8(&ctx, 2, 2, &checker, true)
        .expect("texture");
    let quad = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(4.0), 0));
    let settings = dark_settings();
    let camera = top_down_camera();
    let shot = |renderer: &mut ember_renderer::Renderer, sampler: SamplerOptions| {
        let material = MaterialParams {
            emissive: Vec3::ONE,
            emissive_texture: Some(tex),
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            sampler,
            ..MaterialParams::default()
        };
        let draws = [draw(quad, material, Mat4::IDENTITY, false)];
        render(
            renderer,
            &ctx,
            &FrameDesc {
                draws: &draws,
                ..FrameDesc::new(camera, &settings)
            },
            64,
            64,
        )
    };
    let linear = shot(&mut renderer, SamplerOptions::default());
    let nearest = shot(
        &mut renderer,
        SamplerOptions {
            filter: TextureFilter::Nearest,
            ..SamplerOptions::default()
        },
    );
    assert!(mid_tones(&linear) > 200, "bilinear blends texels");
    assert!(
        mid_tones(&nearest) < mid_tones(&linear) / 4,
        "nearest keeps hard texels"
    );
}

/// Pixels of `img` between black and white (blended texels).
fn mid_tones(img: &Image) -> usize {
    img.pixels
        .chunks(4)
        .filter(|p| p[0] > 40 && p[0] < 215)
        .count()
}

/// A checker of 2×2 texels, `n` texels wide, as PNG.
fn checker_png(n: u32) -> Vec<u8> {
    let pixels: Vec<u8> = (0..n * n)
        .flat_map(|i| {
            let v = if (i % n + i / n).is_multiple_of(2) {
                255
            } else {
                0
            };
            [v, v, v, 255]
        })
        .collect();
    ember_renderer::glb::encode_png(n, n, &pixels).expect("png")
}

#[test]
fn texture_samplers_apply_per_slot_and_from_gltf() {
    use ember_renderer::TextureWrap;
    use ember_renderer::glb::{GlbBuilder, GlbMaterial, GlbNode, PrimitiveAttributes};
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let checker = [
        255u8, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255,
    ];
    let tex = renderer
        .create_texture_rgba8(&ctx, 2, 2, &checker, true)
        .expect("texture");
    let quad = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(4.0), 0));
    let settings = dark_settings();
    let camera = top_down_camera();
    let shoot = |renderer: &mut ember_renderer::Renderer, material: MaterialParams| {
        let draws = [draw(quad, material, Mat4::IDENTITY, false)];
        render(
            renderer,
            &ctx,
            &FrameDesc {
                draws: &draws,
                ..FrameDesc::new(camera, &settings)
            },
            64,
            64,
        )
    };
    let emissive = MaterialParams {
        emissive: Vec3::ONE,
        emissive_texture: Some(tex),
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        ..MaterialParams::default()
    };
    let nearest = SamplerOptions {
        filter: TextureFilter::Nearest,
        ..SamplerOptions::default()
    };
    // The emissive slot's own sampler wins over the material's, in both directions; another
    // slot's sampler does not touch it.
    let mut smooth_slot = emissive;
    smooth_slot.sampler = nearest;
    smooth_slot.texture_samplers[4] = Some(SamplerOptions::default());
    let mut hard_slot = emissive;
    hard_slot.texture_samplers[4] = Some(nearest);
    let mut other_slot = emissive;
    other_slot.texture_samplers[0] = Some(nearest);
    let smooth = mid_tones(&shoot(&mut renderer, smooth_slot));
    let hard = mid_tones(&shoot(&mut renderer, hard_slot));
    let other = mid_tones(&shoot(&mut renderer, other_slot));
    assert!(smooth > 200, "linear emissive slot blends texels: {smooth}");
    assert!(
        hard < smooth / 4,
        "nearest emissive slot keeps hard texels: {hard}"
    );
    assert!(
        other > 200,
        "the base colour's sampler leaves emission alone: {other}"
    );

    // A glTF model's sampler reaches the GPU: the same quad with a nearest-filtered emissive
    // checker (and a linear base colour) renders hard texels.
    let mut b = GlbBuilder::new();
    let image = b.add_png_image(checker_png(2));
    let base = b.add_png_image(checker_png(2));
    b.set_texture_sampler(
        image,
        SamplerOptions {
            wrap_u: TextureWrap::Clamp,
            ..nearest
        },
    );
    let material = b.add_material(GlbMaterial {
        base_color: [0.0, 0.0, 0.0, 1.0],
        base_color_texture: Some(base),
        emissive: [1.0, 1.0, 1.0],
        emissive_texture: Some(image),
        ..GlbMaterial::default()
    });
    let mesh = b.add_mesh(
        "Quad",
        &[(
            &MeshData::plane(Vec2::splat(4.0), 0),
            Some(material),
            PrimitiveAttributes::default(),
        )],
    );
    b.add_node(GlbNode {
        name: "Quad".into(),
        mesh: Some(mesh),
        ..GlbNode::default()
    });
    let glb = b.to_glb().expect("glb");
    let model = renderer.import_gltf(&ctx, &glb, &|_| None).expect("import");
    let (_, params) = model.nodes[0].primitives[0];
    assert_eq!(params.slot_samplers()[4].filter, TextureFilter::Nearest);
    assert_eq!(params.slot_samplers()[4].wrap_u, TextureWrap::Clamp);
    assert_eq!(params.slot_samplers()[0], SamplerOptions::default());
    let imported = mid_tones(&shoot(&mut renderer, params));
    assert!(imported < smooth / 4, "glTF nearest sampler: {imported}");

    // Textures carry their mipmap choice: an external image set to no mipmaps uploads one
    // level, the others a full chain.
    let mut scene = ember_renderer::gltf_import::parse_gltf(&glb, &|_| None).expect("parse");
    let mut b = GlbBuilder::new();
    let big = b.add_png_image(checker_png(16));
    b.add_material(GlbMaterial {
        base_color_texture: Some(big),
        ..GlbMaterial::default()
    });
    let big_scene = ember_renderer::gltf_import::parse_gltf(&b.to_glb().expect("glb"), &|_| None)
        .expect("parse");
    scene.textures.extend(big_scene.textures);
    let last = scene.textures.len() - 1;
    scene.textures[last].mipmaps = false;
    let model2 = renderer.import_parsed_gltf(&ctx, &scene).expect("import");
    let levels: Vec<u32> = model2
        .textures
        .iter()
        .map(|t| renderer.texture_mip_levels(*t).expect("live texture"))
        .collect();
    assert_eq!(levels.len(), 3);
    assert_eq!(levels[..2], [2, 2], "2×2 images with mipmaps");
    assert_eq!(levels[2], 1, "a 16×16 image without mipmaps");
    for t in model.textures.iter().chain(&model2.textures) {
        renderer.destroy_texture(*t);
    }
}

#[test]
fn garbage_look_dev_settings_render_finite_images() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 10.0);
    let mut s = RenderSettings {
        sky_intensity: f32::NAN,
        sky_tint: Vec3::new(f32::INFINITY, -1.0, f32::NAN),
        environment_rotation: f32::INFINITY,
        msaa_samples: 1000,
        ..RenderSettings::default()
    };
    s.fog.enabled = true;
    s.fog.density = f32::NAN;
    s.fog.start = f32::INFINITY;
    s.fog.end = -5.0;
    s.fog.height_fog = true;
    s.fog.height_falloff = 0.0;
    s.fog.height_density = f32::INFINITY;
    s.fog.color = Vec3::NAN;
    s.grading.contrast = f32::NAN;
    s.grading.gamma = Vec3::ZERO;
    s.grading.temperature = f32::INFINITY;
    s.grading.exposure_compensation = 1e9;
    s.auto_exposure.enabled = true;
    s.auto_exposure.min_ev = f32::NAN;
    s.auto_exposure.max_ev = -100.0;
    s.ssao.samples = 0;
    s.ssao.direct_lighting_strength = f32::NAN;
    s.shadows.local_atlas_resolution = 0;
    s.shadows.local_tile_resolution = u32::MAX;
    s.shadows.max_local_shadows = u32::MAX;
    let spots = [
        SpotLightDesc {
            position: Vec3::new(0.0, 2.0, 0.0),
            inner_angle: f32::NAN,
            outer_angle: f32::INFINITY,
            ..SpotLightDesc::default()
        },
        SpotLightDesc {
            direction: Vec3::ZERO,
            ..SpotLightDesc::default()
        },
        SpotLightDesc {
            intensity: f32::NAN,
            ..SpotLightDesc::default()
        },
    ];
    let points = [PointLightDesc {
        position: Vec3::new(1.0, 1.0, 0.0),
        range: f32::INFINITY,
        cast_shadows: true,
        ..PointLightDesc::default()
    }];
    let mut camera = top_down_camera();
    camera.exposure_compensation = f32::NAN;
    camera.ortho_half_height = Some(-3.0);
    let draws = [draw(floor, gray(0.5, 0.5), Mat4::IDENTITY, true)];
    for view in DebugView::ALL {
        let frame = FrameDesc {
            draws: &draws,
            spot_lights: &spots,
            point_lights: &points,
            debug_view: view,
            delta_time: f32::NAN,
            ..FrameDesc::new(camera, &s)
        };
        let img = render(&mut renderer, &ctx, &frame, 48, 32);
        assert_eq!(img.pixels.len(), 48 * 32 * 4, "{view:?}");
    }
}
