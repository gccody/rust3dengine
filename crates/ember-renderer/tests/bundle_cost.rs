//! What render bundles would save a reflection probe face (`docs/backlog.md`,
//! "reflection probes"): the CPU cost of recording, finishing (wgpu's
//! validation) and submitting a pass of `N` indexed draws, each switching its
//! material bind group like the engine's forward pass does, issued directly
//! against the same draws executed from a render bundle recorded once.
//!
//! Ignored by default (a measurement, not a check):
//! `cargo test --release -p ember-renderer --test bundle_cost -- --ignored --nocapture`.
//! `DRAWS` sets the draw counts (default `250,1000,4000`).

#![allow(clippy::print_stdout)]

mod common;

use std::time::{Duration, Instant};

use ember_renderer::wgpu;
use wgpu::util::DeviceExt;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const SIZE: u32 = 128;
const MATERIALS: usize = 64;
const FRAMES: usize = 200;

const SHADER: &str = r"
struct U { v: vec4<f32> }
@group(0) @binding(0) var<uniform> view: U;
@group(1) @binding(0) var<uniform> material: U;
@vertex fn vs(@location(0) p: vec3<f32>, @builtin(instance_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(p * 0.01 + view.v.xyz + vec3<f32>(f32(i % 7u) * 0.01, 0.0, 0.5), 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return material.v; }
";

struct Scene {
    pipeline: wgpu::RenderPipeline,
    view: wgpu::BindGroup,
    materials: Vec<wgpu::BindGroup>,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    target: wgpu::TextureView,
}

impl Scene {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bundle cost"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("bundle cost"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: 12,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3],
                })],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let group = |layout: u32, value: [f32; 4]| {
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&value),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(layout),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            })
        };
        let view = group(0, [0.0; 4]);
        let materials = (0..MATERIALS)
            .map(|i| group(1, [i as f32 / MATERIALS as f32, 0.5, 0.25, 1.0]))
            .collect();
        let cube: Vec<f32> = (0..8u8)
            .flat_map(|i| {
                [
                    f32::from(i & 1),
                    f32::from((i >> 1) & 1),
                    f32::from((i >> 2) & 1),
                ]
            })
            .collect();
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&cube),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let index_data: Vec<u32> = [
            0, 1, 3, 0, 3, 2, 4, 6, 7, 4, 7, 5, 0, 4, 5, 0, 5, 1, 2, 3, 7, 2, 7, 6, 0, 2, 6, 0, 6,
            4, 1, 5, 7, 1, 7, 3,
        ]
        .to_vec();
        let indices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&index_data),
            usage: wgpu::BufferUsages::INDEX,
        });
        let target = device
            .create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: SIZE,
                    height: SIZE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&Default::default());
        Self {
            pipeline,
            view,
            materials,
            vertices,
            indices,
            target,
        }
    }

    /// The draws of one pass, as the engine issues them: a material switch and an
    /// indexed draw per batch.
    fn draws<'a, P: DrawCommands<'a>>(&'a self, pass: &mut P, draws: usize) {
        pass.pipeline(&self.pipeline);
        pass.group(0, &self.view);
        pass.buffers(&self.vertices, &self.indices);
        for i in 0..draws {
            pass.group(1, &self.materials[i % MATERIALS]);
            pass.draw(i as u32);
        }
    }

    fn bundle(&self, device: &wgpu::Device, draws: usize) -> wgpu::RenderBundle {
        let mut encoder =
            device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
                label: Some("static draws"),
                color_formats: &[Some(FORMAT)],
                depth_stencil: None,
                sample_count: 1,
                multiview: None,
            });
        self.draws(&mut encoder, draws);
        encoder.finish(&wgpu::RenderBundleDescriptor {
            label: Some("static draws"),
        })
    }

    /// Records one pass (direct draws, or `bundle`), finishes and submits it; returns the
    /// time of each step.
    fn frame(
        &self,
        ctx: &wgpu::Device,
        queue: &wgpu::Queue,
        draws: usize,
        bundle: Option<&wgpu::RenderBundle>,
    ) -> [Duration; 3] {
        let start = Instant::now();
        let mut encoder = ctx.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("face"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.target,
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
            match bundle {
                Some(b) => pass.execute_bundles([b]),
                None => self.draws(&mut pass, draws),
            }
        }
        let recorded = Instant::now();
        let buffer = encoder.finish();
        let finished = Instant::now();
        queue.submit([buffer]);
        let submitted = Instant::now();
        [recorded - start, finished - recorded, submitted - finished]
    }
}

