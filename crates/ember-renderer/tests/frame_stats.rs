//! GPU test of the frame statistics: draw calls and triangles of the last frame, and GPU
//! pass timings (off by default; measured where the device supports timestamp queries, both
//! inside encoders and at pass boundaries). Skips without a GPU adapter.

mod common;

use common::{draw, gray, plain_settings, render, setup};
use ember_renderer::glam::{Mat4, Vec2, Vec3};
use ember_renderer::{
    CameraDesc, FrameDesc, FrameStats, GPU_DETAILS, GPU_PASS_GROUPS, GPU_TIMING_LEASE_FRAMES,
    GpuContext, GpuTiming, MeshData, Renderer, wgpu,
};

/// Renders `frames` frames of two quads and returns the statistics.
fn run(ctx: &GpuContext, renderer: &mut Renderer, frames: usize) -> FrameStats {
    run_with(ctx, renderer, frames, false)
}

/// [`run`], with the sun's shadow cascades (`shadows`), the quads casting. The upper quad
/// moves a little every frame, so the cascades are rendered in every frame (a still scene
/// keeps them, see `cascades_of_a_still_scene_are_kept`).
fn run_with(ctx: &GpuContext, renderer: &mut Renderer, frames: usize, shadows: bool) -> FrameStats {
    let mut settings = plain_settings();
    settings.shadows.enabled = shadows;
    settings.shadows.cascades = 2;
    let plane = renderer.create_mesh(ctx, &MeshData::plane(Vec2::splat(4.0), 0));
    let camera = CameraDesc::look_at(Vec3::new(0.0, 4.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    for i in 0..frames {
        let draws = [
            draw(plane, gray(0.5, 0.5), Mat4::IDENTITY, shadows),
            draw(
                plane,
                gray(0.5, 0.5),
                Mat4::from_translation(Vec3::new(0.0, 0.5 + 0.01 * i as f32, 0.0)),
                shadows,
            ),
        ];
        let frame = FrameDesc {
            draws: &draws,
            sun: Some(ember_renderer::DirectionalLightDesc::default()),
            ..FrameDesc::new(camera, &settings)
        };
        render(renderer, ctx, &frame, 64, 64);
    }
    let stats = renderer.frame_stats();
    renderer.destroy_mesh(plane);
    stats
}

/// Checks measured timings: one per group, finite, and a frame takes time.
fn check_timings(stats: &FrameStats, how: &str) {
    // Readbacks wait for the GPU, so earlier frames' timings have arrived.
    let passes = stats
        .gpu_passes
        .as_ref()
        .unwrap_or_else(|| panic!("{how}: timings on a device with timestamp queries"));
    assert_eq!(passes.len(), GPU_PASS_GROUPS.len());
    assert!(
        passes.iter().all(|p| p.ms.is_finite() && p.ms >= 0.0),
        "{how}: {passes:?}"
    );
    // All-zero timings would mean the timestamps were never written.
    assert!(
        stats.gpu_total_ms().is_some_and(|t| t > 0.0),
        "{how}: {passes:?}"
    );
}

fn detail_names(stats: &FrameStats) -> Vec<&'static str> {
    stats
        .gpu_details
        .as_ref()
        .map(|d| d.iter().map(|t| t.name).collect())
        .unwrap_or_default()
}

/// Checks the detail timings: the `cascades` are there (with GPU time),
/// and the forward draw groups exactly when timed inside passes.
fn check_details(stats: &FrameStats, cascades: &[&str], inside_passes: bool, how: &str) {
    let details = stats
        .gpu_details
        .as_ref()
        .unwrap_or_else(|| panic!("{how}: details with the groups"));
    assert!(
        details.iter().all(|t| t.ms.is_finite() && t.ms >= 0.0),
        "{how}: {details:?}"
    );
    let names = detail_names(stats);
    for c in cascades {
        assert!(names.contains(c), "{how}: {c} in {names:?}");
    }
    let cascades: Vec<f32> = details
        .iter()
        .filter(|t| t.name.starts_with("Shadow cascade"))
        .map(|t| t.ms)
        .collect();
    assert!(
        cascades.iter().sum::<f32>() > 0.0,
        "{how}: cascades take time: {details:?}"
    );
    // Inside the Shadows group. Each one: GPUs that overlap passes (Apple's) run the
    // cascades side by side, so their sum can exceed the group's time.
    let shadows = stats.gpu_passes.as_ref().unwrap()[0].ms;
    assert!(
        cascades.iter().all(|&c| c <= shadows * 1.01 + 0.01),
        "{how}: {cascades:?} > {shadows}"
    );
    assert_eq!(
        names.contains(&"Opaque draws"),
        inside_passes,
        "{how}: {names:?}"
    );
    assert!(
        names
            .iter()
            .all(|n| GPU_DETAILS.iter().any(|(d, _)| d == n))
    );
}

#[test]
fn frame_stats_count_draws_triangles_and_time_passes() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    assert_eq!(renderer.frame_stats().draw_calls, 0, "nothing rendered yet");

    // Timing is off by default (a shipped game pays nothing for it).
    assert_eq!(renderer.gpu_timing(), GpuTiming::Off);
    let stats = run(&ctx, &mut renderer, 4);
    assert!(stats.draw_calls >= 1, "{stats:?}");
    // Two quads (instanced into one batch or two), drawn by the prepass and the forward
    // pass at least once each.
    assert!(stats.triangles >= 4, "{stats:?}");
    assert!(stats.gpu_passes.is_none(), "off by default: {stats:?}");
    assert!(!renderer.gpu_timing_active());

    let features = ctx.device.features();
    if !features.contains(wgpu::Features::TIMESTAMP_QUERY) {
        eprintln!("frame_stats: no timestamp queries on this adapter; timings not checked");
        renderer.set_gpu_timing(GpuTiming::On);
        assert!(run(&ctx, &mut renderer, 2).gpu_passes.is_none());
        return;
    }
    renderer.set_gpu_timing(GpuTiming::On);
    check_timings(&run(&ctx, &mut renderer, 4), "on");
    // Inside the groups: each cascade, and the forward draw groups where
    // the device times inside passes.
    let inside = features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES);
    let stats = run_with(&ctx, &mut renderer, 4, true);
    check_timings(&stats, "on, with shadows");
    check_details(
        &stats,
        &["Shadow cascade 1", "Shadow cascade 2"],
        inside,
        "on",
    );
    let stats = run(&ctx, &mut renderer, 4);
    let names = detail_names(&stats);
    assert!(
        !names.iter().any(|n| n.starts_with("Shadow")),
        "no shadows, no cascades: {names:?}"
    );

    // The path devices without TIMESTAMP_QUERY_INSIDE_ENCODERS (Metal) use.
    renderer.set_gpu_timing(GpuTiming::PassBoundaries);
    check_timings(&run(&ctx, &mut renderer, 4), "pass boundaries");
    let stats = run_with(&ctx, &mut renderer, 4, true);
    check_details(
        &stats,
        &["Shadow cascade 1", "Shadow cascade 2"],
        false,
        "pass boundaries",
    );

    // Off again: no measurements.
    renderer.set_gpu_timing(GpuTiming::Off);
    assert!(run(&ctx, &mut renderer, 1).gpu_passes.is_none());

    // A one-off request keeps timing on for a while, then it switches off.
    renderer.request_gpu_timing();
    check_timings(&run(&ctx, &mut renderer, 4), "requested");
    run(&ctx, &mut renderer, GPU_TIMING_LEASE_FRAMES as usize);
    assert!(!renderer.gpu_timing_active(), "the request expired");
}

