//! Particle billboards on the GPU: lazily created pipelines, the per-frame instance upload
//! (validation, frustum culling, back-to-front sorting) and the instanced draws of the
//! particle pass.
//!
//! Particles get their own pass after the forward pass, after the opaque scene, the sky
//! and alpha-blended meshes, depth tested without writing depth. Soft particles (the fade
//! near intersecting geometry) sample a copy of the scene depth: with MSAA the pass draws
//! into the multisampled color and depth (so silhouettes in front of particles and hard
//! intersections stay anti-aliased) and the fade reads each pixel's farthest sample, which a
//! small fullscreen pass copies into a float image (`R32Float`, `R16Float` where that is not
//! renderable) right before the particle pass
//! ([`crate::targets::ParticleDepth`]). The pass never samples the depth attachment it
//! tests against: wgpu stores read-only depth attachments, which Vulkan's synchronisation
//! validation reports as a hazard against the sampled reads.
//! Bright additive particles feed bloom and eye adaptation like emissive surfaces. The
//! shader module is
//! `common.wgsl + mesh.wgsl + particles.wgsl`, which lets particles reuse the view uniforms
//! (group 0) and the lights, shadows, sky irradiance and fog of the lighting group (group 2,
//! for optionally lit particles) instead of duplicating them; only the particle texture and
//! sampler (group 1) and the scene depth (group 3) are particle specific. Pipelines (one
//! per blend mode and MSAA sample count) and the module are created the first time a frame
//! draws particles, so
//! scenes without particles never pay for them. All per-frame storage is reused, so a
//! steady particle count does not allocate.
//!
//! Trails and ribbons (`super::trails`) are part of the same pass and module: their draws
//! are interleaved with the billboard draws back to front by their batch centres, so a
//! trail behind a smoke puff is covered by it and one in front is not.

use std::collections::HashMap;

use glam::Vec3;

use super::gpu_particles::GpuParticleRenderer;
use super::trails::{GpuTrailVertex, TRAIL_ATTRIBUTES, TrailInput, TrailRenderer, ViewInfo};
use super::{GrowBuffer, Renderer};
use crate::context::GpuContext;
use crate::frame::{FrameDesc, TextureHandle};
use crate::gpu_util::{self, DEPTH_FORMAT, HDR_FORMAT, float_texture, sampler_entry, src};
use crate::math::Frustum;
use crate::mesh::Aabb;
use crate::particles::{
    MAX_PARTICLE_INSTANCES, ParticleBatch, ParticleBlendMode, ParticleInstance, flipbook_rect,
    is_drawable, sort_back_to_front,
};
use crate::targets::ParticleDepth;

/// Cached texture bind groups before the cache starts over.
const MAX_TEXTURE_GROUPS: usize = 256;
/// Largest color component written into an instance (half-float range).
const MAX_COLOR: f32 = 60000.0;
/// Largest billboard size accepted (world units).
const MAX_SIZE: f32 = 1.0e6;

/// One particle as the vertex shader reads it (instance step rate).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct GpuParticle {
    /// xyz position, w size.
    pos_size: [f32; 4],
    color: [f32; 4],
    /// Flipbook frame rectangle: offset, scale.
    uv_rect: [f32; 4],
    /// x rotation, y textured flag, z soft fade distance, w lit amount.
    misc: [f32; 4],
}

const PARTICLE_ATTRIBUTES: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
    0 => Float32x4,
    1 => Float32x4,
    2 => Float32x4,
    3 => Float32x4
];

/// One instanced draw: a batch's surviving particles in the instance buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ParticleDraw {
    blend: ParticleBlendMode,
    /// Valid texture handle, or `None` for the soft dot (white texture bound).
    texture: Option<TextureHandle>,
    first: u32,
    count: u32,
    /// Depth of the batch centre along the view direction (sort key).
    depth: f32,
}

/// Scene depth access of the particle pipelines: the float copy of
/// [`crate::targets::ParticleDepth`].
const SCENE_DEPTH: &str = "
@group(3) @binding(1) var t_scene_depth: texture_2d<f32>;
fn scene_depth(px: vec2<i32>) -> f32 {
    return textureLoad(t_scene_depth, px, 0).r;
}
";

/// Fragment shader of the depth copy (after `fullscreen.wgsl` and a source prelude).
const DEPTH_COPY: &str = "
@fragment
fn fs_particle_depth(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(source_depth(vec2<i32>(position.xy)), 0.0, 0.0, 1.0);
}
";

