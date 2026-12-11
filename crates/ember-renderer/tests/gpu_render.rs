//! GPU integration tests. Each test renders headlessly and inspects the read-back pixels.
//! Tests skip (with a log line) when no GPU adapter is available.

mod common;

use common::*;
use ember_renderer::glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use ember_renderer::wgpu;
use ember_renderer::{
    CameraDesc, DebugLine, DebugTriangle, DirectionalLightDesc, FrameDesc, MaterialParams,
    MeshData, PointLightDesc, RenderError, RenderSettings, Tonemapper,
};

#[test]
fn empty_scene_renders_procedural_sky() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let settings = RenderSettings::default();
    let camera = CameraDesc::look_at(Vec3::ZERO, Vec3::new(0.0, 0.3, -1.0), 1.2, 0.1, 100.0);
    let img = render(
        &mut renderer,
        &ctx,
        &FrameDesc::new(camera, &settings),
        96,
        64,
    );
    img.save("empty_scene");
    let top = img.mean_rgb(48, 2, 2);
    let horizon = img.mean_rgb(48, 50, 2);
    assert!(top.z > top.x + 20.0, "zenith should be blue, got {top}");
    assert!(
        horizon.length() > 100.0,
        "horizon should be bright, got {horizon}"
    );
    assert!(img.pixels.chunks(4).all(|p| p[3] == 255));

    // Without the skybox the clear color is visible instead.
    let mut no_sky = RenderSettings {
        show_skybox: false,
        clear_color: Vec3::new(1.0, 0.0, 0.0),
        tonemapper: Tonemapper::None,
        ..RenderSettings::default()
    };
    no_sky.bloom.enabled = false;
    let img = render(
        &mut renderer,
        &ctx,
        &FrameDesc::new(camera, &no_sky),
        32,
        32,
    );
    assert_eq!(img.pixel(16, 16), [255, 0, 0, 255]);
}

#[test]
fn lit_cube_face_is_brighter_than_unlit_face() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let settings = plain_settings();
    let draws = [draw(cube, gray(0.8, 0.6), Mat4::IDENTITY, true)];
    // Looking at the +X and +Z faces; the sun shines onto +X.
    let camera = CameraDesc::look_at(Vec3::new(2.0, 1.2, 2.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(-1.0, -0.2, 0.0),
            color: Vec3::ONE,
            intensity: 4.0,
            cast_shadows: false,
            ..Default::default()
        }),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (128, 128);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save("lit_cube");
    let (xp, yp) = project(&camera, w, h, Vec3::new(0.5, 0.0, 0.0));
    let (xz, yz) = project(&camera, w, h, Vec3::new(0.0, 0.0, 0.5));
    let lit = img.mean_luma(xp, yp, 3);
    let unlit = img.mean_luma(xz, yz, 3);
    assert!(lit > unlit + 40.0, "lit face {lit} vs unlit face {unlit}");
    assert!(
        unlit > 10.0,
        "ambient light keeps the unlit face visible ({unlit})"
    );
}

/// Floor + floating box; returns the luminance under the box and in open floor.
fn shadow_scene(enabled: bool, cascades: u32) -> Option<(f32, f32, Image)> {
    let (ctx, mut renderer) = setup()?;
    let floor = ground(&mut renderer, &ctx, 20.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mut settings = plain_settings();
    settings.shadows.enabled = enabled;
    settings.shadows.cascades = cascades;
    let draws = [
        draw(floor, gray(0.7, 0.9), Mat4::IDENTITY, true),
        draw(
            cube,
            gray(0.7, 0.9),
            Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
            true,
        ),
    ];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(0.0, -1.0, 0.0),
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
    // Directly below the cube (in front of it so the cube does not hide the spot).
    let (xs, ys) = project(&camera, w, h, Vec3::new(0.0, 0.0, 0.3));
    let (xl, yl) = project(&camera, w, h, Vec3::new(3.0, 0.0, 0.3));
    Some((img.mean_luma(xs, ys, 2), img.mean_luma(xl, yl, 2), img))
}

#[test]
fn directional_light_casts_measurable_shadow() {
    let Some((shadowed, lit, img)) = shadow_scene(true, 4) else {
        return;
    };
    img.save("shadow_on");
    let Some((unshadowed, lit_off, img_off)) = shadow_scene(false, 4) else {
        return;
    };
    img_off.save("shadow_off");
    assert!(
        shadowed < unshadowed - 40.0,
        "shadow {shadowed} vs no shadow {unshadowed}"
    );
    // Away from the caster, enabling shadows changes nothing (no acne).
    assert!((lit - lit_off).abs() < 3.0, "open floor {lit} vs {lit_off}");
    // Every cascade count works.
    for cascades in 1..=3 {
        let Some((s, l, _)) = shadow_scene(true, cascades) else {
            return;
        };
        assert!(s < l - 40.0, "{cascades} cascades: shadow {s} vs lit {l}");
    }
}

#[test]
fn shadow_edges_are_filtered_into_a_smooth_penumbra() {
    // The PCF kernel stops after five of its taps when they agree; the edge of a shadow
    // must still get the whole kernel (a gradual ramp, no speckles or steps), and a caster
    // narrower than the kernel must still cast a shadow.
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 20.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let bar = renderer.create_mesh(&ctx, &MeshData::cuboid(Vec3::new(0.2, 0.05, 2.0)));
    let mut settings = plain_settings();
    settings.shadows.enabled = true;
    settings.shadows.cascades = 1;
    settings.shadows.resolution = 512;
    settings.shadows.pcf_radius = 3.0;
    settings.shadows.max_distance = 20.0;
    let draws = [
        draw(floor, gray(0.7, 0.9), Mat4::IDENTITY, true),
        draw(
            cube,
            gray(0.7, 0.9),
            Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
            true,
        ),
        draw(
            bar,
            gray(0.7, 0.9),
            Mat4::from_translation(Vec3::new(-2.0, 1.5, 0.0)),
            true,
        ),
    ];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(0.0, -1.0, 0.0),
            color: Vec3::ONE,
            intensity: 4.0,
            cast_shadows: true,
            ..Default::default()
        }),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (320, 240);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save("shadow_penumbra");
    let floor_luma = |x: f32| {
        let (px, py) = project(&camera, w, h, Vec3::new(x, 0.0, 0.3));
        img.luma(px, py)
    };
    // Floor luminance from under the box's centre outwards across its shadow edge.
    let samples: Vec<f32> = (0..=40).map(|i| floor_luma(i as f32 * 0.025)).collect();
    let (dark, bright) = (samples[0], samples[40]);
    assert!(
        dark < bright - 40.0,
        "shadow {dark} vs lit {bright}: {samples:?}"
    );
    let span = bright - dark;
    let between = samples
        .iter()
        .filter(|&&l| l > dark + 0.15 * span && l < bright - 0.15 * span)
        .count();
    assert!(between >= 3, "a soft penumbra, got {samples:?}");
    for pair in samples.windows(2) {
        assert!(
            pair[1] >= pair[0] - 3.0,
            "the ramp only brightens outwards: {samples:?}"
        );
    }
    // The bar is narrower than the kernel: its four outer taps straddle it, yet no point
    // across its shadow may come out fully lit.
    let across_bar: Vec<f32> = (-10..=10)
        .map(|i| floor_luma(-2.0 + i as f32 * 0.01))
        .collect();
    let brightest = across_bar.iter().copied().fold(f32::MIN, f32::max);
    assert!(
        brightest < bright - 0.05 * span,
        "a thin caster's shadow has no lit holes: {across_bar:?} vs lit {bright}"
    );
}

