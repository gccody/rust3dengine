//! The OpenGL backend's fixes, checked on OpenGL whatever backend the machine prefers.
//!
//! The other GPU tests run on the adapter `GpuContext` picks, which is Vulkan (or Metal,
//! DirectX 12) wherever one exists, so they never exercise wgpu's OpenGL backend. Ember
//! builds a patched wgpu-hal (`third_party/wgpu-hal`, see its README) that fixes what the
//! renderer needs there: sampled multisampled textures (MSAA frames were black), copies of
//! every layer and of cube maps (reflection probes), 3D storage textures (volumetric fog),
//! several devices of one instance on several threads, and desktop GL contexts newer than
//! 3.3 (NVIDIA's driver returned exactly 3.3, without cube-map arrays). This binary creates
//! an OpenGL-only instance and checks each with a readback, so the fixes stay tested on
//! machines whose default backend is another one. Running the whole suite with
//! `WGPU_BACKEND=gl` covers the renderer's passes on OpenGL (see `docs/renderer.md`).
//!
//! Everything runs in one test on its own instance: EGL contexts must not be created and
//! destroyed by parallel tests while threads that used them exit (see
//! `docs/renderer.md`, "Device lifecycle"). Skips without a usable OpenGL adapter.

mod common;

use ember_renderer::glam::{Mat4, Vec2, Vec3};
use ember_renderer::wgpu;
use ember_renderer::{CameraDesc, FrameDesc, GpuContext, MeshData, Renderer};

/// Capabilities the renderer needs (see `ember_renderer::context`).
const NEEDED: wgpu::DownlevelFlags = wgpu::DownlevelFlags::COMPUTE_SHADERS
    .union(wgpu::DownlevelFlags::VERTEX_STORAGE)
    .union(wgpu::DownlevelFlags::FRAGMENT_STORAGE)
    .union(wgpu::DownlevelFlags::CUBE_ARRAY_TEXTURES)
    .union(wgpu::DownlevelFlags::COMPARISON_SAMPLERS);

fn gl_instance() -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::GL;
    wgpu::Instance::new(desc)
}

/// A device on the first OpenGL adapter of `instance` that can run the renderer.
fn gl_device(instance: &wgpu::Instance) -> Option<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::GL));
    for adapter in adapters {
        let info = adapter.get_info();
        let flags = adapter.get_downlevel_capabilities().flags;
        if !flags.contains(NEEDED) {
            eprintln!(
                "skipping OpenGL adapter {}: lacks {:?}",
                info.name,
                NEEDED - flags
            );
            continue;
        }
        let device = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("opengl test device"),
            required_limits: GpuContext::required_limits(&adapter),
            ..Default::default()
        }));
        match device {
            Ok((device, queue)) => return Some((adapter, device, queue)),
            Err(e) => eprintln!("skipping OpenGL adapter {}: {e}", info.name),
        }
    }
    None
}

/// Reads `layers` layers (or 3D slices) of mip 0 of an `Rgba8Unorm` texture.
fn read_rgba8(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    first_layer: u32,
    layers: u32,
) -> Vec<[u8; 4]> {
    let (w, h) = (texture.width(), texture.height());
    let row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * h * layers),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: 0,
                y: 0,
                z: first_layer,
            },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: layers,
        },
    );
    queue.submit([encoder.finish()]);
    buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let data = buffer.slice(..).get_mapped_range().unwrap().to_vec();
    let mut out = Vec::new();
    for r in 0..(h * layers) as usize {
        for x in 0..w as usize {
            let i = r * row as usize + x * 4;
            out.push([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        }
    }
    out
}

fn texture(
    device: &wgpu::Device,
    size: (u32, u32, u32),
    dimension: wgpu::TextureDimension,
    samples: u32,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: size.2,
        },
        mip_level_count: 1,
        sample_count: samples,
        dimension,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage,
        view_formats: &[],
    })
}

/// Clears `view` to `color` in a render pass.
fn clear(encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, color: wgpu::Color) {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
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
    });
}