/// Depth copy source without MSAA.
const DEPTH_SOURCE_SINGLE: &str = "
@group(0) @binding(1) var t_source_depth: texture_2d<f32>;
fn source_depth(px: vec2<i32>) -> f32 {
    return textureLoad(t_source_depth, px, 0).r;
}
";

/// Depth copy source with MSAA: the farthest sample of the pixel (reversed Z: the smallest
/// value). The hardware depth test already hides the particle per sample behind a
/// silhouette, so the soft fade must not also fade it out over the whole edge pixel because
/// the nearest sample is the occluder.
const DEPTH_SOURCE_MSAA: &str = "
// Samples per pixel (GLSL ES has no textureNumSamples).
override DEPTH_SAMPLES: i32 = 4;
@group(0) @binding(1) var t_source_depth: texture_multisampled_2d<f32>;
fn source_depth(px: vec2<i32>) -> f32 {
    var d = textureLoad(t_source_depth, px, 0).r;
    for (var s = 1; s < DEPTH_SAMPLES; s++) {
        d = min(d, textureLoad(t_source_depth, px, s).r);
    }
    return d;
}
";

/// What a particle-pass pipeline draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DrawKind {
    /// Instanced camera-facing billboards.
    Billboard,
    /// Indexed trail strips.
    Trail,
    /// Billboards read from a GPU particle pool (no vertex buffer).
    Gpu,
}

/// GPU state and reusable storage of the particle pass.
#[derive(Debug)]
pub(super) struct ParticleRenderer {
    texture_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Group 3 of the particle pipelines: the scene depth copy.
    scene_layout: wgpu::BindGroupLayout,
    /// The particle shader module and pipeline layout.
    module: Option<wgpu::ShaderModule>,
    layout: Option<wgpu::PipelineLayout>,
    /// Pipeline layout of the GPU pools' billboards (their pool in group 1).
    gpu_layout: Option<wgpu::PipelineLayout>,
    /// GPU-simulated pools (see [`super::gpu_particles`]).
    pub(super) pools: GpuParticleRenderer,
    /// This frame's draws of all three kinds, back to front: (kind, index in its list).
    sequence: Vec<(DrawKind, usize)>,
    /// Depth copy pipelines, single-sample source (`false`) and MSAA source (`true`).
    /// Depth copy pipelines by the scene's sample count.
    depth_copies: HashMap<u32, wgpu::RenderPipeline>,
    pipelines: HashMap<(DrawKind, ParticleBlendMode, u32), wgpu::RenderPipeline>,
    /// Trails and ribbons of this frame.
    trails: TrailRenderer,
    groups: HashMap<Option<TextureHandle>, wgpu::BindGroup>,
    buffer: GrowBuffer,
    gpu: Vec<GpuParticle>,
    order: Vec<(f32, u32)>,
    draws: Vec<ParticleDraw>,
    /// MSAA sample count of this frame's draws (selects the pipelines).
    samples: u32,
    warned_budget: bool,
}

