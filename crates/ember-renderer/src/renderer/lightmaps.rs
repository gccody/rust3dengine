//! GPU side of baked lightmaps ([`crate::lightmap`]).
//!
//! A bake uploads as two storage buffers and one mesh per lightmapped object:
//!
//! * **Texels.** Every page's texels, two words each (RGB9E5 irradiance, RGBA8 direction),
//!   bound in the lighting group. Storage rather than a texture array because the forward
//!   pass already uses all sixteen sampled textures WebGPU allows the fragment stage; the
//!   shader filters bilinearly by hand (`sample_lightmap` in `mesh.wgsl`).
//! * **UVs.** Every lightmapped mesh's lightmap UVs back to back, bound in the view group
//!   (the vertex stage reads them by vertex index; `lightmap_uv` in `mesh.wgsl`), so meshes
//!   without a lightmap pay nothing per vertex.
//! * **Meshes.** A lightmapped object is drawn from its own copy of its mesh, split along
//!   chart seams so each vertex has one lightmap UV ([`crate::lightmap::LightmapMesh`]).
//!
//! Replacing the lightmaps rebuilds the bind groups that hold the buffers (the view groups
//! lazily, by [`LightmapResources::generation`]).

use glam::Vec3;
use wgpu::util::DeviceExt;

use super::Renderer;
use super::passes::{finite_or, sanitized_color};
use crate::context::GpuContext;
use crate::error::RenderError;
use crate::frame::{DrawLightmap, MeshHandle};
use crate::lightmap::{LightmapData, SkyMap};
use crate::settings::RenderSettings;
use crate::uniforms::MAX_HALF;

/// Size of the sky map a bake traces against ([`Renderer::lightmap_sky`]).
pub(crate) const LIGHTMAP_SKY_SIZE: (u32, u32) = (128, 64);
/// Roughness of the prefiltered environment mip the sky map is read from: smooth enough
/// that few rays find the sky's light, sharp enough to keep its gradient.
const SKY_ROUGHNESS: f32 = 0.25;

/// Samples the prefiltered environment cube into an equirectangular map in world
/// directions (`SkyMap::direction`), with the environment's rotation applied.
const SKY_SHADER: &str = r#"
@group(0) @binding(0) var t_env: texture_cube<f32>;
@group(0) @binding(1) var s_env: sampler;
@group(0) @binding(2) var<storage, read_write> texels: array<vec4<f32>>;
// x width, y height, z mip, w unused; rotation cos, sin.
@group(0) @binding(3) var<uniform> params: array<vec4<f32>, 2>;

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let w = u32(params[0].x);
    let h = u32(params[0].y);
    if id.x >= w || id.y >= h {
        return;
    }
    let uv = (vec2<f32>(id.xy) + vec2<f32>(0.5)) / vec2<f32>(f32(w), f32(h));
    let phi = (uv.x - 0.5) * 6.28318530718;
    let theta = uv.y * 3.14159265359;
    let d = vec3<f32>(sin(theta) * sin(phi), cos(theta), -sin(theta) * cos(phi));
    let c = params[1].x;
    let s = params[1].y;
    let e = vec3<f32>(c * d.x - s * d.z, d.y, s * d.x + c * d.z);
    texels[id.y * w + id.x] = textureSampleLevel(t_env, s_env, e, params[0].z);
}
"#;

/// Binding of the lightmap texels in the lighting group.
pub(crate) const LIGHTMAP_BINDING: u32 = 25;

/// The uploaded lightmaps (placeholders when none).
#[derive(Debug)]
pub(crate) struct LightmapResources {
    /// Texel pairs of every page.
    pub texels: wgpu::Buffer,
    /// Lightmap UVs of every lightmapped mesh.
    pub uvs: wgpu::Buffer,
    /// The meshes created for the lightmapped objects (destroyed on replacement).
    meshes: Vec<MeshHandle>,
    /// Bumped by every [`Renderer::set_lightmaps`].
    pub generation: u64,
    /// Bytes of the two buffers.
    bytes: u64,
}

impl LightmapResources {
    /// Placeholder buffers (no lightmaps).
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let placeholder = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: 16,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        };
        Self {
            texels: placeholder("lightmap texels (none)"),
            uvs: placeholder("lightmap uvs (none)"),
            meshes: Vec::new(),
            generation: 0,
            bytes: 0,
        }
    }
}

/// One lightmapped object as uploaded by [`Renderer::set_lightmaps`] (in the order of
/// [`LightmapData::meshes`]): draw [`Self::mesh`] with [`Self::lightmap`] in place of the
/// object's own mesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LightmapDraw {
    /// The object's mesh, split along its lightmap charts.
    pub mesh: MeshHandle,
    /// Where its lightmap is ([`crate::DrawItem::lightmap`]).
    pub lightmap: DrawLightmap,
}