/// Box standing on the floor viewed from the front; returns luminance at the crease.
fn ssao_scene(enabled: bool) -> Option<(f32, f32, Image)> {
    let (ctx, mut renderer) = setup()?;
    let floor = ground(&mut renderer, &ctx, 20.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(2.0));
    let mut settings = plain_settings();
    settings.ssao.enabled = enabled;
    settings.ssao.radius = 0.6;
    settings.ssao.intensity = 1.5;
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
        Vec3::new(0.0, 2.5, 5.0),
        Vec3::new(0.0, 0.5, 0.0),
        0.9,
        0.1,
        100.0,
    );
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (160, 120);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    // Floor right in front of the box's front face, near the crease.
    let (xc, yc) = project(&camera, w, h, Vec3::new(0.0, 0.0, 1.08));
    let (xo, yo) = project(&camera, w, h, Vec3::new(3.5, 0.0, 2.5));
    Some((img.mean_luma(xc, yc, 1), img.mean_luma(xo, yo, 1), img))
}

#[test]
fn ssao_darkens_corners() {
    let Some((crease_on, open_on, img_on)) = ssao_scene(true) else {
        return;
    };
    img_on.save("ssao_on");
    let Some((crease_off, open_off, img_off)) = ssao_scene(false) else {
        return;
    };
    img_off.save("ssao_off");
    assert!(
        crease_on < crease_off - 10.0,
        "crease with SSAO {crease_on} vs without {crease_off}"
    );
    // Open, flat floor must not be darkened noticeably.
    assert!(
        (open_on - open_off).abs() < 6.0,
        "open floor {open_on} vs {open_off}"
    );
}

fn bloom_scene(enabled: bool) -> Option<Image> {
    let (ctx, mut renderer) = setup()?;
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 32, 16));
    let mut settings = plain_settings();
    settings.bloom.enabled = enabled;
    settings.bloom.intensity = 0.5;
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    settings.ibl_intensity = 0.0;
    let material = MaterialParams {
        emissive: Vec3::new(1.0, 0.6, 0.2),
        emissive_strength: 30.0,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    };
    let draws = [draw(sphere, material, Mat4::IDENTITY, false)];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    Some(render(&mut renderer, &ctx, &frame, 128, 128))
}

#[test]
fn bloom_spreads_emissive_glow() {
    let Some(on) = bloom_scene(true) else { return };
    on.save("bloom_on");
    let Some(off) = bloom_scene(false) else {
        return;
    };
    off.save("bloom_off");
    // A ring just outside the sphere's silhouette (radius ~ 22 px at this distance).
    let ring = |img: &Image| {
        [(64, 30), (64, 98), (30, 64), (98, 64)]
            .iter()
            .map(|&(x, y)| img.mean_luma(x, y, 1))
            .sum::<f32>()
            / 4.0
    };
    let glow_on = ring(&on);
    let glow_off = ring(&off);
    assert!(
        glow_off < 2.0,
        "without bloom the background stays black ({glow_off})"
    );
    assert!(
        glow_on > glow_off + 15.0,
        "bloom glow {glow_on} vs {glow_off}"
    );
    // Far corners stay dark.
    assert!(on.mean_luma(2, 2, 1) < 40.0);
    // The sphere itself is bright in both.
    assert!(on.luma(64, 64) > 200.0 && off.luma(64, 64) > 200.0);
}

/// The bloom scene with `spread` and, when `dirt` is set, a lens dirt texture whose left
/// half is white and right half black at that intensity.
fn bloom_variant(spread: f32, dirt: Option<f32>) -> Option<Image> {
    let (ctx, mut renderer) = setup()?;
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 32, 16));
    let mut settings = plain_settings();
    settings.bloom.enabled = true;
    settings.bloom.intensity = 0.5;
    settings.bloom.spread = spread;
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    settings.ibl_intensity = 0.0;
    if let Some(intensity) = dirt {
        settings.bloom.dirt_intensity = intensity;
        let (w, h) = (16u32, 16u32);
        let pixels: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                if i % w < w / 2 {
                    [255; 4]
                } else {
                    [0, 0, 0, 255]
                }
            })
            .collect();
        let tex = renderer
            .create_texture_rgba8(&ctx, w, h, &pixels, true)
            .unwrap();
        renderer.set_lens_dirt(Some(tex));
    }
    let material = MaterialParams {
        emissive: Vec3::new(1.0, 0.6, 0.2),
        emissive_strength: 30.0,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    };
    let draws = [draw(sphere, material, Mat4::IDENTITY, false)];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 100.0);
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    Some(render(&mut renderer, &ctx, &frame, 128, 128))
}

#[test]
fn bloom_size_spreads_the_glow_and_lens_dirt_lights_it() {
    let Some(tight) = bloom_variant(0.25, None) else {
        return;
    };
    let wide = bloom_variant(2.0, None).unwrap();
    tight.save("bloom_tight");
    wide.save("bloom_wide");
    // Far from the sphere (radius ~22 px) a wide glow reaches, a tight one does not; the
    // tight one still glows right at the edge.
    let at = |img: &Image, r: u32| {
        [(64, 64 - r), (64, 64 + r), (64 - r, 64), (64 + r, 64)]
            .iter()
            .map(|&(x, y)| img.mean_luma(x, y, 1))
            .sum::<f32>()
            / 4.0
    };
    let (near_t, near_w) = (at(&tight, 25), at(&wide, 25));
    let (far_t, far_w) = (at(&tight, 50), at(&wide, 50));
    assert!(far_w > far_t + 5.0, "far: wide {far_w} vs tight {far_t}");
    assert!(far_t < 10.0, "a tight glow stays close: {far_t}");
    assert!(
        near_t > 20.0 && near_w > near_t,
        "near: tight {near_t}, wide {near_w}"
    );

    // Lens dirt white on the left: the glow left of the sphere outshines the right.
    let plain = bloom_variant(1.0, None).unwrap();
    let dirty = bloom_variant(1.0, Some(3.0)).unwrap();
    dirty.save("bloom_dirt");
    let (l, r) = (
        dirty.mean_luma(64 - 32, 64, 1),
        dirty.mean_luma(64 + 32, 64, 1),
    );
    assert!(l > r + 10.0, "dirt left {l} vs right {r}");
    let (pl, pr) = (
        plain.mean_luma(64 - 32, 64, 1),
        plain.mean_luma(64 + 32, 64, 1),
    );
    assert!(
        (pl - pr).abs() < 10.0 && l > pl + 10.0,
        "without dirt both sides alike: {pl} vs {pr} (dirt left {l})"
    );
    assert!((r - pr).abs() < 3.0, "black dirt adds nothing: {r} vs {pr}");
}