impl ParticleRenderer {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let fs = wgpu::ShaderStages::FRAGMENT;
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("particle texture layout"),
            entries: &[
                float_texture(7, fs, true),
                sampler_entry(8, fs, wgpu::SamplerBindingType::Filtering),
            ],
        });
        // Clamped so sampling at the sheet's outer edges does not wrap around to the
        // opposite side; the shader keeps the filter inside each flipbook frame (inner
        // frame boundaries).
        let sampler = gpu_util::linear_sampler(
            device,
            "particle sampler",
            wgpu::AddressMode::ClampToEdge,
            true,
        );
        Self {
            texture_layout,
            sampler,
            scene_layout: device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("particle scene depth layout"),
                entries: &[float_texture(1, fs, false)],
            }),
            module: None,
            layout: None,
            gpu_layout: None,
            pools: GpuParticleRenderer::new(device),
            sequence: Vec::new(),
            depth_copies: HashMap::new(),
            pipelines: HashMap::new(),
            samples: 1,
            groups: HashMap::new(),
            buffer: GrowBuffer::new(
                device,
                "particle instances",
                wgpu::BufferUsages::VERTEX,
                64 * size_of::<GpuParticle>() as u64,
            ),
            gpu: Vec::new(),
            order: Vec::new(),
            draws: Vec::new(),
            warned_budget: false,
            trails: TrailRenderer::new(device),
        }
    }

    /// Merges this frame's billboard, trail and GPU pool draws (each list already back to
    /// front) into one back-to-front sequence; billboards win ties, then trails.
    fn order_draws(&mut self) {
        self.sequence.clear();
        let (mut i, mut j, mut k) = (0, 0, 0);
        let (b, t, g) = (&self.draws, &self.trails.draws, &self.pools.draws);
        loop {
            let heads = [
                b.get(i).map(|d| d.depth),
                t.get(j).map(|d| d.depth),
                g.get(k).map(|d| d.depth),
            ];
            // The farthest head (first on ties).
            let mut pick: Option<(usize, f32)> = None;
            for (n, d) in heads.iter().enumerate() {
                if let Some(d) = d
                    && pick.is_none_or(|(_, best)| *d > best)
                {
                    pick = Some((n, *d));
                }
            }
            match pick {
                Some((0, _)) => {
                    self.sequence.push((DrawKind::Billboard, i));
                    i += 1;
                }
                Some((1, _)) => {
                    self.sequence.push((DrawKind::Trail, j));
                    j += 1;
                }
                Some(_) => {
                    self.sequence.push((DrawKind::Gpu, k));
                    k += 1;
                }
                None => break,
            }
        }
    }

    /// Forgets the bind groups of a destroyed texture.
    pub(super) fn forget_texture(&mut self, texture: TextureHandle) {
        self.groups.remove(&Some(texture));
        self.trails.forget_texture(texture);
        self.pools.forget_texture(texture);
    }

    /// Fills this frame's instances and draws (see [`build_into`]).
    fn build(
        &mut self,
        particles: &[ParticleInstance],
        batches: &[ParticleBatch],
        camera: (Vec3, Vec3),
        frustum: &Frustum,
        valid_texture: &dyn Fn(TextureHandle) -> bool,
    ) {
        build_into(
            &mut BuildTargets {
                gpu: &mut self.gpu,
                order: &mut self.order,
                draws: &mut self.draws,
                warned_budget: &mut self.warned_budget,
            },
            particles,
            batches,
            camera,
            frustum,
            valid_texture,
        );
    }

    /// Creates the depth copy pipeline reading the scene depth through `source_layout`
    /// (multisampled when `samples > 1`).
    fn ensure_depth_copy(
        &mut self,
        device: &wgpu::Device,
        source_layout: &wgpu::BindGroupLayout,
        samples: u32,
        format: wgpu::TextureFormat,
    ) {
        let msaa = samples > 1;
        let constants = [("DEPTH_SAMPLES", f64::from(samples))];
        self.depth_copies.entry(samples).or_insert_with(|| {
            let module = gpu_util::shader(
                device,
                "particle depth copy",
                &[
                    src::FULLSCREEN,
                    if msaa {
                        DEPTH_SOURCE_MSAA
                    } else {
                        DEPTH_SOURCE_SINGLE
                    },
                    DEPTH_COPY,
                ],
            );
            gpu_util::fullscreen_pipeline(
                device,
                &gpu_util::FullscreenPipeline {
                    label: "particle depth copy pipeline",
                    layout: &gpu_util::layout(device, "particle depth copy pl", &[source_layout]),
                    module: &module,
                    fragment: "fs_particle_depth",
                    format,
                    blend: None,
                    depth: None,
                    samples: 1,
                    constants: &constants[..usize::from(msaa)],
                },
            )
        });
    }

    /// The depth copy pipeline for a scene depth with `samples` per pixel.
    pub(super) fn depth_copy(&self, samples: u32) -> Option<&wgpu::RenderPipeline> {
        self.depth_copies.get(&samples)
    }

    /// Creates the shader module, layout and the pipeline of `kind` and `blend` at
    /// `samples`. `groups` are the view and lighting layouts.
    fn ensure_pipeline(
        &mut self,
        device: &wgpu::Device,
        groups: [&wgpu::BindGroupLayout; 2],
        kind: DrawKind,
        blend: ParticleBlendMode,
        samples: u32,
    ) {
        if self.pipelines.contains_key(&(kind, blend, samples)) {
            return;
        }
        let module = self.module.get_or_insert_with(|| {
            gpu_util::shader(
                device,
                "particle shader",
                &[
                    // The mesh module brings the lighting functions of lit particles.
                    &crate::custom_shader::builtin_mesh_source(),
                    SCENE_DEPTH,
                    src::PARTICLES,
                    src::TRAILS,
                    src::GPU_PARTICLE_TYPES,
                    src::GPU_PARTICLES,
                ],
            )
        });
        let layout = if kind == DrawKind::Gpu {
            self.gpu_layout.get_or_insert_with(|| {
                gpu_util::layout(
                    device,
                    "gpu particle pl",
                    &[
                        groups[0],
                        &self.pools.draw_layout,
                        groups[1],
                        &self.scene_layout,
                    ],
                )
            })
        } else {
            self.layout.get_or_insert_with(|| {
                gpu_util::layout(
                    device,
                    "particle pl",
                    &[
                        groups[0],
                        &self.texture_layout,
                        groups[1],
                        &self.scene_layout,
                    ],
                )
            })
        };
        let (entry, blend_state) = match blend {
            ParticleBlendMode::Alpha => (
                match kind {
                    DrawKind::Billboard | DrawKind::Gpu => "fs_particle_alpha",
                    DrawKind::Trail => "fs_trail_alpha",
                },
                wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            ),
            ParticleBlendMode::Additive => (
                match kind {
                    DrawKind::Billboard | DrawKind::Gpu => "fs_particle_add",
                    DrawKind::Trail => "fs_trail_add",
                },
                wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::One,
                        dst_factor: wgpu::BlendFactor::One,
                        operation: wgpu::BlendOperation::Add,
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: wgpu::BlendFactor::Zero,
                        dst_factor: wgpu::BlendFactor::One,
                        operation: wgpu::BlendOperation::Add,
                    },
                },
            ),
        };
        let billboard = [Some(wgpu::VertexBufferLayout {
            array_stride: size_of::<GpuParticle>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &PARTICLE_ATTRIBUTES,
        })];
        let trail = [Some(wgpu::VertexBufferLayout {
            array_stride: size_of::<GpuTrailVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &TRAIL_ATTRIBUTES,
        })];
        let (vertex_entry, buffers): (&str, &[Option<wgpu::VertexBufferLayout<'_>>]) = match kind {
            DrawKind::Billboard => ("vs_particle", &billboard),
            DrawKind::Trail => ("vs_trail", &trail),
            DrawKind::Gpu => ("vs_gpu_particle", &[]),
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(match kind {
                DrawKind::Billboard => "particle pipeline",
                DrawKind::Trail => "trail pipeline",
                DrawKind::Gpu => "gpu particle pipeline",
            }),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some(vertex_entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers,
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: samples.max(1),
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: HDR_FORMAT,
                    blend: Some(blend_state),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.insert((kind, blend, samples), pipeline);
    }
}

/// The reusable storage [`build_into`] fills.
struct BuildTargets<'a> {
    gpu: &'a mut Vec<GpuParticle>,
    order: &'a mut Vec<(f32, u32)>,
    draws: &'a mut Vec<ParticleDraw>,
    warned_budget: &'a mut bool,
}

