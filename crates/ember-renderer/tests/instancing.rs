//! GPU tests of instanced mesh batches (mesh particles) and level-of-detail cross-fades:
//! a batch draws the same pixels as one draw per instance in no more calls, tints each
//! instance, skips garbage, clips its range; complementary fades cover every pixel exactly
//! once; a custom shader whose pipelines are still building is hidden in live frames.
//! Every test skips without a GPU adapter.

mod common;

use common::{Image, draw, plain_settings, project, render, setup};
use ember_renderer::glam::{Mat4, Vec2, Vec3, Vec4};
use ember_renderer::{
    CameraDesc, DebugView, DrawItem, FrameDesc, GpuContext, InstanceBatch, MaterialParams,
    MeshData, MeshInstance, RenderSettings, Renderer, Tonemapper, wgpu,
};

const W: u32 = 96;
const H: u32 = 96;

fn flat() -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = Vec3::ZERO;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(Vec3::new(0.0, 0.0, 6.0), Vec3::ZERO, 0.8, 0.1, 50.0)
}

fn white() -> MaterialParams {
    MaterialParams::color(Vec4::ONE, 0.0, 0.5)
}

/// Five cubes in a row, tinted red, green, blue, yellow and white.
fn row() -> Vec<MeshInstance> {
    let tints = [
        Vec4::new(1.0, 0.0, 0.0, 1.0),
        Vec4::new(0.0, 1.0, 0.0, 1.0),
        Vec4::new(0.0, 0.0, 1.0, 1.0),
        Vec4::new(1.0, 1.0, 0.0, 1.0),
        Vec4::ONE,
    ];
    tints
        .iter()
        .enumerate()
        .map(|(i, &color)| MeshInstance {
            transform: Mat4::from_translation(Vec3::new(i as f32 - 2.0, 0.0, 0.0))
                * Mat4::from_rotation_y(0.3 * i as f32),
            color,
        })
        .collect()
}

fn max_difference(a: &Image, b: &Image) -> u8 {
    a.pixels
        .iter()
        .zip(&b.pixels)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

#[test]
fn a_batch_draws_like_one_draw_per_instance_in_one_call() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let cube = renderer.create_mesh(&ctx, &MeshData::cube(0.6));
    let mut settings = flat();
    let instances = row();
    for view in [DebugView::Unlit, DebugView::Lit] {
        let mut lit = settings.clone();
        lit.ibl_intensity = if view == DebugView::Lit { 1.0 } else { 0.0 };
        let batches = [InstanceBatch {
            mesh: cube,
            material: white(),
            cast_shadows: true,
            decal_layers: 1,
            first: 0,
            count: instances.len() as u32,
        }];
        let batched = FrameDesc {
            instance_batches: &batches,
            mesh_instances: &instances,
            debug_view: view,
            ..FrameDesc::new(camera(), &lit)
        };
        let a = render(&mut renderer, &ctx, &batched, W, H);
        let batched_calls = renderer.frame_stats().draw_calls;
        let draws: Vec<DrawItem> = instances
            .iter()
            .map(|i| {
                let mut m = white();
                m.base_color = i.color;
                draw(cube, m, i.transform, true)
            })
            .collect();
        let separate = FrameDesc {
            draws: &draws,
            debug_view: view,
            ..FrameDesc::new(camera(), &lit)
        };
        let b = render(&mut renderer, &ctx, &separate, W, H);
        let separate_calls = renderer.frame_stats().draw_calls;
        a.save(&format!("instancing_{view:?}"));
        assert!(
            max_difference(&a, &b) <= 2,
            "{view:?}: the batch matches one draw per instance"
        );
        // Separate draws of one mesh batch too; the batch never costs more calls.
        assert!(
            batched_calls <= separate_calls,
            "{view:?}: {batched_calls} calls batched, {separate_calls} separate"
        );
        if view == DebugView::Unlit {
            for (i, instance) in instances.iter().enumerate() {
                let (x, y) = project(&camera(), W, H, Vec3::new(i as f32 - 2.0, 0.0, 0.0));
                let p = a.pixel(x, y);
                let want = instance.color.truncate() * 255.0;
                for c in 0..3 {
                    assert!(
                        (f32::from(p[c]) - want[c]).abs() < 8.0,
                        "instance {i} tinted {want}: {p:?}"
                    );
                }
            }
        }
    }

    // Garbage transforms are skipped, ranges clipped to the slice, empty batches cost
    // nothing; the wireframe view draws the batch too.
    let mut garbage = row();
    garbage[1].transform = Mat4::from_translation(Vec3::NAN);
    garbage[3].color = Vec4::NAN;
    let batches = [
        InstanceBatch {
            mesh: cube,
            material: white(),
            cast_shadows: false,
            decal_layers: 1,
            first: 0,
            count: u32::MAX,
        },
        InstanceBatch {
            mesh: cube,
            material: white(),
            cast_shadows: false,
            decal_layers: 1,
            first: 99,
            count: 3,
        },
    ];
    settings.ibl_intensity = 1.0;
    let frame = FrameDesc {
        instance_batches: &batches,
        mesh_instances: &garbage,
        debug_view: DebugView::Wireframe,
        ..FrameDesc::new(camera(), &settings)
    };
    let img = render(&mut renderer, &ctx, &frame, W, H);
    let (gx, gy) = project(&camera(), W, H, Vec3::new(-1.0, 0.0, 0.0));
    assert!(img.luma(gx, gy) < 1.0, "the NaN instance is not drawn");
    let (yx, yy) = project(&camera(), W, H, Vec3::new(1.0, 0.0, 0.0));
    assert!(img.luma(yx, yy) > 10.0, "a NaN tint counts as white");
}

