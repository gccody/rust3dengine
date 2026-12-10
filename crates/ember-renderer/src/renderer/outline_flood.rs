//! Screen-space outlines for the surfaces inverted hulls cannot outline: open meshes (a
//! plane's hull fills its silhouette from behind), alpha-masked materials (the hull has no
//! cut-outs) and blended ones (the hull shows through them).
//!
//! Those draws are rendered a second time after the depth prepass into a small seed image
//! (their fogged outline colour, width and depth, with a depth buffer of their own so the
//! nearest outlined surface wins), then a jump flood (Rong & Tan) gives every pixel the coordinates
//! of the nearest seed pixel in `log2(width)` fullscreen passes, and the forward pass draws
//! the outline where a pixel lies within that seed's width, at the seed's depth, right
//! after the hulls. So it hides behind nearer geometry, covers the sky and is fogged like
//! the hulls, and costs nothing in frames without such outlines: the images are created
//! on first use and the passes only run when an outlined open, masked or blended surface
//! is on screen.
//!
//! The seed image carries the depth as bits in an integer channel rather than having the
//! composite read the seed depth buffer: OpenGL's shading language cannot load from depth
//! textures (only compare against them), and the composite needs the exact value to write.
//!
//! Outlines are at most [`MAX_OUTLINE_PX`] wide, so the flood starts at the smallest power
//! of two that reaches the widest outline of the frame (six passes at the widest).

use crate::gpu_util::{self, DEPTH_FORMAT, HDR_FORMAT, src, uniform_entry};

/// The widest outline in pixels (`StylizedShading` sanitizes to it).
pub(crate) const MAX_OUTLINE_PX: f32 = crate::effects::MAX_OUTLINE_WIDTH;

/// Seed image: fogged outline colour and width in pixels as two half-float pairs (x: rg,
/// y: b and width), the surface's depth as `f32` bits (z) and 1 where a seed is (w).
pub(crate) const SEED_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Uint;
/// Jump-flood image: the nearest seed's pixel coordinates.
const FLOOD_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Uint;
/// Flood steps, largest first (a step of `k` reaches seeds up to `2k - 1` pixels away).
const STEPS: [u32; 6] = [32, 16, 8, 4, 2, 1];
/// Uniform offset alignment of the step buffer.
const STEP_STRIDE: u64 = 256;

/// Pipelines and (render-size) images of the flood outlines.
#[derive(Debug)]
pub(super) struct FloodOutlines {
    layout: wgpu::BindGroupLayout,
    init: wgpu::RenderPipeline,
    step: wgpu::RenderPipeline,
    /// The composite drawn in the forward pass, per sample count.
    composite: std::collections::HashMap<u32, wgpu::RenderPipeline>,
    module: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    steps: wgpu::Buffer,
    images: Option<FloodImages>,
}

/// The render-size images and their bind groups.
#[derive(Debug)]
struct FloodImages {
    size: (u32, u32),
    seed_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    flood_views: [wgpu::TextureView; 2],
    /// `[source flood image][step index]`: groups reading flood image 0 or 1.
    groups: [Vec<wgpu::BindGroup>; 2],
}

/// The first flood step that reaches an outline `width` pixels wide (plus its soft edge).
pub(super) fn first_step(width: f32) -> usize {
    let reach = width.clamp(0.0, MAX_OUTLINE_PX).ceil() as u32 + 1;
    STEPS.iter().rposition(|k| 2 * k > reach).unwrap_or(0)
}