/// Fills the instance list and the draws of this frame from the frame's batches: invalid
/// particles are dropped, batches outside the frustum skipped, alpha batches sorted per
/// particle, and the draws ordered back to front by their batch centre.
fn build_into(
    t: &mut BuildTargets<'_>,
    particles: &[ParticleInstance],
    batches: &[ParticleBatch],
    camera: (Vec3, Vec3),
    frustum: &Frustum,
    valid_texture: &dyn Fn(TextureHandle) -> bool,
) {
    let (eye, forward) = camera;
    t.gpu.clear();
    t.draws.clear();
    for batch in batches {
        let instances = batch.instances(particles);
        let mut bounds: Option<Aabb> = None;
        for p in instances.iter().filter(|p| is_drawable(p)) {
            let r = Vec3::splat(p.size.min(MAX_SIZE) * std::f32::consts::FRAC_1_SQRT_2);
            let (min, max) = (p.position - r, p.position + r);
            bounds = Some(match bounds {
                Some(b) => Aabb {
                    min: b.min.min(min),
                    max: b.max.max(max),
                },
                None => Aabb { min, max },
            });
        }
        let Some(bounds) = bounds else { continue };
        if !frustum.intersects_aabb(&bounds) {
            continue;
        }
        let remaining = MAX_PARTICLE_INSTANCES.saturating_sub(t.gpu.len());
        if remaining == 0 {
            if !*t.warned_budget {
                *t.warned_budget = true;
                log::warn!(
                    "more than {MAX_PARTICLE_INSTANCES} particles in one frame; the rest are not drawn"
                );
            }
            break;
        }
        let texture = batch.texture.filter(|t| valid_texture(*t));
        let (columns, rows) = batch.grid();
        let textured = if texture.is_some() { 1.0 } else { 0.0 };
        let (soft, lit) = batch.shading();
        let first = t.gpu.len();
        let gpu = &mut *t.gpu;
        let mut push = |p: &ParticleInstance| {
            let c = p
                .color
                .clamp(glam::Vec4::ZERO, glam::Vec4::splat(MAX_COLOR));
            let rotation = if p.rotation.is_finite() {
                p.rotation
            } else {
                0.0
            };
            gpu.push(GpuParticle {
                pos_size: [
                    p.position.x,
                    p.position.y,
                    p.position.z,
                    p.size.min(MAX_SIZE),
                ],
                color: c.to_array(),
                uv_rect: flipbook_rect(p.frame, columns, rows),
                misc: [rotation, textured, soft, lit],
            });
        };
        match batch.blend {
            ParticleBlendMode::Alpha => {
                t.order.clear();
                t.order.extend(
                    instances
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| is_drawable(p))
                        .map(|(i, p)| ((p.position - eye).dot(forward), i as u32)),
                );
                sort_back_to_front(t.order);
                for &(_, i) in t.order.iter().take(remaining) {
                    push(&instances[i as usize]);
                }
            }
            ParticleBlendMode::Additive => {
                for p in instances.iter().filter(|p| is_drawable(p)).take(remaining) {
                    push(p);
                }
            }
        }
        let centre = (bounds.min + bounds.max) * 0.5;
        t.draws.push(ParticleDraw {
            blend: batch.blend,
            texture,
            first: first as u32,
            count: (t.gpu.len() - first) as u32,
            depth: (centre - eye).dot(forward),
        });
    }
    // Back to front; equal depths keep submission order (`first` grows with it). Unstable
    // sorting with that tiebreak gives the same order without a scratch allocation.
    t.draws
        .sort_unstable_by(|a, b| b.depth.total_cmp(&a.depth).then(a.first.cmp(&b.first)));
}