#[test]
fn tonemappers_differ_and_stay_in_range() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 32, 16));
    let floor = ground(&mut renderer, &ctx, 10.0);
    let draws = [
        draw(
            sphere,
            MaterialParams::color(Vec4::new(0.9, 0.2, 0.1, 1.0), 0.0, 0.3),
            Mat4::from_translation(Vec3::Y * 0.5),
            true,
        ),
        draw(floor, gray(0.5, 0.8), Mat4::IDENTITY, true),
    ];
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 1.5, 3.0),
        Vec3::new(0.0, 0.4, 0.0),
        1.0,
        0.1,
        50.0,
    );
    let mut images = Vec::new();
    for tonemapper in [Tonemapper::Aces, Tonemapper::AgX, Tonemapper::None] {
        let settings = RenderSettings {
            tonemapper,
            exposure: 1.5,
            ..RenderSettings::default()
        };
        let frame = FrameDesc {
            sun: Some(DirectionalLightDesc::default()),
            draws: &draws,
            ..FrameDesc::new(camera, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, 96, 72);
        img.save(&format!("tonemap_{tonemapper:?}"));
        assert!(
            img.total_luma() > 20.0,
            "{tonemapper:?} produced a dark image"
        );
        assert!(img.pixels.chunks(4).all(|p| p[3] == 255));
        images.push(img);
    }
    let diff = |a: &Image, b: &Image| {
        a.pixels
            .iter()
            .zip(&b.pixels)
            .map(|(x, y)| f32::from(x.abs_diff(*y)))
            .sum::<f32>()
            / a.pixels.len() as f32
    };
    assert!(diff(&images[0], &images[1]) > 2.0, "ACES vs AgX");
    assert!(diff(&images[0], &images[2]) > 2.0, "ACES vs None");
    assert!(diff(&images[1], &images[2]) > 2.0, "AgX vs None");
    // Clamping without a curve saturates more pixels than the filmic curves.
    let saturated = |img: &Image| {
        img.pixels
            .chunks(4)
            .filter(|p| p[..3].contains(&255))
            .count()
    };
    assert!(saturated(&images[2]) >= saturated(&images[0]));
}

#[test]
fn resizing_between_renders() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let settings = RenderSettings::default();
    let draws = [draw(cube, gray(0.8, 0.5), Mat4::IDENTITY, true)];
    let camera = CameraDesc::look_at(Vec3::new(2.0, 2.0, 3.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc::default()),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let a = render(&mut renderer, &ctx, &frame, 64, 64);
    for (w, h) in [(200, 100), (33, 17), (1, 1), (7, 300), (64, 64)] {
        let img = render(&mut renderer, &ctx, &frame, w, h);
        assert_eq!(img.pixels.len(), (w * h * 4) as usize);
    }
    let b = render(&mut renderer, &ctx, &frame, 64, 64);
    assert_eq!(
        a.pixels, b.pixels,
        "rendering is deterministic across resizes"
    );
    assert!(matches!(
        renderer.render_to_rgba(&ctx, &frame, 0, 10),
        Err(RenderError::InvalidInput(_))
    ));
    assert!(matches!(
        renderer.render_to_rgba(&ctx, &frame, 1 << 20, 10),
        Err(RenderError::LimitExceeded(_))
    ));
}

#[test]
fn thousands_of_draws() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(0.4));
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.25, 12, 6));
    let mut draws = Vec::new();
    for i in 0..60 {
        for j in 0..60 {
            let mesh = if (i + j) % 2 == 0 { cube } else { sphere };
            let color = Vec4::new(i as f32 / 60.0, j as f32 / 60.0, 0.5, 1.0);
            draws.push(draw(
                mesh,
                MaterialParams::color(color, (i % 2) as f32, 0.5),
                Mat4::from_translation(Vec3::new(i as f32 - 30.0, 0.0, j as f32 - 60.0)),
                true,
            ));
        }
    }
    assert_eq!(draws.len(), 3600);
    let settings = RenderSettings::default();
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 12.0, 10.0),
        Vec3::new(0.0, 0.0, -20.0),
        1.0,
        0.1,
        200.0,
    );
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc::default()),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    // Warm up, then time a few frames.
    let img = render(&mut renderer, &ctx, &frame, 320, 180);
    img.save("many_draws");
    let start = std::time::Instant::now();
    let frames = 10;
    for _ in 0..frames {
        renderer.render_to_rgba(&ctx, &frame, 320, 180).unwrap();
    }
    let per_frame = start.elapsed() / frames;
    eprintln!("3600 draws: {per_frame:?} per frame (including readback)");
    // The performance bound only applies to hardware adapters; CI runners
    // render with software rasterizers (WARP, lavapipe) that are orders of
    // magnitude slower but must still produce a correct image.
    let software = ctx.adapter.get_info().device_type == wgpu::DeviceType::Cpu;
    if !software {
        assert!(
            per_frame.as_millis() < 250,
            "rendering 3600 draws took {per_frame:?}"
        );
    }
    // Colors from the instance data reach the image (both red and green gradients).
    let mut has_red = false;
    let mut has_green = false;
    for p in img.pixels.chunks(4) {
        let (r, g) = (i32::from(p[0]), i32::from(p[1]));
        has_red |= r > g + 40;
        has_green |= g > r + 40;
    }
    assert!(has_red && has_green);
}

#[test]
fn debug_lines_are_visible_and_depth_tested() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mut settings = plain_settings();
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    settings.ibl_intensity = 0.0;
    let draws = [draw(cube, gray(0.5, 0.5), Mat4::IDENTITY, false)];
    // Horizontal lines passing behind the cube: one depth tested (red), one overlay (green).
    let lines = [
        DebugLine {
            a: Vec3::new(-3.0, 0.2, -1.0),
            b: Vec3::new(3.0, 0.2, -1.0),
            color: Vec4::new(1.0, 0.0, 0.0, 1.0),
            depth_test: true,
        },
        DebugLine {
            a: Vec3::new(-3.0, -0.2, -1.0),
            b: Vec3::new(3.0, -0.2, -1.0),
            color: Vec4::new(0.0, 1.0, 0.0, 1.0),
            depth_test: false,
        },
    ];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let frame = FrameDesc {
        draws: &draws,
        debug_lines: &lines,
        debug_triangles: &[],
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (128, 96);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save("debug_lines");
    let column_has = |x: u32, channel: usize| {
        (0..h).any(|y| img.pixel(x, y)[channel] > 200 && img.pixel(x, y)[(channel + 1) % 3] < 50)
    };
    let (x_side, _) = project(&camera, w, h, Vec3::new(-2.5, 0.0, -1.0));
    let (x_mid, _) = project(&camera, w, h, Vec3::new(0.0, 0.0, -1.0));
    assert!(
        column_has(x_side, 0),
        "depth-tested line visible beside the cube"
    );
    assert!(
        !column_has(x_mid, 0),
        "depth-tested line hidden behind the cube"
    );
    assert!(
        column_has(x_side, 1),
        "overlay line visible beside the cube"
    );
    assert!(
        column_has(x_mid, 1),
        "overlay line visible in front of the cube"
    );
}