/// The commands [`Scene::draws`] issues, on a pass or a bundle encoder (which keeps
/// what it binds borrowed for `'a`).
trait DrawCommands<'a> {
    fn pipeline(&mut self, p: &'a wgpu::RenderPipeline);
    fn group(&mut self, index: u32, g: &'a wgpu::BindGroup);
    fn buffers(&mut self, v: &'a wgpu::Buffer, i: &'a wgpu::Buffer);
    fn draw(&mut self, instance: u32);
}

macro_rules! draw_commands {
    ($t:ty) => {
        impl<'a> DrawCommands<'a> for $t {
            fn pipeline(&mut self, p: &'a wgpu::RenderPipeline) {
                self.set_pipeline(p);
            }
            fn group(&mut self, index: u32, g: &'a wgpu::BindGroup) {
                self.set_bind_group(index, g, &[]);
            }
            fn buffers(&mut self, v: &'a wgpu::Buffer, i: &'a wgpu::Buffer) {
                self.set_vertex_buffer(0, v.slice(..));
                self.set_index_buffer(i.slice(..), wgpu::IndexFormat::Uint32);
            }
            fn draw(&mut self, instance: u32) {
                self.draw_indexed(0..36, 0, instance..instance + 1);
            }
        }
    };
}
draw_commands!(wgpu::RenderPass<'_>);
draw_commands!(wgpu::RenderBundleEncoder<'a>);

fn median(mut v: Vec<Duration>) -> f64 {
    v.sort();
    v[v.len() / 2].as_secs_f64() * 1e3
}

#[test]
#[ignore = "measurement: run with --release --ignored --nocapture"]
fn bundles_against_direct_draws() {
    let Some(ctx) = common::gpu() else {
        return;
    };
    let counts: Vec<usize> = std::env::var("DRAWS")
        .ok()
        .map(|s| s.split(',').filter_map(|n| n.trim().parse().ok()).collect())
        .unwrap_or_else(|| vec![250, 1000, 4000]);
    let scene = Scene::new(&ctx.device);
    for draws in counts {
        let built = Instant::now();
        let bundle = scene.bundle(&ctx.device, draws);
        let build = built.elapsed().as_secs_f64() * 1e3;
        let mut direct = [Vec::new(), Vec::new(), Vec::new()];
        let mut bundled = [Vec::new(), Vec::new(), Vec::new()];
        // Interleaved, so both see the same machine load.
        for _ in 0..FRAMES {
            for (out, b) in [(&mut direct, None), (&mut bundled, Some(&bundle))] {
                let t = scene.frame(&ctx.device, &ctx.queue, draws, b);
                for (o, d) in out.iter_mut().zip(t) {
                    o.push(d);
                }
                ctx.device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .expect("device polls");
            }
        }
        let [dr, df, ds] = direct.map(median);
        let [br, bf, bs] = bundled.map(median);
        println!(
            "draws={draws} direct: record {dr:.3} finish {df:.3} submit {ds:.3} total {:.3} ms | \
             bundle: record {br:.3} finish {bf:.3} submit {bs:.3} total {:.3} ms | \
             building the bundle {build:.3} ms",
            dr + df + ds,
            br + bf + bs
        );
    }
}