impl FloodOutlines {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let fs = wgpu::ShaderStages::FRAGMENT;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("flood outline layout"),
            entries: &[
                gpu_util::texture_entry(
                    0,
                    fs,
                    wgpu::TextureSampleType::Uint,
                    wgpu::TextureViewDimension::D2,
                ),
                gpu_util::texture_entry(
                    1,
                    fs,
                    wgpu::TextureSampleType::Uint,
                    wgpu::TextureViewDimension::D2,
                ),
                uniform_entry(2, fs, false),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("flood outline pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = gpu_util::shader(
            device,
            "flood outline shader",
            &[src::FULLSCREEN, src::OUTLINE_FLOOD],
        );
        let flood = |label: &str, entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_fullscreen"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(FLOOD_FORMAT.into())],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let init = flood("flood outline init", "fs_flood_init");
        let step = flood("flood outline step", "fs_flood_step");
        let mut data = vec![0u8; STEPS.len() * STEP_STRIDE as usize];
        for (i, k) in STEPS.iter().enumerate() {
            let at = i * STEP_STRIDE as usize;
            data[at..at + 4].copy_from_slice(&k.to_le_bytes());
        }
        let steps = wgpu::util::DeviceExt::create_buffer_init(
            device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("flood outline steps"),
                contents: &data,
                usage: wgpu::BufferUsages::UNIFORM,
            },
        );
        Self {
            layout,
            init,
            step,
            composite: std::collections::HashMap::new(),
            module,
            pipeline_layout,
            steps,
            images: None,
        }
    }

    /// Creates the images for a render size (kept while the size stays) and the composite
    /// pipeline for a sample count.
    pub(super) fn ensure(&mut self, device: &wgpu::Device, size: (u32, u32), samples: u32) {
        if !self.composite.contains_key(&samples) {
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("flood outline composite"),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.module,
                    entry_point: Some("vs_fullscreen"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: Some("fs_flood_composite"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                // Reversed Z: nearer is greater. Written, like the hulls.
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Greater),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                multiview_mask: None,
                cache: None,
            });
            self.composite.insert(samples, pipeline);
        }
        if self.images.as_ref().is_some_and(|i| i.size == size) {
            return;
        }
        let image = |label: &str, format: wgpu::TextureFormat, usage: wgpu::TextureUsages| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size.0.max(1),
                        height: size.1.max(1),
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let sampled = wgpu::TextureUsages::TEXTURE_BINDING;
        let seed_view = image("flood outline seeds", SEED_FORMAT, sampled);
        // Only depth tested: the seeds carry the depth the composite writes.
        let depth_view = image(
            "flood outline seed depth",
            DEPTH_FORMAT,
            wgpu::TextureUsages::empty(),
        );
        let flood_views = [
            image("flood outline flood a", FLOOD_FORMAT, sampled),
            image("flood outline flood b", FLOOD_FORMAT, sampled),
        ];
        let groups = [0, 1].map(|source: usize| {
            (0..STEPS.len())
                .map(|i| {
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("flood outline group"),
                        layout: &self.layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(&seed_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&flood_views[source]),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                    buffer: &self.steps,
                                    offset: i as u64 * STEP_STRIDE,
                                    size: wgpu::BufferSize::new(16),
                                }),
                            },
                        ],
                    })
                })
                .collect()
        });
        self.images = Some(FloodImages {
            size,
            seed_view,
            depth_view,
            flood_views,
            groups,
        });
    }

    /// The seed pass's attachments (colour cleared to no seed, depth to the far plane);
    /// `timing` is its `timestamp_writes` (see `Renderer::pass_timestamps`).
    pub(super) fn seed_pass<'e>(
        &self,
        encoder: &'e mut wgpu::CommandEncoder,
        timing: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> Option<wgpu::RenderPass<'e>> {
        let images = self.images.as_ref()?;
        Some(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("flood outline seeds"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &images.seed_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &images.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: timing,
            occlusion_query_set: None,
            multiview_mask: None,
        }))
    }

    /// Floods the seeds from step `first` (see [`first_step`]); returns the flood image
    /// the composite reads. `timing` gives each pass its `timestamp_writes` (see
    /// `Renderer::pass_timestamps`).
    pub(super) fn encode_flood<'t>(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        first: usize,
        timing: &dyn Fn() -> Option<wgpu::RenderPassTimestampWrites<'t>>,
    ) -> usize {
        let Some(images) = &self.images else {
            return 0;
        };
        let mut pass = |label: &str, pipeline: &wgpu::RenderPipeline, group, target: usize| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &images.flood_views[target],
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: timing(),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..3, 0..1);
        };
        // The init pass reads the seeds only; its group's flood image is the other one.
        pass("flood outline init", &self.init, &images.groups[1][0], 0);
        let mut current = 0;
        for step in first.min(STEPS.len() - 1)..STEPS.len() {
            // Group `step` of the current image carries that step's size.
            let Some(group) = images.groups[current].get(step) else {
                break;
            };
            let target = 1 - current;
            pass("flood outline step", &self.step, group, target);
            current = target;
        }
        current
    }

    /// Draws the outlines into the forward pass (reading flood image `flood`).
    pub(super) fn draw_composite(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        samples: u32,
        flood: usize,
    ) {
        let (Some(images), Some(pipeline)) = (&self.images, self.composite.get(&samples)) else {
            return;
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &images.groups[flood.min(1)][0], &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flood_starts_at_the_step_that_reaches_the_widest_outline() {
        // A step of k reaches 2k - 1 pixels; the outline needs its width plus a soft pixel.
        for w in [0.0, 0.5, 1.0, 3.0, 7.0, 12.5, 31.0, 32.0, 100.0, f32::NAN] {
            let first = first_step(w);
            let reach: u32 = STEPS[first..].iter().sum();
            let needed = if w.is_nan() {
                1
            } else {
                w.clamp(0.0, MAX_OUTLINE_PX).ceil() as u32 + 1
            };
            assert!(reach >= needed, "{w}: {reach} < {needed}");
        }
        assert_eq!(STEPS[first_step(3.0)], 4);
        assert_eq!(STEPS[first_step(32.0)], 32);
        assert_eq!(first_step(1.0), STEPS.len() - 2);
    }
}