#[test]
fn debug_triangles_are_translucent_and_depth_tested() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mut settings = plain_settings();
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    settings.ibl_intensity = 0.0;
    let draws = [draw(cube, gray(0.5, 0.5), Mat4::IDENTITY, false)];
    // A wide half-transparent red quad behind the cube.
    let (a, b, c, d) = (
        Vec3::new(-3.0, -1.5, -1.0),
        Vec3::new(3.0, -1.5, -1.0),
        Vec3::new(3.0, 1.5, -1.0),
        Vec3::new(-3.0, 1.5, -1.0),
    );
    let color = Vec4::new(1.0, 0.0, 0.0, 0.5);
    let triangles = [
        DebugTriangle {
            points: [a, b, c],
            color,
        },
        DebugTriangle {
            points: [a, c, d],
            color,
        },
    ];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let frame = FrameDesc {
        draws: &draws,
        debug_triangles: &triangles,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (128, 96);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save("debug_triangles");
    let (x_side, y) = project(&camera, w, h, Vec3::new(-2.5, 0.0, -1.0));
    let (x_mid, _) = project(&camera, w, h, Vec3::new(0.0, 0.0, -1.0));
    let side = img.pixel(x_side, y);
    assert!(
        side[0] > 60 && side[0] < 250 && side[1] < 30,
        "translucent fill beside the cube: {side:?}"
    );
    let mid = img.pixel(x_mid, y);
    assert!(
        (i32::from(mid[0]) - i32::from(mid[1])).abs() < 20,
        "fill hidden behind the cube: {mid:?}"
    );
}

#[test]
fn hdri_environment_lights_the_scene() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 48, 24));
    let mut settings = plain_settings();
    settings.exposure = 0.5;
    let draws = [
        draw(
            sphere,
            MaterialParams::color(Vec4::ONE, 1.0, 0.05),
            Mat4::from_translation(Vec3::X * 1.2),
            false,
        ),
        draw(
            sphere,
            MaterialParams::color(Vec4::splat(0.8), 0.0, 1.0),
            Mat4::from_translation(Vec3::X * -1.2),
            false,
        ),
    ];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.5, 5.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (192, 108);
    let procedural = render(&mut renderer, &ctx, &frame, w, h);
    procedural.save("ibl_procedural");
    renderer.set_environment_hdr(&ctx, Some(hdri())).unwrap();
    let hdr = render(&mut renderer, &ctx, &frame, w, h);
    hdr.save("ibl_hdri");
    let (xm, ym) = project(&camera, w, h, Vec3::new(1.2, 0.0, 1.0));
    let (xd, yd) = project(&camera, w, h, Vec3::new(-1.2, 0.0, 1.0));
    assert!(
        hdr.mean_luma(xm, ym, 2) > 15.0,
        "chrome sphere reflects the HDRI"
    );
    assert!(
        hdr.mean_luma(xd, yd, 2) > 40.0,
        "diffuse sphere lit by irradiance"
    );
    let diff = (hdr.mean_rgb(xd, yd, 2) - procedural.mean_rgb(xd, yd, 2)).length();
    assert!(
        diff > 10.0,
        "HDRI lighting must differ from the procedural sky ({diff})"
    );
    // The diffuse sphere is lit from above (sky) more than from below (ground).
    let (xt, yt) = project(&camera, w, h, Vec3::new(-1.2, 0.85, 0.5));
    let (xb, yb) = project(&camera, w, h, Vec3::new(-1.2, -0.85, 0.5));
    assert!(hdr.mean_luma(xt, yt, 1) > hdr.mean_luma(xb, yb, 1));

    // Corrupt HDR data is an error and keeps the previous environment.
    let err = renderer
        .set_environment_hdr(&ctx, Some(b"#?RADIANCE\ngarbage"))
        .unwrap_err();
    assert!(matches!(err, RenderError::HdrDecode(_)));
    let again = render(&mut renderer, &ctx, &frame, w, h);
    assert_eq!(again.pixels, hdr.pixels);

    // Back to the procedural sky.
    renderer.set_environment_hdr(&ctx, None).unwrap();
    let back = render(&mut renderer, &ctx, &frame, w, h);
    assert_eq!(back.pixels, procedural.pixels);
}

#[test]
fn imported_gltf_renders_with_textures() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let glb = std::fs::read(assets_dir().join("models/textured_crate.glb")).expect("sample crate");
    let model = renderer.import_gltf(&ctx, &glb, &|_| None).unwrap();
    assert_eq!(model.nodes.len(), 3);
    assert_eq!(model.meshes.len(), 1);
    assert_eq!(model.textures.len(), 4);
    let bounds = renderer.mesh_bounds(model.meshes[0]).unwrap();
    assert_eq!(bounds.size(), Vec3::ONE);
    let world = model.world_transforms();
    let mut draws = Vec::new();
    for (node, m) in model.nodes.iter().zip(&world) {
        for (mesh, material) in &node.primitives {
            assert!(material.base_color_texture.is_some());
            assert!(material.normal_texture.is_some());
            draws.push(draw(*mesh, *material, *m, true));
        }
    }
    assert_eq!(draws.len(), 2);
    let settings = RenderSettings::default();
    let camera = CameraDesc::look_at(
        Vec3::new(1.6, 1.6, 2.4),
        Vec3::new(0.0, 0.7, 0.0),
        0.9,
        0.05,
        50.0,
    );
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(-0.6, -0.6, -0.5),
            ..DirectionalLightDesc::default()
        }),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 256, 256);
    img.save("gltf_crate");
    // Wood is brown: red channel dominates blue on the big crate's front face.
    let (x, y) = project(&camera, 256, 256, Vec3::new(0.0, 0.3, 0.5));
    let c = img.mean_rgb(x, y, 4);
    assert!(c.x > c.z + 20.0, "crate should look like wood, got {c}");

    // Destroying the textures keeps rendering functional (materials fall back to defaults).
    for t in &model.textures {
        assert!(renderer.destroy_texture(*t));
        assert!(!renderer.destroy_texture(*t));
    }
    let img = render(&mut renderer, &ctx, &frame, 64, 64);
    assert!(img.total_luma() > 10.0);
    for m in &model.meshes {
        assert!(renderer.destroy_mesh(*m));
    }
    assert!(renderer.mesh_bounds(model.meshes[0]).is_none());
    // Draws with stale handles are skipped.
    render(&mut renderer, &ctx, &frame, 64, 64);
}

