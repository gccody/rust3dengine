//! GPU test of the frame statistics: draw calls and triangles of the last frame, and GPU
//! pass timings where the device supports timestamp queries. Skips without a GPU adapter.

mod common;

use common::{draw, gray, plain_settings, render, setup};
use ember_renderer::glam::{Mat4, Vec2, Vec3};
use ember_renderer::{CameraDesc, FrameDesc, GPU_PASS_GROUPS, MeshData, wgpu};

#[test]
fn frame_stats_count_draws_triangles_and_time_passes() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    assert_eq!(renderer.frame_stats().draw_calls, 0, "nothing rendered yet");
    let mut settings = plain_settings();
    settings.shadows.enabled = false;
    let plane = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(4.0), 0));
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
    for _ in 0..4 {
        render(&mut renderer, &ctx, &frame, 64, 64);
    }
    let stats = renderer.frame_stats();
    assert!(stats.draw_calls >= 1, "{stats:?}");
    // Two quads (instanced into one batch or two), drawn by the prepass and the forward
    // pass at least once each.
    assert!(stats.triangles >= 4, "{stats:?}");
    let timing = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
    if ctx.device.features().contains(timing) {
        // Readbacks wait for the GPU, so earlier frames' timings have arrived.
        let passes = stats
            .gpu_passes
            .expect("timings on a device with timestamp queries");
        assert_eq!(passes.len(), GPU_PASS_GROUPS.len());
        assert!(passes.iter().all(|p| p.ms.is_finite() && p.ms >= 0.0));
    } else {
        eprintln!("frame_stats: no timestamp queries on this adapter; timings not checked");
        assert!(stats.gpu_passes.is_none());
    }
    renderer.destroy_mesh(plane);
}