/// An opaque colour whose channels are `bytes / 255` exactly.
fn color(bytes: [u8; 3]) -> wgpu::Color {
    wgpu::Color {
        r: f64::from(bytes[0]) / 255.0,
        g: f64::from(bytes[1]) / 255.0,
        b: f64::from(bytes[2]) / 255.0,
        a: 1.0,
    }
}

/// A multisampled texture cleared in a render pass, then read sample by sample with
/// `textureLoad` from `texture_multisampled_2d` into a single-sample target.
fn multisampled_textures_can_be_sampled(device: &wgpu::Device, queue: &wgpu::Queue) {
    const SIZE: u32 = 8;
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
    let ms = texture(
        device,
        (SIZE, SIZE, 1),
        wgpu::TextureDimension::D2,
        4,
        usage,
    );
    let out = texture(
        device,
        (SIZE, SIZE, 1),
        wgpu::TextureDimension::D2,
        1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            "@group(0) @binding(0) var t: texture_multisampled_2d<f32>;
             @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
                 let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
                 return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
             }
             @fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
                 return textureLoad(t, vec2<i32>(p.xy), 3);
             }"
            .into(),
        ),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        multiview_mask: None,
        cache: None,
    });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&ms.create_view(&Default::default())),
        }],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    clear(
        &mut encoder,
        &ms.create_view(&Default::default()),
        color([64, 128, 192]),
    );
    {
        let out_view = out.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &out_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
    queue.submit([encoder.finish()]);
    let pixels = read_rgba8(device, queue, &out, 0, 1);
    assert!(
        pixels.iter().all(|p| *p == [64, 128, 192, 255]),
        "every pixel reads the multisampled clear colour, got {:?}",
        pixels[0]
    );
}

/// Faces of a cube map cleared one by one, copied whole into a cube array (the probe
/// atlas's copy) and read back, from the cube itself and from the array.
fn cube_maps_copy_every_face(device: &wgpu::Device, queue: &wgpu::Queue) {
    const SIZE: u32 = 4;
    let faces: [[u8; 3]; 6] = [
        [255, 0, 0],
        [0, 255, 0],
        [0, 0, 255],
        [255, 255, 0],
        [0, 255, 255],
        [255, 0, 255],
    ];
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
        | wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::COPY_SRC
        | wgpu::TextureUsages::COPY_DST;
    let cube = texture(
        device,
        (SIZE, SIZE, 6),
        wgpu::TextureDimension::D2,
        1,
        usage,
    );
    // Bound as a cube (as the renderer does) so OpenGL makes it a cube map.
    let _cube_view = cube.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::Cube),
        ..Default::default()
    });
    let atlas = texture(
        device,
        (SIZE, SIZE, 12),
        wgpu::TextureDimension::D2,
        1,
        usage,
    );
    let mut encoder = device.create_command_encoder(&Default::default());
    for (face, rgb) in faces.iter().enumerate() {
        let view = cube.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_array_layer: face as u32,
            array_layer_count: Some(1),
            ..Default::default()
        });
        clear(&mut encoder, &view, color(*rgb));
    }
    encoder.copy_texture_to_texture(
        cube.as_image_copy(),
        wgpu::TexelCopyTextureInfo {
            texture: &atlas,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: 0, z: 6 },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 6,
        },
    );
    queue.submit([encoder.finish()]);
    let per_face = (SIZE * SIZE) as usize;
    for (source, pixels) in [
        ("cube", read_rgba8(device, queue, &cube, 0, 6)),
        ("cube array", read_rgba8(device, queue, &atlas, 6, 6)),
    ] {
        for (face, rgb) in faces.iter().enumerate() {
            let want = [rgb[0], rgb[1], rgb[2], 255];
            let got = &pixels[face * per_face..(face + 1) * per_face];
            assert!(
                got.iter().all(|p| *p == want),
                "{source} face {face}: want {want:?}, got {:?}",
                got[0]
            );
        }
    }
}

