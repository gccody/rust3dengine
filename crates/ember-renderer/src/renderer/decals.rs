//! Projected box decals (bullet holes, footprints, graffiti, puddles, signage).
//!
//! The forward renderer has no G-buffer to paint into and its fragment stage is close to
//! the limit of sampled textures, so decals cannot be one more texture per material. They
//! use a small screen-space buffer instead: after the depth prepass a decal pass draws each
//! decal's box, reconstructs the position of the opaque surface at every covered pixel from
//! the prepass depth and writes the decal's colour, normal, roughness and metalness, and
//! emission (each from a constant and an optional map, so a decal carries a full
//! material's textures) into a four-layer `Rgba16Float` array (one texture binding in the lighting
//! group; 32 bytes per pixel while a frame draws decals, about 66 MB at 1080p). The opaque forward pass
//! layers that over the surface's material *before* lighting (`decal_apply.wgsl`), so
//! decals are lit, shadowed, fogged and reflected like the surface they lie on.
//!
//! Decals blend in their sort order (then submission order). Surfaces steeper than a
//! decal's fade angle and the ends of its box fade out, so a decal does not streak down
//! walls. Transparent surfaces do not receive decals: the buffer holds one surface per
//! pixel, the opaque one the prepass recorded, and a blended surface in front of it has no
//! depth there to project from (painting them would need the decals evaluated inside the
//! blended forward shader, with every decal texture bound there). The buffer exists only while a frame
//! draws decals; other frames bind a 1×1 placeholder.

use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use glam::Vec4;

use crate::frame::{DecalDesc, TextureHandle};
use crate::gpu_util::{self, float_texture, sampler_entry, src, texture_entry, uniform_entry};

use super::Renderer;

/// Most decals drawn per frame (the rest are skipped, with a warning).
pub const MAX_DECALS: usize = 1024;
/// Binding of the decal buffer in the lighting group (`decal_apply.wgsl`).
pub(crate) const DECAL_BINDING: u32 = 24;
/// Format of the layers of the decal buffer.
const DECAL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Layers of the decal buffer: colour, normal, surface (roughness, metalness), emission.
const DECAL_LAYERS: u32 = 4;
const FS: wgpu::ShaderStages = wgpu::ShaderStages::FRAGMENT;
const VS_FS: wgpu::ShaderStages = wgpu::ShaderStages::VERTEX_FRAGMENT;

/// GPU layout of one decal (`Decal` in `decal.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct DecalUniform {
    world_to_box: [[f32; 4]; 4],
    box_to_world: [[f32; 4]; 4],
    color: [f32; 4],
    params: [f32; 4],
    params2: [f32; 4],
    /// x: roughness, y: metalness, z: 1 when they are written, w: has a surface map.
    surface: [f32; 4],
    /// Linear emission (rgb), w: has an emission map.
    emission: [f32; 4],
}

/// The texture handles a decal's bind group binds: colour, normal, surface and emission
/// map (`None` binds the slot's neutral placeholder).
type DecalTextures = [Option<TextureHandle>; 4];

/// The screen buffer the decal pass writes.
#[derive(Debug)]
struct DecalBuffer {
    size: (u32, u32),
    array_view: wgpu::TextureView,
    layers: [wgpu::TextureView; DECAL_LAYERS as usize],
}

/// Decal pipeline, buffers and this frame's draw list.
#[derive(Debug)]
pub(crate) struct DecalPass {
    pipeline: wgpu::RenderPipeline,
    targets_layout: wgpu::BindGroupLayout,
    decal_layout: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    stride: u64,
    placeholder: wgpu::TextureView,
    buffer: Option<DecalBuffer>,
    /// This frame's scene depth and normals (group 1 of the decal pass).
    targets_group: Option<wgpu::BindGroup>,
    /// Texture bind groups by texture set.
    groups: HashMap<DecalTextures, wgpu::BindGroup>,
    /// This frame's decals in draw order: texture key and uniform slot.
    draws: Vec<(DecalTextures, u32)>,
    /// Whether the lighting group references the full buffer (vs the placeholder) and its
    /// size, to know when it must be rebuilt.
    bound: Option<(u32, u32)>,
    warned: bool,
}