#[test]
fn invalid_resources_are_errors() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    assert!(matches!(
        renderer.create_texture_from_bytes(&ctx, b"definitely not a png", true),
        Err(RenderError::ImageDecode(_))
    ));
    assert!(matches!(
        renderer.create_texture_rgba8(&ctx, 2, 2, &[0; 3], true),
        Err(RenderError::InvalidInput(_))
    ));
    assert!(
        renderer
            .create_texture_rgba8(&ctx, 0, 0, &[], false)
            .is_err()
    );
    let tex = renderer
        .create_texture_rgba8(&ctx, 3, 5, &[200; 60], true)
        .unwrap();
    assert_eq!(renderer.texture_size(tex), Some((3, 5)));
    assert!(renderer.import_gltf(&ctx, b"garbage", &|_| None).is_err());
    let before = (renderer.mesh_count(), renderer.texture_count());
    // A glTF that fails during parsing allocates nothing.
    let mut broken = ember_renderer::samples::crate_glb().unwrap();
    let len = broken.len();
    broken.truncate(len - 100);
    assert!(renderer.import_gltf(&ctx, &broken, &|_| None).is_err());
    assert_eq!((renderer.mesh_count(), renderer.texture_count()), before);

    // Invalid mesh data: try_create_mesh errors, create_mesh yields a skipped empty mesh.
    let mut bad = MeshData::cube(1.0);
    bad.indices[0] = 999;
    assert!(renderer.try_create_mesh(&ctx, &bad).is_err());
    let empty = renderer.create_mesh(&ctx, &bad);
    assert!(renderer.mesh_bounds(empty).is_none());
    let settings = RenderSettings::default();
    let draws = [draw(empty, MaterialParams::default(), Mat4::IDENTITY, true)];
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(CameraDesc::default(), &settings)
    };
    render(&mut renderer, &ctx, &frame, 16, 16);
}

#[test]
fn garbage_frame_values_do_not_break_rendering() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mut settings = RenderSettings {
        exposure: f32::NAN,
        ..RenderSettings::default()
    };
    settings.bloom.threshold = f32::INFINITY;
    settings.ssao.radius = -1.0;
    settings.shadows.resolution = 0;
    settings.shadows.cascades = 99;
    settings.shadows.max_distance = f32::NAN;
    let material = MaterialParams {
        roughness: f32::NAN,
        base_color: Vec4::splat(f32::INFINITY),
        ..MaterialParams::default()
    };
    let draws = [
        draw(cube, material, Mat4::IDENTITY, true),
        draw(
            cube,
            MaterialParams::default(),
            Mat4::from_scale(Vec3::ZERO),
            true,
        ),
        draw(
            cube,
            MaterialParams::default(),
            Mat4::from_cols_array(&[f32::NAN; 16]),
            true,
        ),
    ];
    let lights = [PointLightDesc {
        position: Vec3::NAN,
        color: Vec3::ONE,
        intensity: 1.0,
        range: 1.0,
        cast_shadows: false,
        ..Default::default()
    }];
    let camera = CameraDesc {
        view: Mat4::IDENTITY,
        position: Vec3::new(0.0, 0.0, 3.0),
        fov_y_radians: -4.0,
        near: 0.0,
        far: -1.0,
        ortho_half_height: None,
        exposure_compensation: 0.0,
        grading: None,
        depth_of_field: None,
    };
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::ZERO,
            ..DirectionalLightDesc::default()
        }),
        point_lights: &lights,
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, 32, 32);
    assert_eq!(img.pixels.len(), 32 * 32 * 4);
}

#[test]
fn point_lights_illuminate_nearby_surfaces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 20.0);
    let mut settings = plain_settings();
    settings.ibl_intensity = 0.0;
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    let draws = [draw(floor, gray(0.8, 0.9), Mat4::IDENTITY, false)];
    // 20 lights in a row (more than the 16 required) with distinct positions.
    let lights: Vec<PointLightDesc> = (0..20)
        .map(|i| PointLightDesc {
            position: Vec3::new(i as f32 - 9.5, 0.5, 0.0),
            color: Vec3::new(1.0, 0.8, 0.6),
            intensity: 2.0,
            range: 1.5,
            cast_shadows: false,
            ..Default::default()
        })
        .collect();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 8.0, 6.0), Vec3::ZERO, 1.2, 0.1, 50.0);
    let frame = FrameDesc {
        point_lights: &lights,
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (256, 128);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save("point_lights");
    for i in [0, 9, 19] {
        let (x, y) = project(&camera, w, h, Vec3::new(i as f32 - 9.5, 0.0, 0.0));
        assert!(
            img.mean_luma(x, y, 1) > 30.0,
            "light {i} must illuminate the floor"
        );
    }
    // Beyond the range nothing is lit.
    let (x, y) = project(&camera, w, h, Vec3::new(0.0, 0.0, 3.5));
    assert!(img.mean_luma(x, y, 1) < 2.0);
}

#[test]
fn render_to_custom_non_srgb_target_matches_readback() {
    let Some((ctx, _)) = setup() else { return };
    // A renderer configured for a non-sRGB (egui-style) target encodes sRGB in the shader.
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = ember_renderer::Renderer::new(&ctx, format).unwrap();
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.6, 32, 16));
    let settings = plain_settings();
    let draws = [draw(
        sphere,
        MaterialParams::color(Vec4::new(0.2, 0.6, 0.9, 1.0), 0.0, 0.4),
        Mat4::IDENTITY,
        false,
    )];
    let lines = [DebugLine {
        a: Vec3::new(-2.0, -0.9, 0.0),
        b: Vec3::new(2.0, -0.9, 0.0),
        color: Vec4::new(0.5, 0.5, 0.5, 1.0),
        depth_test: false,
    }];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 3.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc::default()),
        draws: &draws,
        debug_lines: &lines,
        debug_triangles: &[],
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (64u32, 48u32);
    let reference = render(&mut renderer, &ctx, &frame, w, h);

    let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("egui viewport"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    renderer.render(&ctx, &frame, &view, w, h);
    let padded = 256u32;
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(padded * h),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    ctx.queue.submit([encoder.finish()]);
    buffer.map_async(wgpu::MapMode::Read, .., |r| r.unwrap());
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let data = buffer.get_mapped_range(..).unwrap();
    let mut max_diff = 0u8;
    for y in 0..h {
        for x in 0..w {
            let i = (y * padded + x * 4) as usize;
            let r = reference.pixel(x, y);
            for c in 0..4 {
                max_diff = max_diff.max(data[i + c].abs_diff(r[c]));
            }
        }
    }
    assert!(
        max_diff <= 2,
        "shader sRGB encoding differs from hardware encoding by {max_diff}"
    );
}