/// Counts the red, green and background pixels of `img` inside the square around its
/// centre.
fn coverage(img: &Image, half: u32) -> (u32, u32, u32) {
    let (mut red, mut green, mut none) = (0, 0, 0);
    for y in H / 2 - half..H / 2 + half {
        for x in W / 2 - half..W / 2 + half {
            let p = img.pixel(x, y);
            match (p[0] > 128, p[1] > 128) {
                (true, false) => red += 1,
                (false, true) => green += 1,
                _ => none += 1,
            }
        }
    }
    (red, green, none)
}

#[test]
fn complementary_lod_fades_cover_every_pixel_once() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let quad = renderer.create_mesh(&ctx, &MeshData::plane(Vec2::splat(4.0), 0));
    let facing = Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2);
    let settings = flat();
    let red = MaterialParams::color(Vec4::new(1.0, 0.0, 0.0, 1.0), 0.0, 0.5);
    let green = MaterialParams::color(Vec4::new(0.0, 1.0, 0.0, 1.0), 0.0, 0.5);
    let shoot = |renderer: &mut Renderer, fade: f32| {
        let draws = [
            DrawItem {
                fade,
                ..draw(quad, red, facing, true)
            },
            DrawItem {
                fade: -fade,
                ..draw(quad, green, facing, true)
            },
        ];
        let frame = FrameDesc {
            draws: &draws,
            debug_view: DebugView::Unlit,
            ..FrameDesc::new(camera(), &settings)
        };
        render(renderer, &ctx, &frame, W, H)
    };
    let half = 16;
    let total = (2 * half * 2 * half) as f32;
    for fade in [0.1f32, 0.25, 0.5, 0.75, 0.9] {
        let img = shoot(&mut renderer, fade);
        img.save(&format!("lod_fade_{fade}"));
        let (red, green, none) = coverage(&img, half);
        assert_eq!(none, 0, "fade {fade}: every pixel shows one level");
        let share = red as f32 / total;
        assert!(
            (share - fade).abs() < 0.08,
            "fade {fade}: the level fading in covers {share} ({red} red, {green} green)"
        );
    }
    // No fade draws both whole (the later one wins the depth tie or not; either way no
    // pixel is empty), and garbage fades count as none.
    for fade in [0.0, f32::NAN, 1.0] {
        let (.., none) = coverage(&shoot(&mut renderer, fade), half);
        assert_eq!(none, 0, "fade {fade}");
    }
}

/// Renders `frame` like a live frame (no waiting for custom pipelines) and reads it back.
fn live(renderer: &mut Renderer, ctx: &GpuContext, frame: &FrameDesc<'_>) -> Image {
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("live target"),
        size: wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: renderer.output_format(),
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    renderer.render(ctx, frame, &view, W, H);
    let row = (W * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live readback"),
        size: u64::from(row * H),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(H),
            },
        },
        wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
    );
    ctx.queue.submit([encoder.finish()]);
    buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let data = buffer.slice(..).get_mapped_range().unwrap();
    let mut pixels = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        let start = (y * row) as usize;
        pixels.extend_from_slice(&data[start..start + (W * 4) as usize]);
    }
    Image::new(W, H, pixels)
}

#[test]
fn custom_shaders_are_hidden_while_their_pipelines_build() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let sphere = renderer.create_mesh(&ctx, &MeshData::uv_sphere(1.0, 32, 16));
    let source = "\
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    out.emissive = vec3<f32>(1.0, 0.0, 0.0);
    return out;
}
";
    let compiled = ember_renderer::custom_shader::compile(source).expect("shader compiles");
    let params = compiled.info().pack(|_| None);
    let shader = renderer
        .create_custom_shader(&ctx, &compiled)
        .expect("GPU accepts the shader");
    let custom = ember_renderer::CustomShading::new(shader, params);
    let mut material = MaterialParams::color(Vec4::new(0.0, 0.0, 1.0, 1.0), 0.0, 0.5);
    material.emissive = Vec3::new(0.0, 0.0, 1.0);
    material.emissive_strength = 1.0;
    material.custom = Some(custom);
    // 4x MSAA: creating the shader prewarms only the single-sample set, so the first
    // live frame must start the 4x one and cannot have it yet.
    let mut settings = flat();
    settings.msaa_samples = 4;
    let draws = [draw(sphere, material, Mat4::IDENTITY, false)];
    let instances = [MeshInstance {
        transform: Mat4::from_translation(Vec3::new(2.0, 0.0, 0.0)),
        color: Vec4::ONE,
    }];
    let batches = [InstanceBatch {
        mesh: sphere,
        material,
        cast_shadows: false,
        decal_layers: 1,
        first: 0,
        count: 1,
    }];
    let frame = FrameDesc {
        draws: &draws,
        instance_batches: &batches,
        mesh_instances: &instances,
        ..FrameDesc::new(camera(), &settings)
    };
    let (cx, cy) = project(&camera(), W, H, Vec3::ZERO);
    let (ix, iy) = project(&camera(), W, H, Vec3::new(2.0, 0.0, 0.0));
    let first = live(&mut renderer, &ctx, &frame);
    if renderer.custom_shader_builds_pending() > 0 {
        assert!(
            first.luma(cx, cy) < 1.0 && first.luma(ix, iy) < 1.0,
            "hidden while building, not drawn built-in (blue): {:?} {:?}",
            first.pixel(cx, cy),
            first.pixel(ix, iy)
        );
    }
    renderer.wait_for_custom_shaders();
    let ready = live(&mut renderer, &ctx, &frame);
    for (x, y) in [(cx, cy), (ix, iy)] {
        let p = ready.pixel(x, y);
        assert!(p[0] > 200 && p[2] < 20, "drawn custom once built: {p:?}");
    }
}