fn decal_texture(device: &wgpu::Device, size: (u32, u32), label: &str) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: DECAL_LAYERS,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DECAL_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

fn array_view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    })
}

/// A finite value clamped to a range, else `fallback`.
fn finite_or(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

/// The uniform of a decal, or `None` when its transform is unusable (non-finite or
/// degenerate). `has`: which of its [`DecalTextures`] are bound. A mirrored transform is
/// unmirrored along X (the box is symmetric) so the box keeps its winding.
fn decal_uniform(d: &DecalDesc, has: [bool; 4]) -> Option<DecalUniform> {
    let flag = |on: bool| f32::from(u8::from(on));
    let mut m = d.transform;
    if !m.is_finite() {
        return None;
    }
    let det = m.determinant();
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    if det < 0.0 {
        m.x_axis = -m.x_axis;
    }
    let inverse = m.inverse();
    if !inverse.is_finite() {
        return None;
    }
    let color = Vec4::new(
        finite_or(d.color.x, 0.0, 64.0, 1.0),
        finite_or(d.color.y, 0.0, 64.0, 1.0),
        finite_or(d.color.z, 0.0, 64.0, 1.0),
        finite_or(d.color.w, 0.0, 1.0, 1.0),
    );
    Some(DecalUniform {
        world_to_box: inverse.to_cols_array_2d(),
        box_to_world: m.to_cols_array_2d(),
        color: color.to_array(),
        params: [
            finite_or(d.normal_strength, 0.0, 8.0, 1.0),
            finite_or(d.angle_fade, -1.0, 0.99, 0.1),
            flag(has[0]),
            flag(has[1]),
        ],
        params2: [
            finite_or(d.depth_fade, 0.0, 1.0, 0.1),
            f32::from(u8::from(d.affect_color)),
            f32::from(d.cull_mask),
            0.0,
        ],
        surface: [
            finite_or(d.roughness, 0.0, 1.0, 0.5),
            finite_or(d.metallic, 0.0, 1.0, 0.0),
            flag(d.affect_surface),
            flag(has[2]),
        ],
        emission: [
            finite_or(d.emission.x, 0.0, 1000.0, 0.0),
            finite_or(d.emission.y, 0.0, 1000.0, 0.0),
            finite_or(d.emission.z, 0.0, 1000.0, 0.0),
            flag(has[3]),
        ],
    })
}

impl DecalPass {
    pub(crate) fn new(device: &wgpu::Device, view_layout: &wgpu::BindGroupLayout) -> Self {
        let targets_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("decal targets layout"),
            entries: &[
                texture_entry(
                    0,
                    FS,
                    crate::pipelines::DEPTH_AS_FLOAT,
                    wgpu::TextureViewDimension::D2,
                ),
                float_texture(1, FS, false),
            ],
        });
        let decal_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("decal layout"),
            entries: &[
                uniform_entry(0, VS_FS, true),
                float_texture(1, FS, true),
                float_texture(2, FS, true),
                sampler_entry(3, FS, wgpu::SamplerBindingType::Filtering),
                // Surface (roughness, metalness) and emission maps.
                float_texture(4, FS, true),
                float_texture(5, FS, true),
            ],
        });
        let module = gpu_util::shader(
            device,
            "decal shader",
            &[src::COMMON, src::NORMAL_PACK, src::DECAL],
        );
        let pl = gpu_util::layout(
            device,
            "decal pl",
            &[view_layout, &targets_layout, &decal_layout],
        );
        let blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let target = Some(wgpu::ColorTargetState {
            format: DECAL_FORMAT,
            blend: Some(blend),
            write_mask: wgpu::ColorWrites::ALL,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("decal pipeline"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_decal"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_decal"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[target.clone(), target.clone(), target.clone(), target],
            }),
            // Back faces only (each covered pixel once, also with the camera inside the
            // box), no depth test: the fragment tests the scene depth itself.
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: Some(wgpu::Face::Front),
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let stride = (size_of::<DecalUniform>() as u64).div_ceil(align) * align;
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("decal uniforms"),
            size: stride * MAX_DECALS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let placeholder = array_view(&decal_texture(device, (1, 1), "decal placeholder"));
        Self {
            pipeline,
            targets_layout,
            decal_layout,
            uniforms,
            stride,
            placeholder,
            buffer: None,
            targets_group: None,
            groups: HashMap::new(),
            draws: Vec::new(),
            bound: None,
            warned: false,
        }
    }

    /// The view the lighting group binds at [`DECAL_BINDING`].
    pub(crate) fn view(&self) -> &wgpu::TextureView {
        match (&self.buffer, self.draws.is_empty()) {
            (Some(b), false) => &b.array_view,
            _ => &self.placeholder,
        }
    }

    /// Number of decals drawn this frame.
    pub(crate) fn count(&self) -> usize {
        self.draws.len()
    }
}