#[test]
fn double_sided_materials_render_back_faces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // A plane seen from below: culled when single sided, visible when double sided.
    let plane = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(4.0), 0));
    let mut settings = plain_settings();
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    let camera = CameraDesc::look_at(Vec3::new(0.0, -3.0, 0.01), Vec3::ZERO, 0.9, 0.1, 50.0);
    let mut results = Vec::new();
    for double_sided in [false, true] {
        let material = MaterialParams {
            double_sided,
            ..MaterialParams::color(Vec4::new(0.9, 0.9, 0.9, 1.0), 0.0, 0.5)
        };
        let draws = [draw(
            plane,
            material,
            Mat4::from_rotation_translation(Quat::IDENTITY, Vec3::ZERO),
            false,
        )];
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(camera, &settings)
        };
        results.push(render(&mut renderer, &ctx, &frame, 32, 32).luma(16, 16));
    }
    assert!(results[0] < 1.0, "back face culled: {}", results[0]);
    assert!(
        results[1] > 10.0,
        "double sided back face lit: {}",
        results[1]
    );
}

#[test]
fn shadows_touch_casters_without_acne() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 40.0);
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.5, 32, 16));
    let mut settings = plain_settings();
    settings.shadows.enabled = true;
    let draws = [
        draw(floor, gray(0.7, 0.9), Mat4::IDENTITY, true),
        draw(
            cube,
            gray(0.7, 0.9),
            Mat4::from_translation(Vec3::new(0.0, 0.5, 0.0)),
            true,
        ),
        draw(
            sphere,
            gray(0.7, 0.9),
            Mat4::from_translation(Vec3::new(2.0, 0.5, 0.0)),
            true,
        ),
    ];
    // Low sun (grazing light is the worst case for acne) shining towards -X.
    let sun = DirectionalLightDesc {
        direction: Vec3::new(-1.0, -0.45, -0.2),
        color: Vec3::ONE,
        intensity: 4.0,
        cast_shadows: true,
        ..Default::default()
    };
    let camera = CameraDesc::look_at(
        Vec3::new(1.0, 3.0, 5.0),
        Vec3::new(0.0, 0.3, 0.0),
        0.9,
        0.1,
        100.0,
    );
    let frame = FrameDesc {
        sun: Some(sun),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (320, 240);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save("shadow_contact");
    // Floor right next to the cube on its shadow side (-X) is dark: no peter-panning.
    let (xc, yc) = project(&camera, w, h, Vec3::new(-0.65, 0.0, 0.4));
    let (xl, yl) = project(&camera, w, h, Vec3::new(1.0, 0.0, 2.0));
    let contact = img.mean_luma(xc, yc, 1);
    let lit = img.mean_luma(xl, yl, 1);
    assert!(
        contact < lit - 40.0,
        "contact shadow {contact} vs lit floor {lit}"
    );
    // Lit floor and the lit side of the cube are smooth (no acne): low variance.
    for p in [
        Vec3::new(1.0, 0.0, 2.0),
        Vec3::new(-1.5, 0.0, 2.5),
        Vec3::new(0.0, 0.5, 0.5),
    ] {
        let (x, y) = project(&camera, w, h, p);
        let mean = img.mean_luma(x, y, 3);
        let mut var = 0.0;
        for yy in y - 3..=y + 3 {
            for xx in x - 3..=x + 3 {
                var += (img.luma(xx, yy) - mean).powi(2);
            }
        }
        let std = (var / 49.0).sqrt();
        assert!(std < 3.0, "shadow acne at {p}: std dev {std}");
    }
}

#[test]
fn cascades_cover_near_and_far_shadows() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 400.0);
    let pillar = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let mut settings = plain_settings();
    settings.shadows.enabled = true;
    settings.shadows.max_distance = 100.0;
    let distances = [6.0f32, 12.0, 20.0, 35.0, 55.0, 75.0];
    let mut draws = vec![draw(floor, gray(0.7, 0.9), Mat4::IDENTITY, true)];
    for &d in &distances {
        let scale = Vec3::new(0.5 + d * 0.03, 3.0, 0.5 + d * 0.03);
        draws.push(draw(
            pillar,
            gray(0.7, 0.9),
            Mat4::from_scale_rotation_translation(scale, Quat::IDENTITY, Vec3::new(0.0, 1.5, -d)),
            true,
        ));
    }
    // Sun from the right: shadows fall towards -X.
    let sun = DirectionalLightDesc {
        direction: Vec3::new(-1.0, -0.8, 0.0),
        color: Vec3::ONE,
        intensity: 4.0,
        cast_shadows: true,
        ..Default::default()
    };
    let camera = CameraDesc::look_at(
        Vec3::new(4.0, 14.0, 8.0),
        Vec3::new(-2.0, 0.0, -35.0),
        1.0,
        0.1,
        300.0,
    );
    let frame = FrameDesc {
        sun: Some(sun),
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (480, 270);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save("cascades");
    for &d in &distances {
        let half = (0.5 + d * 0.03) * 0.5;
        // Shadow of a 3 m pillar with this sun reaches ~3.75 m towards -X.
        let (xs, ys) = project(&camera, w, h, Vec3::new(-half - 1.5, 0.0, -d));
        let (xl, yl) = project(&camera, w, h, Vec3::new(-half - 1.5, 0.0, -d + half + 1.5));
        let shadow = img.luma(xs, ys);
        let lit = img.luma(xl, yl);
        assert!(
            shadow < lit - 25.0,
            "pillar at {d} m: shadow {shadow} vs lit {lit}"
        );
    }
    // Beyond the maximum shadow distance shadows fade out.
    let (xf, yf) = project(&camera, w, h, Vec3::new(-3.0, 0.0, -150.0));
    assert!(img.luma(xf, yf) > 100.0);
}

#[test]
fn fxaa_smooths_edges() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let material = MaterialParams {
        emissive: Vec3::ONE,
        emissive_strength: 1.0,
        ..MaterialParams::color(Vec4::new(0.0, 0.0, 0.0, 1.0), 0.0, 1.0)
    };
    let draws = [draw(cube, material, Mat4::from_rotation_z(0.4), false)];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 3.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let mut edge_pixels = Vec::new();
    for fxaa in [false, true] {
        let mut settings = plain_settings();
        settings.fxaa = fxaa;
        settings.show_skybox = false;
        settings.clear_color = Vec3::ZERO;
        settings.ibl_intensity = 0.0;
        settings.tonemapper = Tonemapper::None;
        let frame = FrameDesc {
            draws: &draws,
            ..FrameDesc::new(camera, &settings)
        };
        let img = render(&mut renderer, &ctx, &frame, 128, 128);
        img.save(&format!("fxaa_{fxaa}"));
        // Interior stays white, background stays black.
        assert!(img.luma(64, 64) > 250.0);
        assert!(img.luma(2, 2) < 1.0);
        let mid = (0..128 * 128)
            .filter(|i| {
                let l = img.luma(i % 128, i / 128);
                (20.0..235.0).contains(&l)
            })
            .count();
        edge_pixels.push(mid);
    }
    assert!(
        edge_pixels[1] > edge_pixels[0] * 2 + 20,
        "FXAA should produce intermediate edge pixels: {edge_pixels:?}"
    );
}

