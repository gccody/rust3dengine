//! The render thread of `ember_runtime::submit`: frames are submitted in order,
//! queue writes behind the gate never reach the frame in flight, and dropping the
//! submitter finishes it.
//!
//! One test on one device, in its own process: the NVIDIA driver can deadlock when a
//! thread that used it exits while other threads destroy devices or GL contexts,
//! which parallel GPU tests in a shared binary do all the time. (The player never
//! does: its main thread waits for the render thread to exit.)

use ember_renderer::{GpuContext, wgpu};
use ember_runtime::submit::FrameSubmitter;

#[test]
fn render_thread_submission() {
    let Ok(ctx) = GpuContext::new_headless() else {
        log::warn!("no GPU adapter; skipping");
        return;
    };
    frames_are_submitted_in_order_on_the_render_thread(&ctx);
    queue_writes_after_the_gate_never_reach_the_frame_in_flight(&ctx);
    dropping_the_submitter_finishes_the_frame_in_flight(&ctx);
}

/// An encoder that clears a 4×4 texture to `color` and copies it into a
/// readback buffer.
fn clear_job(ctx: &GpuContext, color: wgpu::Color) -> (wgpu::CommandEncoder, wgpu::Buffer) {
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
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 256 * 4,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(color),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    }));
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(4),
            },
        },
        wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
    );
    (encoder, buffer)
}

fn first_pixel(ctx: &GpuContext, buffer: &wgpu::Buffer) -> [u8; 4] {
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let data = slice.get_mapped_range().unwrap();
    [data[0], data[1], data[2], data[3]]
}

fn frames_are_submitted_in_order_on_the_render_thread(ctx: &GpuContext) {
    let mut submitter = FrameSubmitter::new(ctx.queue.clone());
    assert!(submitter.settle().is_none(), "nothing in flight");
    let (red, red_buffer) = clear_job(ctx, wgpu::Color::RED);
    assert!(submitter.submit(red, None).is_none());
    assert!(submitter.in_flight());
    let (blue, blue_buffer) = clear_job(ctx, wgpu::Color::BLUE);
    // Submitting the next frame settles the previous one first.
    let first = submitter
        .submit(blue, None)
        .expect("the red frame was submitted");
    assert!(!first.reconfigure, "no swapchain image");
    let second = submitter.settle().expect("the blue frame was submitted");
    assert!(second.start >= first.start);
    assert!(!submitter.in_flight());
    assert_eq!(first_pixel(ctx, &red_buffer), [255, 0, 0, 255]);
    assert_eq!(first_pixel(ctx, &blue_buffer), [0, 0, 255, 255]);
}

/// A buffer of four `u32`s holding `value`, readable by copies.
fn source_buffer(ctx: &GpuContext, value: u32) -> wgpu::Buffer {
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 16,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    ctx.queue
        .write_buffer(&buffer, 0, &value.to_le_bytes().repeat(4));
    buffer
}

/// An encoder copying `source` into a new readback buffer.
fn copy_job(ctx: &GpuContext, source: &wgpu::Buffer) -> (wgpu::CommandEncoder, wgpu::Buffer) {
    let readback = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 16,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_buffer_to_buffer(source, 0, &readback, 0, 16);
    (encoder, readback)
}

fn read_u32(ctx: &GpuContext, buffer: &wgpu::Buffer) -> u32 {
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let data = slice.get_mapped_range().unwrap();
    u32::from_le_bytes([data[0], data[1], data[2], data[3]])
}

fn queue_writes_after_the_gate_never_reach_the_frame_in_flight(ctx: &GpuContext) {
    let mut submitter = FrameSubmitter::new(ctx.queue.clone());
    let gate = submitter.gate();
    gate(); // nothing in flight: returns at once
    let source = source_buffer(ctx, 1);
    let mut frames = Vec::new();
    for value in 2..20u32 {
        // Like a renderer: record a frame reading the per-frame buffer, hand it
        // off, then rewrite the buffer for the next frame behind the gate.
        let (encoder, readback) = copy_job(ctx, &source);
        submitter.submit(encoder, None);
        frames.push(readback);
        gate();
        ctx.queue
            .write_buffer(&source, 0, &value.to_le_bytes().repeat(4));
    }
    submitter.settle();
    for (i, readback) in frames.iter().enumerate() {
        assert_eq!(read_u32(ctx, readback), i as u32 + 1, "frame {i}");
    }
    drop(submitter);
    gate(); // the render thread is gone: never blocks
}

fn dropping_the_submitter_finishes_the_frame_in_flight(ctx: &GpuContext) {
    let mut submitter = FrameSubmitter::new(ctx.queue.clone());
    let (green, buffer) = clear_job(ctx, wgpu::Color::GREEN);
    submitter.submit(green, None);
    drop(submitter);
    assert_eq!(first_pixel(ctx, &buffer), [0, 255, 0, 255]);
}
