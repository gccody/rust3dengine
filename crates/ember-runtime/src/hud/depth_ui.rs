//! Depth-tested drawing of world-space canvases inside egui's HUD pass.
//!
//! egui-wgpu's pipeline has no depth test (and the HUD pass no depth attachment), so a
//! world-space canvas would show through the walls in front of it. Instead of rasterizing
//! the canvas into the scene, the HUD keeps egui's tessellation (text, images, clipping all
//! identical) and draws the canvas's triangles with this pipeline: egui's vertex format,
//! color math and blending, plus a fragment test of the canvas plane's depth (affine in
//! screen space, [`DepthPlane`]) against the scene's resolved depth buffer. It runs as an
//! egui paint callback, so it stays in egui's pass and in draw order with the other UI.

use egui::epaint::{ClippedPrimitive, Primitive};
use ember_renderer::{GpuContext, wgpu};

use super::DepthPlane;

/// Bytes per vertex (position, uv: `f32x2` each; color: `u32`), as egui lays them out.
const VERTEX_SIZE: u64 = 5 * 4;
/// Bytes of the uniform block (`Locals` in the shader).
const LOCALS_SIZE: u64 = 32;

/// The depth-tested UI pipeline for one target format.
pub(crate) struct DepthUi {
    pipeline: wgpu::RenderPipeline,
    locals_layout: wgpu::BindGroupLayout,
    dithering: bool,
    vertex: Option<wgpu::Buffer>,
    index: Option<wgpu::Buffer>,
    locals: Option<wgpu::Buffer>,
}

impl std::fmt::Debug for DepthUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DepthUi").finish_non_exhaustive()
    }
}

/// One textured, clipped draw of a group.
struct Draw {
    scissor: [u32; 4],
    texture: wgpu::BindGroup,
    indices: std::ops::Range<u32>,
    base_vertex: i32,
}

/// The paint callback of one depth group (all GPU handles are cheap clones).
pub(crate) struct GroupCallback {
    pipeline: wgpu::RenderPipeline,
    locals: wgpu::BindGroup,
    offset: u32,
    vertex: wgpu::Buffer,
    index: wgpu::Buffer,
    draws: Vec<Draw>,
}

impl egui_wgpu::CallbackTrait for GroupCallback {
    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _resources: &egui_wgpu::CallbackResources,
    ) {
        if self.draws.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.locals, &[self.offset]);
        pass.set_vertex_buffer(0, self.vertex.slice(..));
        pass.set_index_buffer(self.index.slice(..), wgpu::IndexFormat::Uint32);
        for d in &self.draws {
            let [x, y, w, h] = d.scissor;
            pass.set_scissor_rect(x, y, w, h);
            pass.set_bind_group(1, &d.texture, &[]);
            pass.draw_indexed(d.indices.clone(), d.base_vertex, 0..1);
        }
    }
}

/// The scissor rect of `clip` on a `size` target (`None` when empty).
fn scissor(clip: egui::Rect, size: (u32, u32)) -> Option<[u32; 4]> {
    let x0 = clip.min.x.round().clamp(0.0, size.0 as f32) as u32;
    let y0 = clip.min.y.round().clamp(0.0, size.1 as f32) as u32;
    let x1 = clip.max.x.round().clamp(0.0, size.0 as f32) as u32;
    let y1 = clip.max.y.round().clamp(0.0, size.1 as f32) as u32;
    (x1 > x0 && y1 > y0).then(|| [x0, y0, x1 - x0, y1 - y0])
}

/// A buffer of at least `bytes` (reusing `slot` when it is big enough).
fn ensure(
    device: &wgpu::Device,
    slot: &mut Option<wgpu::Buffer>,
    bytes: u64,
    usage: wgpu::BufferUsages,
    label: &str,
) -> wgpu::Buffer {
    if let Some(b) = slot.as_ref()
        && b.size() >= bytes
    {
        return b.clone();
    }
    let b = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: bytes.max(256).next_power_of_two(),
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    *slot = Some(b.clone());
    b
}