impl Renderer {
    /// CPU side of the particle pass: builds and uploads this frame's instances and makes
    /// sure the pipelines and texture bind groups the draws need exist. `enabled` is false
    /// for debug views that show raw data, which draw no particles.
    pub(super) fn prepare_particles(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        camera: (Vec3, Vec3),
        frustum: &Frustum,
        samples: u32,
        enabled: bool,
    ) {
        self.particles.gpu.clear();
        self.particles.draws.clear();
        self.particles.trails.clear();
        self.particles.sequence.clear();
        // GPU pools are simulated even when particles are not drawn (data views), so the
        // effect has moved on when they are shown again.
        {
            let textures = &self.textures;
            let white = &self.white;
            let view_of = |h: Option<TextureHandle>| {
                h.and_then(|h| textures.get(h.index, h.generation))
                    .map_or_else(|| white.view.clone(), |t| t.view.clone())
            };
            let (eye, forward) = camera;
            let depth_of = |c: Vec3| (c - eye).dot(forward);
            let p = &mut self.particles;
            p.pools.prepare(
                &ctx.device,
                &ctx.queue,
                frame.gpu_particles,
                frame.gpu_particle_spawns,
                &depth_of,
                &view_of,
                &p.sampler,
            );
            if !enabled {
                p.pools.draws.clear();
            }
        }
        if !enabled {
            return;
        }
        let textures = &self.textures;
        let valid = |t: TextureHandle| textures.get(t.index, t.generation).is_some();
        if !frame.particle_batches.is_empty() {
            self.particles.build(
                frame.particles,
                frame.particle_batches,
                camera,
                frustum,
                &valid,
            );
        }
        if !frame.trail_batches.is_empty() {
            self.particles.trails.build(
                TrailInput {
                    batches: frame.trail_batches,
                    strips: frame.trail_strips,
                    points: frame.trail_points,
                },
                &ViewInfo {
                    eye: camera.0,
                    forward: camera.1,
                    perspective: frame.camera.ortho_half_height.is_none(),
                    frustum,
                },
                &valid,
            );
        }
        if self.particles.draws.is_empty()
            && self.particles.trails.draws.is_empty()
            && self.particles.pools.draws.is_empty()
        {
            return;
        }
        self.particles.order_draws();
        self.particles.samples = samples;
        let device = &ctx.device;
        let layouts = [&self.pipelines.view_layout, &self.pipelines.lighting_layout];
        let msaa = samples > 1;
        let depth_format = ParticleDepth::format(&ctx.adapter);
        self.particles.ensure_depth_copy(
            device,
            if msaa {
                &self.pipelines.particle_depth_ms_layout
            } else {
                &self.pipelines.particle_depth_layout
            },
            samples,
            depth_format,
        );
        if let Some(targets) = self.targets.as_mut()
            && targets.particle_depth.is_none()
        {
            targets.particle_depth = Some(ParticleDepth::new(
                device,
                &self.particles.scene_layout,
                (targets.width, targets.height),
                depth_format,
            ));
        }
        for blend in [ParticleBlendMode::Additive, ParticleBlendMode::Alpha] {
            if self.particles.draws.iter().any(|d| d.blend == blend) {
                self.particles.ensure_pipeline(
                    device,
                    layouts,
                    DrawKind::Billboard,
                    blend,
                    samples,
                );
            }
            if self.particles.trails.draws.iter().any(|d| d.blend == blend) {
                self.particles
                    .ensure_pipeline(device, layouts, DrawKind::Trail, blend, samples);
            }
            if self.particles.pools.draws.iter().any(|d| d.blend == blend) {
                self.particles
                    .ensure_pipeline(device, layouts, DrawKind::Gpu, blend, samples);
            }
        }
        if self.particles.groups.len() > MAX_TEXTURE_GROUPS {
            self.particles.groups.clear();
        }
        if self.particles.trails.groups.len() > MAX_TEXTURE_GROUPS {
            self.particles.trails.groups.clear();
        }
        for i in 0..self.particles.trails.draws.len() {
            let key = self.particles.trails.draws[i].texture;
            if self.particles.trails.groups.contains_key(&key) {
                continue;
            }
            let view = self.texture_view(key, &self.white);
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("trail texture group"),
                layout: &self.particles.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::Sampler(&self.particles.trails.sampler),
                    },
                ],
            });
            self.particles.trails.groups.insert(key, group);
        }
        let trails = &mut self.particles.trails;
        if !trails.draws.is_empty() {
            let vertices: &[u8] = bytemuck::cast_slice(&trails.gpu);
            trails.vertices.ensure(device, vertices.len() as u64);
            ctx.queue.write_buffer(&trails.vertices.buffer, 0, vertices);
            let indices: &[u8] = bytemuck::cast_slice(&trails.index_data);
            trails.indices.ensure(device, indices.len() as u64);
            ctx.queue.write_buffer(&trails.indices.buffer, 0, indices);
        }
        for i in 0..self.particles.draws.len() {
            let key = self.particles.draws[i].texture;
            if self.particles.groups.contains_key(&key) {
                continue;
            }
            let view = self.texture_view(key, &self.white);
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("particle texture group"),
                layout: &self.particles.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::Sampler(&self.particles.sampler),
                    },
                ],
            });
            self.particles.groups.insert(key, group);
        }
        if !self.particles.gpu.is_empty() {
            let bytes: &[u8] = bytemuck::cast_slice(&self.particles.gpu);
            self.particles.buffer.ensure(device, bytes.len() as u64);
            ctx.queue
                .write_buffer(&self.particles.buffer.buffer, 0, bytes);
        }
    }

    /// Whether the last prepared frame has particles or trails to draw.
    pub(super) fn has_particle_draws(&self) -> bool {
        !self.particles.sequence.is_empty()
    }

    /// Records the simulation of this frame's GPU particle pools (before the forward pass).
    pub(super) fn encode_gpu_particles(&self, encoder: &mut wgpu::CommandEncoder) {
        self.particles.pools.encode(encoder);
    }

    /// Records the particle, trail and GPU pool draws, back to front by batch (groups 0, 2
    /// and 3 must be bound).
    pub(super) fn draw_particles(&self, pass: &mut wgpu::RenderPass<'_>) {
        let p = &self.particles;
        let t = &p.trails;
        // Which buffers are bound: none yet, billboards or trails (GPU pools use none).
        let mut bound: Option<DrawKind> = None;
        for &(kind, i) in &p.sequence {
            match kind {
                DrawKind::Billboard => {
                    let d = p.draws[i];
                    let (Some(pipeline), Some(group)) = (
                        p.pipelines.get(&(DrawKind::Billboard, d.blend, p.samples)),
                        p.groups.get(&d.texture),
                    ) else {
                        continue;
                    };
                    if bound != Some(DrawKind::Billboard) {
                        pass.set_vertex_buffer(0, p.buffer.buffer.slice(..));
                        bound = Some(DrawKind::Billboard);
                    }
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(1, group, &[]);
                    pass.draw(0..6, d.first..d.first + d.count);
                }
                DrawKind::Trail => {
                    let d = t.draws[i];
                    let (Some(pipeline), Some(group)) = (
                        p.pipelines.get(&(DrawKind::Trail, d.blend, p.samples)),
                        t.groups.get(&d.texture),
                    ) else {
                        continue;
                    };
                    if bound != Some(DrawKind::Trail) {
                        pass.set_vertex_buffer(0, t.vertices.buffer.slice(..));
                        pass.set_index_buffer(
                            t.indices.buffer.slice(..),
                            wgpu::IndexFormat::Uint32,
                        );
                        bound = Some(DrawKind::Trail);
                    }
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(1, group, &[]);
                    pass.draw_indexed(d.first_index..d.first_index + d.index_count, 0, 0..1);
                }
                DrawKind::Gpu => {
                    let d = p.pools.draws[i];
                    let (Some(pipeline), Some(group)) = (
                        p.pipelines.get(&(DrawKind::Gpu, d.blend, p.samples)),
                        p.pools.draw_group(d.pool),
                    ) else {
                        continue;
                    };
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(1, group, &[]);
                    pass.draw(0..6, 0..d.count);
                }
            }
        }
    }

    /// Trail strip vertices drawn by the last frame (two per trail point).
    #[must_use]
    pub fn drawn_trail_vertex_count(&self) -> usize {
        self.particles.trails.gpu.len()
    }

    /// Particles drawn by the last frame (after culling and the instance budget).
    #[must_use]
    pub fn drawn_particle_count(&self) -> usize {
        self.particles.gpu.len()
    }

    /// GPU particle pool slots drawn by the last frame (live particles and free slots
    /// below each pool's active count).
    #[must_use]
    pub fn drawn_gpu_particle_slots(&self) -> usize {
        self.particles.pools.drawn_slots()
    }

    /// GPU particle pools the renderer holds (freed a while after the frames stop
    /// sending them).
    #[must_use]
    pub fn gpu_particle_pool_count(&self) -> usize {
        self.particles.pools.pool_count()
    }
}