impl Renderer {
    /// Replaces the scene's lightmaps with `data` (`None` removes them). Returns, per mesh
    /// of `data`, the mesh to draw and its [`DrawLightmap`]; the meshes of the previous
    /// lightmaps are destroyed.
    ///
    /// # Errors
    /// Invalid data, or buffers larger than the device allows. The previous lightmaps are
    /// removed either way.
    pub fn set_lightmaps(
        &mut self,
        ctx: &GpuContext,
        data: Option<&LightmapData>,
    ) -> Result<Vec<LightmapDraw>, RenderError> {
        for mesh in std::mem::take(&mut self.lightmaps.meshes) {
            self.destroy_mesh(mesh);
        }
        let device = &ctx.device;
        let fresh = LightmapResources::new(device);
        self.lightmaps.texels = fresh.texels;
        self.lightmaps.uvs = fresh.uvs;
        self.lightmaps.bytes = 0;
        self.lightmaps.generation += 1;
        self.lighting_group = None;
        let Some(data) = data else {
            return Ok(Vec::new());
        };
        data.validate()
            .map_err(|e| RenderError::InvalidInput(e.to_string()))?;
        let limits = device.limits();
        let max = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let texel_bytes = data.texel_count() * 8;
        let uv_count: usize = data.meshes.iter().map(|m| m.uvs.len()).sum();
        let uv_bytes = uv_count as u64 * 8;
        if texel_bytes > max || uv_bytes > max {
            return Err(RenderError::LimitExceeded(format!(
                "lightmaps need {texel_bytes} texel and {uv_bytes} UV bytes, the device binds at most {max}"
            )));
        }
        let mut texels: Vec<u32> = Vec::with_capacity(data.texel_count() as usize * 2);
        for page in &data.pages {
            for (irradiance, direction) in page.irradiance.iter().zip(&page.direction) {
                texels.push(*irradiance);
                texels.push(*direction);
            }
        }
        let mut uvs: Vec<[f32; 2]> = Vec::with_capacity(uv_count);
        let mut draws = Vec::with_capacity(data.meshes.len());
        let page_texels = data.page_size * data.page_size;
        for m in &data.meshes {
            let mesh = match self.try_create_mesh(ctx, &m.mesh) {
                Ok(mesh) => mesh,
                Err(e) => {
                    for d in draws.drain(..) {
                        let d: LightmapDraw = d;
                        self.destroy_mesh(d.mesh);
                    }
                    return Err(e);
                }
            };
            draws.push(LightmapDraw {
                mesh,
                lightmap: DrawLightmap {
                    first_uv: uvs.len() as u32,
                    first_texel: m.page * page_texels,
                    page_size: data.page_size,
                },
            });
            uvs.extend_from_slice(&m.uvs);
        }
        let buffer = |label, contents: &[u8]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        if !texels.is_empty() {
            self.lightmaps.texels = buffer("lightmap texels", bytemuck::cast_slice(&texels));
        }
        if !uvs.is_empty() {
            self.lightmaps.uvs = buffer("lightmap uvs", bytemuck::cast_slice(&uvs));
        }
        self.lightmaps.bytes = texel_bytes + uv_bytes;
        self.lightmaps.meshes = draws.iter().map(|d| d.mesh).collect();
        Ok(draws)
    }

    /// The sky as a lightmap bake sees it: the current environment's image-based light
    /// (radiance clamped like the ambient light's, blurred a little), rotated and tinted
    /// by `settings` as the forward shader's ambient light is. Waits for the GPU.
    ///
    /// # Errors
    /// Reading the result back failed.
    pub fn lightmap_sky(
        &self,
        ctx: &GpuContext,
        settings: &RenderSettings,
    ) -> Result<SkyMap, RenderError> {
        let device = &ctx.device;
        let (w, h) = LIGHTMAP_SKY_SIZE;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lightmap sky"),
            source: wgpu::ShaderSource::Wgsl(SKY_SHADER.into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lightmap sky layout"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::Cube,
                        multisampled: false,
                    },
                ),
                entry(
                    1,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                entry(
                    2,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                entry(
                    3,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lightmap sky"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("lightmap sky"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lightmap sky texels"),
            size: u64::from(w * h) * 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let rotation = finite_or(settings.environment_rotation, 0.0);
        let mip = SKY_ROUGHNESS * (self.environment.prefiltered_mips.max(1) - 1) as f32;
        let params: [[f32; 4]; 2] = [
            [w as f32, h as f32, mip, 0.0],
            [rotation.cos(), rotation.sin(), 0.0, 0.0],
        ];
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("lightmap sky params"),
            contents: bytemuck::cast_slice(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lightmap sky"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &self.environment.prefiltered_view,
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.samplers.ibl),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: output.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("lightmap sky"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("lightmap sky"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
        }
        ctx.queue.submit([encoder.finish()]);
        let words = super::gi_relight::read_buffer(ctx, &output, "lightmap sky readback")?;
        // The forward shader's ambient tint (`upload_lights`).
        let ibl = finite_or(settings.ibl_intensity, 1.0).clamp(0.0, MAX_HALF);
        let tint = sanitized_color(settings.sky_tint, Vec3::ONE, 64.0)
            * sanitized_color(settings.ibl_tint, Vec3::ONE, 64.0)
            * ibl;
        let tint = tint.min(Vec3::splat(MAX_HALF));
        let floats: Vec<f32> = words.iter().map(|b| f32::from_le_bytes(*b)).collect();
        let texels = floats
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                let v = Vec3::new(c[0], c[1], c[2]) * tint;
                if v.is_finite() {
                    v.max(Vec3::ZERO)
                } else {
                    Vec3::ZERO
                }
            })
            .collect();
        Ok(SkyMap {
            width: w,
            height: h,
            texels,
        })
    }

    /// GPU memory of the uploaded lightmaps' texels and UVs, in bytes.
    #[must_use]
    pub fn lightmap_bytes(&self) -> u64 {
        self.lightmaps.bytes
    }
}