impl DepthUi {
    /// Creates the pipeline for `format` targets (egui-wgpu's default options: dithering on).
    pub(crate) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ember hud depth ui"),
            source: wgpu::ShaderSource::Wgsl(include_str!("depth_ui.wgsl").into()),
        });
        let locals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ember hud depth ui locals"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(LOCALS_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        // The same entries as egui-wgpu's texture layout, so its texture bind groups bind
        // here (WebGPU treats layouts with equal entries as interchangeable).
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ember hud depth ui texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(16),
                        ty: wgpu::BufferBindingType::Uniform,
                    },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ember hud depth ui"),
            bind_group_layouts: &[Some(&locals_layout), Some(&texture_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ember hud depth ui"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: VERTEX_SIZE,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x2, 1 => Float32x2, 2 => Uint32
                    ],
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some(if format.is_srgb() {
                    "fs_main_linear_framebuffer"
                } else {
                    "fs_main_gamma_framebuffer"
                }),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
                            dst_factor: wgpu::BlendFactor::One,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            locals_layout,
            dithering: egui_wgpu::RendererOptions::default().dithering,
            vertex: None,
            index: None,
            locals: None,
        }
    }

    /// Uploads the depth groups' triangles and returns one paint callback per group, in order.
    /// `depth` is the scene's depth buffer (any size: pixels of the `size` target map onto
    /// it); textures come from egui's `renderer`.
    pub(crate) fn prepare(
        &mut self,
        ctx: &GpuContext,
        renderer: &egui_wgpu::Renderer,
        depth: &wgpu::TextureView,
        size: (u32, u32),
        groups: &[(DepthPlane, Vec<ClippedPrimitive>)],
    ) -> Vec<GroupCallback> {
        let device = &ctx.device;
        let mut vertices: Vec<u8> = Vec::new();
        let mut indices: Vec<u8> = Vec::new();
        let mut draws: Vec<Vec<Draw>> = Vec::with_capacity(groups.len());
        let mut vertex_count: usize = 0;
        let mut index_count: u32 = 0;
        for (_, prims) in groups {
            let mut group = Vec::new();
            for p in prims {
                let Primitive::Mesh(mesh) = &p.primitive else {
                    continue;
                };
                let (Some(scissor), Some(texture)) = (
                    scissor(p.clip_rect, size),
                    renderer.texture(&mesh.texture_id),
                ) else {
                    continue;
                };
                if mesh.indices.is_empty() || vertex_count > i32::MAX as usize {
                    continue;
                }
                for v in &mesh.vertices {
                    vertices.extend_from_slice(&v.pos.x.to_le_bytes());
                    vertices.extend_from_slice(&v.pos.y.to_le_bytes());
                    vertices.extend_from_slice(&v.uv.x.to_le_bytes());
                    vertices.extend_from_slice(&v.uv.y.to_le_bytes());
                    vertices.extend_from_slice(&v.color.to_array());
                }
                for i in &mesh.indices {
                    indices.extend_from_slice(&i.to_le_bytes());
                }
                let start = index_count;
                index_count += mesh.indices.len() as u32;
                group.push(Draw {
                    scissor,
                    texture: texture.bind_group.clone(),
                    indices: start..index_count,
                    base_vertex: vertex_count as i32,
                });
                vertex_count += mesh.vertices.len();
            }
            draws.push(group);
        }
        let stride =
            u64::from(device.limits().min_uniform_buffer_offset_alignment).max(LOCALS_SIZE);
        let mut locals = vec![0u8; (stride * groups.len().max(1) as u64) as usize];
        for (i, (plane, _)) in groups.iter().enumerate() {
            let at = i * stride as usize;
            let words: [[u8; 4]; 8] = [
                (size.0 as f32).to_le_bytes(),
                (size.1 as f32).to_le_bytes(),
                u32::from(self.dithering).to_le_bytes(),
                0u32.to_le_bytes(),
                plane.coeffs.x.to_le_bytes(),
                plane.coeffs.y.to_le_bytes(),
                plane.coeffs.z.to_le_bytes(),
                0f32.to_le_bytes(),
            ];
            for (k, w) in words.iter().enumerate() {
                locals[at + k * 4..at + k * 4 + 4].copy_from_slice(w);
            }
        }
        let vertex = ensure(
            device,
            &mut self.vertex,
            vertices.len() as u64,
            wgpu::BufferUsages::VERTEX,
            "ember hud depth ui vertices",
        );
        let index = ensure(
            device,
            &mut self.index,
            indices.len() as u64,
            wgpu::BufferUsages::INDEX,
            "ember hud depth ui indices",
        );
        let uniform = ensure(
            device,
            &mut self.locals,
            locals.len() as u64,
            wgpu::BufferUsages::UNIFORM,
            "ember hud depth ui locals",
        );
        if !vertices.is_empty() {
            ctx.queue.write_buffer(&vertex, 0, &vertices);
            ctx.queue.write_buffer(&index, 0, &indices);
        }
        ctx.queue.write_buffer(&uniform, 0, &locals);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ember hud depth ui locals"),
            layout: &self.locals_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &uniform,
                        offset: 0,
                        size: wgpu::BufferSize::new(LOCALS_SIZE),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
            ],
        });
        draws
            .into_iter()
            .enumerate()
            .map(|(i, draws)| GroupCallback {
                pipeline: self.pipeline.clone(),
                locals: bind.clone(),
                offset: (i as u64 * stride) as u32,
                vertex: vertex.clone(),
                index: index.clone(),
                draws,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scissors_clamp_to_the_target() {
        let r = |x0: f32, y0: f32, x1: f32, y1: f32| {
            egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
        };
        assert_eq!(
            scissor(r(-5.0, 2.0, 50.0, 30.0), (40, 20)),
            Some([0, 2, 40, 18])
        );
        assert_eq!(scissor(r(50.0, 2.0, 60.0, 30.0), (40, 20)), None);
        assert_eq!(scissor(egui::Rect::NOTHING, (40, 20)), None);
    }
}