#[test]
fn mirrored_transforms_render_outside_faces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    // A unit cube is symmetric under the mirrors below, so a correct render matches the
    // unmirrored one; with flipped winding the camera would see the unlit inside faces.
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let settings = plain_settings();
    let camera = CameraDesc::look_at(Vec3::new(1.5, 1.2, 3.0), Vec3::ZERO, 0.8, 0.1, 50.0);
    let sun = DirectionalLightDesc {
        direction: Vec3::new(-0.6, -0.5, -1.0),
        color: Vec3::ONE,
        intensity: 4.0,
        cast_shadows: false,
        ..Default::default()
    };
    let mut images = Vec::new();
    for transform in [
        Mat4::IDENTITY,
        Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)),
        Mat4::from_scale(Vec3::new(1.0, -1.0, -1.0)) * Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0)),
    ] {
        let draws = [draw(cube, gray(0.8, 0.6), transform, true)];
        let frame = FrameDesc {
            sun: Some(sun),
            draws: &draws,
            ..FrameDesc::new(camera, &settings)
        };
        images.push(render(&mut renderer, &ctx, &frame, 96, 96));
    }
    images[1].save("mirrored_cube");
    let (w, h) = (96, 96);
    for (face, p) in [
        ("+Z", Vec3::new(0.0, 0.0, 0.5)),
        ("+X", Vec3::new(0.5, 0.0, 0.0)),
        ("+Y", Vec3::new(0.0, 0.5, 0.0)),
    ] {
        let (x, y) = project(&camera, w, h, p);
        let reference = images[0].mean_luma(x, y, 2);
        for mirrored in &images[1..] {
            let l = mirrored.mean_luma(x, y, 2);
            assert!(
                (l - reference).abs() < 4.0,
                "{face} face: mirrored {l} vs normal {reference}"
            );
        }
    }
}

#[test]
fn huge_emissive_stays_finite() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(0.3, 24, 12));
    let mut settings = plain_settings();
    settings.bloom.enabled = true;
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    settings.ibl_intensity = 0.0;
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.8, 0.1, 50.0);
    let mut render_scene = |material: MaterialParams, light_intensity: f32, sun_intensity: f32| {
        let draws = [draw(sphere, material, Mat4::IDENTITY, false)];
        let lights = [PointLightDesc {
            position: Vec3::new(0.0, 0.0, 1.0),
            color: Vec3::ONE,
            intensity: light_intensity,
            range: 2.0,
            cast_shadows: false,
            ..Default::default()
        }];
        let frame = FrameDesc {
            sun: Some(DirectionalLightDesc {
                intensity: sun_intensity,
                ..DirectionalLightDesc::default()
            }),
            point_lights: &lights,
            draws: &draws,
            ..FrameDesc::new(camera, &settings)
        };
        render(&mut renderer, &ctx, &frame, 128, 128)
    };
    // Absurd inputs (overflowing products, inf, NaN) ...
    let garbage = render_scene(
        MaterialParams {
            emissive: Vec3::new(1e30, f32::INFINITY, 1.0),
            emissive_strength: 1e9,
            base_color: Vec4::new(f32::NAN, 1.0, 1.0, 1.0),
            ..MaterialParams::default()
        },
        1e38,
        f32::MAX,
    );
    garbage.save("huge_emissive");
    // ... must render exactly like the largest finite (half-float) values they saturate to.
    let saturated = render_scene(
        MaterialParams {
            emissive: Vec3::new(1.0, 0.0, 1.0),
            emissive_strength: 65504.0,
            base_color: Vec4::ONE,
            ..MaterialParams::default()
        },
        65504.0,
        65504.0,
    );
    assert_eq!(
        garbage.pixels, saturated.pixels,
        "non-finite values must saturate"
    );
    // An inf in the HDR target would bloom into a uniformly white frame.
    let not_white = garbage
        .pixels
        .chunks(4)
        .filter(|p| p[..3].iter().any(|&c| c < 250))
        .count();
    assert!(
        not_white > 1000,
        "frame washed out ({not_white} non-white pixels)"
    );
    assert!(garbage.luma(64, 64) > 200.0);
}

#[test]
fn oversized_render_requests_do_not_panic() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let settings = RenderSettings::default();
    let frame = FrameDesc::new(CameraDesc::default(), &settings);
    let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let max = ctx.device.limits().max_texture_dimension_2d;
    renderer.render(&ctx, &frame, &view, max + 1, 4);
    renderer.render(&ctx, &frame, &view, 4, u32::MAX);
    renderer.render(&ctx, &frame, &view, 0, 4);
    // The renderer is still usable afterwards.
    renderer.render(&ctx, &frame, &view, 4, 4);
    assert_eq!(render(&mut renderer, &ctx, &frame, 8, 8).pixels.len(), 256);
}

