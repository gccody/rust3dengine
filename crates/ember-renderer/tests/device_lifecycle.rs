//! Stress test of GPU device creation and teardown from many threads at once.
//!
//! Creating and destroying several Vulkan devices at the same time in one process deadlocked
//! (threads parked in the driver) or crashed inside the NVIDIA driver. `GpuContext`
//! serialises both through one process-wide lock; this test creates, uses and drops many
//! contexts from parallel threads, each rendering a frame, so the creations of some threads
//! overlap the teardowns of others. It is the reproducer: without the lock it hung or
//! segfaulted within a few runs of several copies of this binary in parallel.
//!
//! Every test here deliberately creates its own devices (unlike the other GPU test binaries,
//! which share one). Skips without a GPU adapter, and on WARP (Windows' software
//! rasterizer): D3D12 hands every device on one adapter the same `ID3D12Device`, and WARP
//! crashes in its own worker threads (an access violation inside `d3d10warp.dll`, on
//! Windows 11 24H2) when wgpu devices render from several threads at once, every run of
//! this binary. A single device, as the player and editor use, renders on WARP fine.
//! Real D3D12 drivers handle the shared device: the binary passes on an RTX 3080 (driver
//! 621.47, DX12 and Vulkan, `--test-threads=2`) passed through to that Windows VM.

mod common;

use std::sync::Barrier;

use common::{draw, gray, plain_settings, render};
use ember_renderer::glam::{Mat4, Vec2, Vec3};
use ember_renderer::{CameraDesc, FrameDesc, GpuContext, MeshData, Renderer};

/// Threads creating devices at once, and contexts each of them creates and drops in turn.
const THREADS: usize = 6;
const ROUNDS: usize = 3;

/// A context to test with, or `None` (with the reason printed) on a machine without a
/// GPU adapter or with only WARP (see the module docs).
fn probe() -> Option<GpuContext> {
    match GpuContext::new_headless() {
        Ok(ctx) => {
            let info = ctx.adapter.get_info();
            if info.backend == wgpu::Backend::Dx12 && info.device_type == wgpu::DeviceType::Cpu {
                eprintln!(
                    "skipping: '{}' (WARP) crashes when devices render from several threads",
                    info.name
                );
                return None;
            }
            Some(ctx)
        }
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            None
        }
    }
}

/// Creates a device, renders one frame with it and drops everything (renderer first, then
/// the last context clone, which tears the device down).
fn render_once(ctx: GpuContext) {
    let mut renderer = Renderer::new(&ctx, common::FORMAT).expect("renderer");
    let plane = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(2.0), 0));
    let settings = plain_settings();
    let camera = CameraDesc::look_at(Vec3::new(0.0, 2.0, 3.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let draws = [draw(plane, gray(0.6, 0.5), Mat4::IDENTITY, false)];
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let image = render(&mut renderer, &ctx, &frame, 32, 32);
    assert!(image.total_luma() > 0.0, "the plane is lit");
    // A clone handed elsewhere (another thread here) keeps the device alive; whichever
    // clone drops last tears it down.
    let clone = ctx.clone();
    drop(renderer);
    std::thread::spawn(move || drop(clone))
        .join()
        .expect("drop thread");
    drop(ctx);
}

#[test]
fn devices_are_created_and_destroyed_from_many_threads() {
    // Probe once so a machine without a GPU skips instead of failing in every thread.
    let Some(ctx) = probe() else {
        return;
    };
    drop(ctx);
    let start = Barrier::new(THREADS);
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                start.wait();
                for _ in 0..ROUNDS {
                    render_once(GpuContext::new_headless().expect("device"));
                }
            });
        }
    });
}

#[test]
fn contexts_alive_at_once_stay_usable() {
    let Some(first) = probe() else {
        return;
    };
    let mut contexts = vec![first];
    contexts.extend((1..4).map(|_| GpuContext::new_headless().expect("device")));
    // Drop them from as many threads at once while new ones are being created.
    std::thread::scope(|scope| {
        for ctx in contexts {
            scope.spawn(move || drop(ctx));
            scope.spawn(|| render_once(GpuContext::new_headless().expect("device")));
        }
    });
}
