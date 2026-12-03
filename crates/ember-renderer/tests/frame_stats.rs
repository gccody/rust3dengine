//! GPU test of the frame statistics: draw calls and triangles of the last frame, and GPU
//! pass timings (off by default; measured where the device supports timestamp queries, both
//! inside encoders and through marker passes). Skips without a GPU adapter.

mod common;

use common::{draw, gray, plain_settings, render, setup};
use ember_renderer::glam::{Mat4, Vec2, Vec3};
use ember_renderer::{
    CameraDesc, FrameDesc, FrameStats, GPU_PASS_GROUPS, GPU_TIMING_LEASE_FRAMES, GpuContext,
    GpuTiming, MeshData, Renderer, wgpu,
};

/// Renders `frames` frames of two quads and returns the statistics.
fn run(ctx: &GpuContext, renderer: &mut Renderer, frames: usize) -> FrameStats {
    let mut settings = plain_settings();
    settings.shadows.enabled = false;
    let plane = renderer.create_mesh(ctx, &MeshData::plane(Vec2::splat(4.0), 0));
    let draws = [
        draw(plane, gray(0.5, 0.5), Mat4::IDENTITY, false),
        draw(
            plane,
            gray(0.5, 0.5),
            Mat4::from_translation(Vec3::new(0.0, 0.5, 0.0)),
            false,
        ),
    ];
    let camera = CameraDesc::look_at(Vec3::new(0.0, 4.0, 6.0), Vec3::ZERO, 0.9, 0.1, 100.0);
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    for _ in 0..frames {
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

    // The path devices without TIMESTAMP_QUERY_INSIDE_ENCODERS (Metal) use.
    renderer.set_gpu_timing(GpuTiming::PassMarkers);
    check_timings(&run(&ctx, &mut renderer, 4), "marker passes");

    // Off again: no measurements.
    renderer.set_gpu_timing(GpuTiming::Off);
    assert!(run(&ctx, &mut renderer, 1).gpu_passes.is_none());

    // A one-off request keeps timing on for a while, then it switches off.
    renderer.request_gpu_timing();
    check_timings(&run(&ctx, &mut renderer, 4), "requested");
    run(&ctx, &mut renderer, GPU_TIMING_LEASE_FRAMES as usize);
    assert!(!renderer.gpu_timing_active(), "the request expired");
}