#[cfg(test)]
mod tests {
    use glam::Vec4;

    use super::*;

    /// The particle pipelines share the forward shader's view and lighting groups (0 and
    /// 2) and add their own texture (group 1) and the scene depth (group 3); the mesh
    /// material textures in the shared source are in a group they do not bind. Pinned
    /// like the forward count (see `gpu_util::FORWARD_SAMPLED_TEXTURES`): a texture
    /// added to the lighting group counts here too.
    #[test]
    fn particle_shaders_fit_the_sampled_texture_limit() {
        let lit = crate::custom_shader::builtin_mesh_source();
        let forward_material = gpu_util::sampled_textures(&lit, &[1]);
        let shared = gpu_util::sampled_textures(&lit, &[0, 2]);
        assert_eq!(
            shared + forward_material,
            gpu_util::FORWARD_SAMPLED_TEXTURES
        );
        let own = gpu_util::sampled_textures(
            &format!("{SCENE_DEPTH}\n{}\n{}", src::PARTICLES, src::TRAILS),
            &[1, 3],
        );
        assert_eq!(own, 2, "the particle texture and the scene depth copy");
        let total = shared + own;
        assert_eq!(
            total,
            gpu_util::FORWARD_SAMPLED_TEXTURES - forward_material + 2
        );
        assert!(total <= gpu_util::MAX_SAMPLED_TEXTURES, "{total}");
    }