/// Floor lit by a sun (or a spot light) straight down, with a 3×3 single-sided plane
/// hovering 2 m above it. `facing_down`: the plane's front faces the floor (an open-topped
/// roof seen from below); otherwise it faces the light. Returns the luminance of the floor
/// under the plane, or `None` without a GPU. `single_sided: None` makes the plane cast no
/// shadow at all (the reference).
fn roof_shadow(
    single_sided: Option<bool>,
    facing_down: bool,
    mirrored: bool,
    spot: bool,
) -> Option<f32> {
    let (ctx, mut renderer) = setup()?;
    let floor = ground(&mut renderer, &ctx, 20.0);
    let roof_mesh = ground(&mut renderer, &ctx, 3.0);
    let mut settings = plain_settings();
    settings.shadows.enabled = true;
    settings.ibl_intensity = 0.0;
    let flip = if facing_down {
        Mat4::from_rotation_x(std::f32::consts::PI)
    } else {
        Mat4::IDENTITY
    };
    let mirror = if mirrored {
        Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0))
    } else {
        Mat4::IDENTITY
    };
    let mut roof = draw(
        roof_mesh,
        gray(0.7, 0.9),
        Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0)) * mirror * flip,
        single_sided.is_some(),
    );
    roof.single_sided_shadows = single_sided == Some(true);
    let draws = [draw(floor, gray(0.7, 0.9), Mat4::IDENTITY, true), roof];
    // Looking at the floor from the side, under the roof's edge.
    let camera = CameraDesc::look_at(Vec3::new(0.0, 1.0, 8.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let spots = [ember_renderer::SpotLightDesc {
        position: Vec3::new(0.0, 6.0, 0.0),
        direction: Vec3::NEG_Y,
        color: Vec3::ONE,
        intensity: 150.0,
        range: 20.0,
        inner_angle: 0.6,
        outer_angle: 0.8,
        cast_shadows: true,
        ..Default::default()
    }];
    let frame = FrameDesc {
        sun: (!spot).then_some(DirectionalLightDesc {
            direction: Vec3::new(0.0, -1.0, 0.0),
            color: Vec3::ONE,
            intensity: 4.0,
            cast_shadows: true,
            ..Default::default()
        }),
        spot_lights: if spot { &spots } else { &[] },
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let (w, h) = (160, 120);
    let img = render(&mut renderer, &ctx, &frame, w, h);
    img.save(&format!(
        "roof_shadow_{}_{}_{}_{}",
        match single_sided {
            None => "none",
            Some(true) => "single",
            Some(false) => "double",
        },
        if facing_down { "down" } else { "up" },
        if mirrored { "mirrored" } else { "plain" },
        if spot { "spot" } else { "sun" },
    ));
    let (x, y) = project(&camera, w, h, Vec3::new(0.0, 0.0, 0.5));
    Some(img.mean_luma(x, y, 2))
}

#[test]
fn single_sided_shadows_cull_faces_turned_away_from_the_light() {
    for spot in [false, true] {
        for mirrored in [false, true] {
            let case = format!("spot {spot}, mirrored {mirrored}");
            let Some(open) = roof_shadow(None, true, mirrored, spot) else {
                return;
            };
            assert!(open > 60.0, "{case}: the light reaches the floor: {open}");
            let shade = |single, down| roof_shadow(Some(single), down, mirrored, spot).unwrap();
            // Both faces cast (the default): the roof shades the floor either way round.
            for down in [false, true] {
                let under = shade(false, down);
                assert!(
                    under < open - 30.0,
                    "{case}: double sided, down {down}: {under} vs {open}"
                );
            }
            // Single sided: only the faces towards the light cast.
            let under = shade(true, false);
            assert!(
                under < open - 30.0,
                "{case}: single sided, facing up: {under} vs {open}"
            );
            let under = shade(true, true);
            assert!(
                (under - open).abs() < 3.0,
                "{case}: single sided, facing down casts nothing: {under} vs {open}"
            );
        }
    }
}

#[test]
fn double_sided_materials_keep_both_shadow_faces() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 20.0);
    let roof_mesh = ground(&mut renderer, &ctx, 3.0);
    let mut settings = plain_settings();
    settings.shadows.enabled = true;
    settings.ibl_intensity = 0.0;
    let mut material = gray(0.7, 0.9);
    material.double_sided = true;
    let mut roof = draw(
        roof_mesh,
        material,
        Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0))
            * Mat4::from_rotation_x(std::f32::consts::PI),
        true,
    );
    roof.single_sided_shadows = true;
    let draws = [draw(floor, gray(0.7, 0.9), Mat4::IDENTITY, true), roof];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 1.0, 8.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let frame = FrameDesc {
        sun: Some(DirectionalLightDesc {
            direction: Vec3::new(0.0, -1.0, 0.0),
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
    let (xs, ys) = project(&camera, w, h, Vec3::new(0.0, 0.0, 0.5));
    let (xl, yl) = project(&camera, w, h, Vec3::new(2.4, 0.0, 2.4));
    let (under, open) = (img.mean_luma(xs, ys, 2), img.mean_luma(xl, yl, 2));
    assert!(
        under < open - 30.0,
        "double-sided material still casts: {under} vs {open}"
    );
}

/// A grey floor seen from above with no lights, lit only by the environment and the flat
/// ambient light.
fn ambient_scene(settings: &RenderSettings, hdri: bool) -> Option<Image> {
    let (ctx, mut renderer) = setup()?;
    if hdri {
        renderer
            .set_environment_hdr(&ctx, Some(common::hdri()))
            .unwrap();
    }
    let floor = ground(&mut renderer, &ctx, 4.0);
    let draws = [draw(floor, gray(0.8, 1.0), Mat4::IDENTITY, false)];
    // The floor fills the bottom half, the sky the top half.
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 0.5, 2.0),
        Vec3::new(0.0, 0.5, 0.0),
        1.2,
        0.1,
        100.0,
    );
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, settings)
    };
    Some(render(&mut renderer, &ctx, &frame, 64, 64))
}

fn srgb_to_linear(c: f32) -> f32 {
    let c = c / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[test]
fn flat_ambient_light_lights_every_surface_evenly() {
    let mut settings = plain_settings();
    settings.ibl_intensity = 0.0;
    settings.show_skybox = false;
    settings.clear_color = Vec3::ZERO;
    settings.tonemapper = Tonemapper::None;
    settings.fxaa = false;
    let Some(dark) = ambient_scene(&settings, false) else {
        return;
    };
    assert!(dark.mean_luma(32, 56, 3) < 1.0, "no light at all");
    settings.ambient_light = Vec3::new(0.5, 0.25, 0.125);
    let Some(lit) = ambient_scene(&settings, false) else {
        return;
    };
    lit.save("flat_ambient");
    let rgb = lit.mean_rgb(32, 56, 3);
    let linear = Vec3::new(
        srgb_to_linear(rgb.x),
        srgb_to_linear(rgb.y),
        srgb_to_linear(rgb.z),
    );
    // Diffuse albedo × radiance, plus a little ambient specular (F0 = 0.04).
    let expected = Vec3::new(0.5, 0.25, 0.125) * 0.8;
    for (got, want) in linear.to_array().into_iter().zip(expected.to_array()) {
        assert!(
            got > want * 0.95 && got < want * 1.2,
            "flat ambient {linear} vs albedo × radiance {expected}"
        );
    }
    // The background (no skybox) does not receive it.
    assert_eq!(lit.pixel(32, 4), dark.pixel(32, 4));
}

#[test]
fn ibl_tint_colours_the_ambient_light_but_not_the_sky() {
    let mut settings = plain_settings();
    settings.fxaa = false;
    settings.tonemapper = Tonemapper::None;
    settings.exposure = 0.5;
    let Some(reference) = ambient_scene(&settings, true) else {
        return;
    };
    settings.ibl_tint = Vec3::new(1.0, 0.2, 0.2);
    let Some(tinted) = ambient_scene(&settings, true) else {
        return;
    };
    tinted.save("ibl_tint");
    // The sky is unchanged.
    assert_eq!(tinted.pixel(32, 4), reference.pixel(32, 4));
    // The floor turns red: green and blue drop, red stays.
    let before = reference.mean_rgb(32, 56, 3);
    let after = tinted.mean_rgb(32, 56, 3);
    assert!(
        (after.x - before.x).abs() < 3.0,
        "red kept: {before} → {after}"
    );
    assert!(
        after.y < before.y * 0.7 && after.z < before.z * 0.7,
        "green and blue drop: {before} → {after}"
    );
}