/// A compute shader writes every voxel of a 3D storage texture; every slice reads back.
fn storage_3d_textures_write_every_slice(device: &wgpu::Device, queue: &wgpu::Queue) {
    const SIZE: u32 = 4;
    let volume = texture(
        device,
        (SIZE, SIZE, SIZE),
        wgpu::TextureDimension::D3,
        1,
        wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
    );
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            "@group(0) @binding(0) var volume: texture_storage_3d<rgba8unorm, write>;
             @compute @workgroup_size(4, 4, 4)
             fn main(@builtin(global_invocation_id) id: vec3<u32>) {
                 textureStore(volume, id, vec4<f32>(vec3<f32>(id) * 50.0 / 255.0, 1.0));
             }"
            .into(),
        ),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None,
        layout: None,
        module: &module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&volume.create_view(&Default::default())),
        }],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(1, 1, 1);
    }
    queue.submit([encoder.finish()]);
    let voxels = read_rgba8(device, queue, &volume, 0, SIZE);
    for z in 0..SIZE {
        for y in 0..SIZE {
            for x in 0..SIZE {
                let got = voxels[((z * SIZE + y) * SIZE + x) as usize];
                let want = [(x * 50) as u8, (y * 50) as u8, (z * 50) as u8, 255];
                assert_eq!(got, want, "voxel ({x}, {y}, {z})");
            }
        }
    }
}

/// The renderer on OpenGL: a lit plane with 4x MSAA is not black.
fn msaa_frames_render(ctx: &GpuContext) {
    let mut renderer = Renderer::new(ctx, common::FORMAT).expect("renderer");
    let plane = renderer.create_mesh(ctx, &MeshData::plane(Vec2::splat(2.0), 0));
    let mut settings = common::plain_settings();
    settings.msaa_samples = 4;
    let camera = CameraDesc::look_at(Vec3::new(0.0, 2.0, 3.0), Vec3::ZERO, 0.9, 0.1, 50.0);
    let draws = [common::draw(
        plane,
        common::gray(0.6, 0.5),
        Mat4::IDENTITY,
        false,
    )];
    let frame = FrameDesc {
        draws: &draws,
        ..FrameDesc::new(camera, &settings)
    };
    let image = common::render(&mut renderer, ctx, &frame, 32, 32);
    let center = image.pixel(16, 16);
    assert!(center[0] > 20, "the plane is lit with MSAA: {center:?}");
}

/// Two devices of one instance (sharing its EGL context) clear and read back textures
/// from two threads at once.
fn devices_of_one_instance_take_turns(instance: &wgpu::Instance) {
    let devices: Vec<_> = (0..2).filter_map(|_| gl_device(instance)).collect();
    assert_eq!(devices.len(), 2, "a second device of the same adapter");
    std::thread::scope(|scope| {
        for (i, (_, device, queue)) in devices.iter().enumerate() {
            scope.spawn(move || {
                let target = texture(
                    device,
                    (4, 4, 1),
                    wgpu::TextureDimension::D2,
                    1,
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                );
                for round in 0..20u8 {
                    let rgb = [round * 10, i as u8 * 100, 50];
                    let mut encoder = device.create_command_encoder(&Default::default());
                    clear(
                        &mut encoder,
                        &target.create_view(&Default::default()),
                        color(rgb),
                    );
                    queue.submit([encoder.finish()]);
                    let pixels = read_rgba8(device, queue, &target, 0, 1);
                    assert!(pixels.iter().all(|p| *p == [rgb[0], rgb[1], rgb[2], 255]));
                }
            });
        }
    });
}

#[test]
fn opengl_backend_fixes() {
    let instance = gl_instance();
    let Some((adapter, device, queue)) = gl_device(&instance) else {
        eprintln!("skipping OpenGL tests: no OpenGL adapter can run the renderer");
        return;
    };
    eprintln!("OpenGL adapter: {:?}", adapter.get_info());
    multisampled_textures_can_be_sampled(&device, &queue);
    cube_maps_copy_every_face(&device, &queue);
    storage_3d_textures_write_every_slice(&device, &queue);
    devices_of_one_instance_take_turns(&instance);
    let ctx = GpuContext::from_parts(instance, adapter, device, queue);
    msaa_frames_render(&ctx);
}