    fn frustum() -> Frustum {
        let camera = crate::frame::CameraDesc::look_at(
            Vec3::new(0.0, 0.0, 10.0),
            Vec3::ZERO,
            1.0,
            0.1,
            100.0,
        );
        Frustum::from_view_proj(&(camera.projection(1.0) * camera.view))
    }

    fn at(z: f32) -> ParticleInstance {
        ParticleInstance {
            position: Vec3::new(0.0, 0.0, z),
            size: 0.5,
            ..ParticleInstance::default()
        }
    }

    fn build(
        particles: &[ParticleInstance],
        batches: &[ParticleBatch],
    ) -> (Vec<GpuParticle>, Vec<ParticleDraw>) {
        let (mut gpu, mut order, mut draws, mut warned) =
            (Vec::new(), Vec::new(), Vec::new(), false);
        build_into(
            &mut BuildTargets {
                gpu: &mut gpu,
                order: &mut order,
                draws: &mut draws,
                warned_budget: &mut warned,
            },
            particles,
            batches,
            (Vec3::new(0.0, 0.0, 10.0), Vec3::NEG_Z),
            &frustum(),
            &|_| true,
        );
        (gpu, draws)
    }

    #[test]
    fn alpha_batches_sort_back_to_front() {
        let particles = [at(0.0), at(-5.0), at(3.0)];
        let batch = ParticleBatch {
            blend: ParticleBlendMode::Alpha,
            count: 3,
            ..ParticleBatch::default()
        };
        let (gpu, draws) = build(&particles, &[batch]);
        let z: Vec<f32> = gpu.iter().map(|g| g.pos_size[2]).collect();
        assert_eq!(z, vec![-5.0, 0.0, 3.0], "farthest first");
        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].count, 3);
        assert_eq!(gpu[0].misc[1], 0.0, "no texture: soft dot");
        assert_eq!(gpu[0].misc[2..], [0.0, 0.0], "hard and unlit by default");
        let soft = ParticleBatch {
            soft_distance: 0.75,
            lit: f32::NAN,
            ..batch
        };
        let (gpu, _) = build(&particles, &[soft]);
        assert_eq!(gpu[0].misc[2..], [0.75, 0.0]);
    }

    #[test]
    fn additive_batches_keep_order_and_batches_sort_by_centre() {
        let particles = [at(5.0), at(4.0), at(-20.0), at(-21.0)];
        let near = ParticleBatch {
            count: 2,
            ..ParticleBatch::default()
        };
        let far = ParticleBatch {
            first: 2,
            count: 2,
            blend: ParticleBlendMode::Alpha,
            ..ParticleBatch::default()
        };
        let (gpu, draws) = build(&particles, &[near, far]);
        assert_eq!(draws.len(), 2);
        assert_eq!(
            draws[0].blend,
            ParticleBlendMode::Alpha,
            "the far batch first"
        );
        let near_draw = draws[1];
        let z: Vec<f32> = gpu[near_draw.first as usize..][..2]
            .iter()
            .map(|g| g.pos_size[2])
            .collect();
        assert_eq!(z, vec![5.0, 4.0], "additive particles keep their order");
    }

    #[test]
    fn invalid_and_culled_particles_are_dropped() {
        let mut bad = at(0.0);
        bad.position.x = f32::NAN;
        let mut huge = at(0.0);
        huge.color = Vec4::new(1e9, 0.5, -3.0, 2.0);
        huge.rotation = f32::INFINITY;
        huge.frame = 5;
        let behind = at(50.0);
        let particles = [bad, huge, behind];
        let batches = [
            ParticleBatch {
                count: 2,
                flipbook: (2, 2),
                ..ParticleBatch::default()
            },
            ParticleBatch {
                first: 2,
                count: 1,
                ..ParticleBatch::default()
            },
            ParticleBatch {
                first: 99,
                count: 5,
                ..ParticleBatch::default()
            },
        ];
        let (gpu, draws) = build(&particles, &batches);
        assert_eq!(draws.len(), 1, "the batch behind the camera is culled");
        assert_eq!(gpu.len(), 1);
        assert_eq!(gpu[0].color, [MAX_COLOR, 0.5, 0.0, 2.0]);
        assert_eq!(gpu[0].misc[0], 0.0);
        assert_eq!(
            gpu[0].uv_rect,
            [0.5, 0.0, 0.5, 0.5],
            "frame 5 wraps to frame 1"
        );
    }
}