impl Renderer {
    /// Number of decals the last frame drew (invalid ones and those beyond
    /// [`MAX_DECALS`] are not counted).
    #[must_use]
    pub fn drawn_decal_count(&self) -> usize {
        self.decals.count()
    }

    /// Uploads this frame's decals. Returns whether the lighting group must be rebuilt
    /// (the decal buffer was created, resized, or switched to or from the placeholder).
    pub(super) fn prepare_decals(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        decals: &[DecalDesc],
        size: (u32, u32),
    ) -> bool {
        let pass = &mut self.decals;
        pass.draws.clear();
        if decals.len() > MAX_DECALS && !pass.warned {
            pass.warned = true;
            log::warn!(
                "{} decals in one frame; only the first {MAX_DECALS} (in sort order) are drawn",
                decals.len()
            );
        }
        let mut order: Vec<usize> = (0..decals.len()).collect();
        order.sort_by_key(|&i| (decals[i].sort, i));
        let texture_ok = |h: Option<TextureHandle>| {
            h.filter(|h| self.textures.get(h.index, h.generation).is_some())
        };
        let mut uniforms: Vec<u8> = Vec::new();
        for i in order {
            if pass.draws.len() >= MAX_DECALS {
                break;
            }
            let d = &decals[i];
            let key = [
                d.texture,
                d.normal_texture,
                d.surface_texture,
                d.emission_texture,
            ]
            .map(texture_ok);
            let Some(u) = decal_uniform(d, key.map(|t| t.is_some())) else {
                continue;
            };
            let slot = pass.draws.len() as u32;
            uniforms.resize(slot as usize * pass.stride as usize, 0);
            uniforms.extend_from_slice(bytemuck::bytes_of(&u));
            pass.draws.push((key, slot));
        }
        if !uniforms.is_empty() {
            queue.write_buffer(&pass.uniforms, 0, &uniforms);
        }
        // Texture groups: create the missing ones, drop the unused ones.
        let used: Vec<_> = pass.draws.iter().map(|(k, _)| *k).collect();
        pass.groups.retain(|k, _| used.contains(k));
        for key in used {
            if pass.groups.contains_key(&key) {
                continue;
            }
            let view = |h: Option<TextureHandle>, fallback: &wgpu::TextureView| {
                h.and_then(|h| self.textures.get(h.index, h.generation))
                    .map_or_else(|| fallback.clone(), |t| t.view.clone())
            };
            let color = view(key[0], &self.white.view);
            let normal = view(key[1], &self.flat_normal.view);
            let surface = view(key[2], &self.white.view);
            let emission = view(key[3], &self.white.view);
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("decal bind group"),
                layout: &pass.decal_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &pass.uniforms,
                            offset: 0,
                            size: wgpu::BufferSize::new(size_of::<DecalUniform>() as u64),
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&color),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&normal),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&self.samplers.linear_clamp),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&surface),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(&emission),
                    },
                ],
            });
            pass.groups.insert(key, group);
        }
        pass.targets_group = match (&self.targets, pass.draws.is_empty()) {
            (Some(targets), false) => Some(crate::targets::bind_group(
                device,
                "decal targets bind group",
                &pass.targets_layout,
                &[
                    wgpu::BindingResource::TextureView(&targets.depth_view),
                    wgpu::BindingResource::TextureView(&targets.normal_view),
                ],
            )),
            _ => None,
        };
        let wanted = (!pass.draws.is_empty()).then_some(size);
        if let Some(size) = wanted
            && pass.buffer.as_ref().is_none_or(|b| b.size != size)
        {
            let texture = decal_texture(device, size, "decal buffer");
            let layer = |i: u32| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: i,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            };
            pass.buffer = Some(DecalBuffer {
                size,
                array_view: array_view(&texture),
                layers: [layer(0), layer(1), layer(2), layer(3)],
            });
        }
        let changed = pass.bound != wanted;
        pass.bound = wanted;
        changed
    }

    /// The decal pass (after the prepass, before the forward pass).
    pub(super) fn encode_decals(&self, encoder: &mut wgpu::CommandEncoder) {
        let pass_state = &self.decals;
        let (Some(buffer), Some(targets_group)) = (&pass_state.buffer, &pass_state.targets_group)
        else {
            return;
        };
        if pass_state.draws.is_empty() {
            return;
        }
        let clear = wgpu::Operations {
            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            store: wgpu::StoreOp::Store,
        };
        let attachment = |view| {
            Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: clear,
            })
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("decal pass"),
            color_attachments: &[
                attachment(&buffer.layers[0]),
                attachment(&buffer.layers[1]),
                attachment(&buffer.layers[2]),
                attachment(&buffer.layers[3]),
            ],
            depth_stencil_attachment: None,
            timestamp_writes: self.pass_timestamps(),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pass_state.pipeline);
        pass.set_bind_group(0, &self.view_group, &[0]);
        pass.set_bind_group(1, targets_group, &[]);
        for (key, slot) in &pass_state.draws {
            let Some(group) = pass_state.groups.get(key) else {
                continue;
            };
            let offset = u64::from(*slot) * pass_state.stride;
            pass.set_bind_group(2, group, &[offset as u32]);
            pass.draw(0..36, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Mat4, Quat, Vec3};

    fn desc(transform: Mat4) -> DecalDesc {
        DecalDesc {
            transform,
            ..DecalDesc::default()
        }
    }

    #[test]
    fn uniforms_reject_bad_transforms_and_unmirror() {
        assert!(decal_uniform(&desc(Mat4::IDENTITY), [false; 4]).is_some());
        assert!(
            decal_uniform(
                &desc(Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0))),
                [false; 4]
            )
            .is_none()
        );
        let mut nan = Mat4::IDENTITY;
        nan.w_axis.x = f32::NAN;
        assert!(decal_uniform(&desc(nan), [false; 4]).is_none());
        let mirrored = Mat4::from_scale_rotation_translation(
            Vec3::new(-2.0, 1.0, 1.0),
            Quat::IDENTITY,
            Vec3::ZERO,
        );
        let u = decal_uniform(&desc(mirrored), [true, false, false, true]).unwrap();
        let m = Mat4::from_cols_array_2d(&u.box_to_world);
        assert!(m.determinant() > 0.0, "unmirrored");
        assert_eq!(u.params[2], 1.0);
        assert_eq!((u.surface[3], u.emission[3]), (0.0, 1.0), "map flags");
    }

    #[test]
    fn values_are_sanitised() {
        let d = DecalDesc {
            color: Vec4::new(f32::NAN, 100.0, -1.0, 3.0),
            normal_strength: f32::INFINITY,
            angle_fade: 5.0,
            depth_fade: -1.0,
            ..DecalDesc::default()
        };
        let u = decal_uniform(&d, [false; 4]).unwrap();
        assert_eq!(u.color, [1.0, 64.0, 0.0, 1.0]);
        assert_eq!(u.params[0], 1.0);
        assert!(u.params[1] <= 0.99);
        assert_eq!(u.params2[0], 0.0);
        let d = DecalDesc {
            affect_surface: true,
            roughness: 7.0,
            metallic: f32::NAN,
            emission: Vec3::new(f32::INFINITY, -2.0, 5000.0),
            ..DecalDesc::default()
        };
        let u = decal_uniform(&d, [false; 4]).unwrap();
        assert_eq!(u.surface, [1.0, 0.0, 1.0, 0.0]);
        assert_eq!(u.emission, [0.0, 0.0, 1000.0, 0.0]);
    }
}