#[test]
fn cascades_of_a_still_scene_are_kept() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let mut settings = plain_settings();
    settings.shadows.enabled = true;
    settings.shadows.cascades = 3;
    let plane = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(6.0), 0));
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(1.0));
    let camera = CameraDesc::look_at(Vec3::new(0.0, 4.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let shot = |renderer: &mut Renderer, cube_at: Vec3, camera: CameraDesc| {
        let draws = [
            draw(plane, gray(0.6, 0.8), Mat4::IDENTITY, true),
            draw(cube, gray(0.6, 0.8), Mat4::from_translation(cube_at), true),
        ];
        let frame = FrameDesc {
            draws: &draws,
            sun: Some(ember_renderer::DirectionalLightDesc {
                direction: Vec3::new(-0.3, -1.0, -0.2),
                ..Default::default()
            }),
            ..FrameDesc::new(camera, &settings)
        };
        let image = render(renderer, &ctx, &frame, 64, 64);
        (image, renderer.frame_stats().shadow_cascades_rendered)
    };
    let at = Vec3::new(0.0, 1.0, 0.0);
    let (first, n) = shot(&mut renderer, at, camera);
    assert_eq!(n, 3, "the first frame renders every cascade");
    let before = renderer.shadow_render_counts();
    let (again, n) = shot(&mut renderer, at, camera);
    assert_eq!(n, 0, "nothing moved: the cascades keep their depth");
    assert_eq!(renderer.shadow_render_counts(), before);
    assert_eq!(first.pixels, again.pixels, "the kept shadows are the same");
    // A moving caster renders the cascades it is in again, a moving camera all of them.
    let (_, n) = shot(&mut renderer, at + Vec3::X * 0.5, camera);
    assert!(n >= 1, "{n}");
    let moved = CameraDesc::look_at(Vec3::new(1.0, 4.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let (_, n) = shot(&mut renderer, at + Vec3::X * 0.5, moved);
    assert_eq!(n, 3);
}

#[test]
fn forward_draws_are_timed_and_ranked_when_asked() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let features = ctx.device.features();
    if !features.contains(wgpu::Features::TIMESTAMP_QUERY) {
        eprintln!("frame_stats: no timestamp queries on this adapter; draw timing not checked");
        return;
    }
    let settings = plain_settings();
    // A dense sphere drawn 64 times (one instanced draw of ~4M triangles), a plane and a
    // blended plane: the sphere must rank first.
    let sphere_data = MeshData::uv_sphere(0.4, 256, 128);
    let sphere_triangles = (sphere_data.indices.len() / 3) as u64;
    let sphere = renderer.create_mesh(&ctx, &sphere_data);
    let plane = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(4.0), 0));
    let glass = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(1.0), 0));
    let camera = CameraDesc::look_at(Vec3::new(0.0, 6.0, 8.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let mut blended = gray(0.8, 0.5);
    blended.base_color.w = 0.5;
    blended.alpha_mode = ember_renderer::AlphaMode::Blend;
    let frames = |renderer: &mut Renderer, n: usize| {
        let mut draws = vec![
            draw(plane, gray(0.5, 0.5), Mat4::IDENTITY, false),
            draw(glass, blended, Mat4::from_translation(Vec3::Y * 2.0), false),
        ];
        for i in 0..64 {
            let at = Vec3::new((i % 8) as f32 - 3.5, 0.5, (i / 8) as f32 - 3.5) * 0.5;
            draws.push(draw(
                sphere,
                gray(0.7, 0.5),
                Mat4::from_translation(at),
                false,
            ));
        }
        for _ in 0..n {
            let frame = FrameDesc {
                draws: &draws,
                sun: Some(ember_renderer::DirectionalLightDesc::default()),
                ..FrameDesc::new(camera, &settings)
            };
            render(renderer, &ctx, &frame, 128, 128);
        }
        renderer.frame_stats()
    };

    // Pass timing alone does not time draws.
    renderer.set_gpu_timing(GpuTiming::On);
    let stats = frames(&mut renderer, 4);
    assert!(
        stats.gpu_passes.is_some() && stats.gpu_draws.is_none(),
        "{stats:?}"
    );
    // Millions of triangles drawn twice: the depth prepass and the forward pass take most
    // of the frame, on either timing path. (Marker passes of their own, which measured
    // nothing on Metal, gave this frame 0.4 ms there, mostly outside these groups.)
    for mode in [GpuTiming::On, GpuTiming::PassBoundaries] {
        renderer.set_gpu_timing(mode);
        let stats = frames(&mut renderer, 4);
        let passes = stats.gpu_passes.clone().expect("timings");
        let geometry = passes[1].ms + passes[3].ms;
        let total = stats.gpu_total_ms().unwrap_or_default();
        assert!(
            geometry > 0.5 * total && total > 0.0,
            "{mode:?}: prepass and forward pass {geometry} ms of {total} ms: {passes:?}"
        );
    }
    renderer.set_gpu_timing(GpuTiming::On);

    renderer.set_draw_timing(true);
    let stats = frames(&mut renderer, 4);
    if !features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES) {
        assert!(
            stats.gpu_draws.is_none(),
            "no timestamps inside passes: {stats:?}"
        );
        eprintln!("frame_stats: no timestamps inside passes; draw timings not checked");
        return;
    }
    let draws = stats.gpu_draws.clone().expect("draw timings");
    assert_eq!(draws.len(), 3, "{draws:?}");
    assert!(
        draws.iter().all(|d| d.ms.is_finite() && d.ms >= 0.0),
        "{draws:?}"
    );
    assert!(
        draws.windows(2).all(|w| w[0].ms >= w[1].ms),
        "costliest first: {draws:?}"
    );
    let first = &draws[0];
    assert_eq!(first.mesh, sphere, "the dense sphere costs most: {draws:?}");
    assert_eq!(
        (first.instances, first.triangles),
        (64, 64 * sphere_triangles)
    );
    assert!(!first.transparent && first.ms > 0.0, "{first:?}");
    let glass_draw = draws
        .iter()
        .find(|d| d.mesh == glass)
        .expect("the blended draw");
    assert!(glass_draw.transparent);
    assert!(draws.iter().any(|d| d.mesh == plane && !d.transparent));
    // The draws' spans do not overlap, so they fit in their groups.
    let opaque_ms: f32 = draws.iter().filter(|d| !d.transparent).map(|d| d.ms).sum();
    let group = stats
        .gpu_details
        .as_ref()
        .and_then(|d| d.iter().find(|t| t.name == "Opaque draws"))
        .map(|t| t.ms)
        .expect("opaque draw group");
    assert!(opaque_ms <= group * 1.01 + 0.01, "{opaque_ms} > {group}");

    // Off again; a one-off request times draws for a while (with pass timing), then stops.
    renderer.set_draw_timing(false);
    renderer.set_gpu_timing(GpuTiming::Off);
    assert!(frames(&mut renderer, 1).gpu_draws.is_none());
    renderer.request_draw_timing();
    let stats = frames(&mut renderer, 4);
    assert_eq!(stats.gpu_draws.map(|d| d.len()), Some(3));
    frames(&mut renderer, GPU_TIMING_LEASE_FRAMES as usize);
    assert!(!renderer.gpu_timing_active(), "the request expired");
    for mesh in [sphere, plane, glass] {
        renderer.destroy_mesh(mesh);
    }
}
