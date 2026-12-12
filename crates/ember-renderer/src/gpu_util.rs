//! Internal wgpu helpers: shader assembly, layout entry shorthands, pipeline builders and
//! texture upload with GPU mipmap generation.

use std::collections::HashMap;

use crate::error::RenderError;

pub(crate) const HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(crate) const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Shadow maps (sun cascades and the local light atlas).
pub(crate) const SHADOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth16Unorm;
/// View-space normals of the prepass, stored `n * 0.5 + 0.5` (alpha 1 on geometry). Ten bits
/// per axis are plenty for SSAO and decals and halve the multisampled target's bandwidth
/// against half floats.
pub(crate) const NORMAL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgb10a2Unorm;
pub(crate) const AO_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;
/// Packed half-resolution SSAO input: normal and linear view depth (`ssao_prepare.wgsl`).
pub(crate) const AO_INPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Depth-of-field tile targets: the near-field circle of confusion per tile, in pixels.
pub(crate) const DOF_TILE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;
/// Edge of a depth-of-field tile in pixels (`DOF_TILE` in `dof.wgsl`).
pub(crate) const DOF_TILE: u32 = 16;
/// Tonemapped, sRGB-encoded intermediate image read by FXAA.
pub(crate) const LDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

pub(crate) mod src {
    pub const FULLSCREEN: &str = include_str!("shaders/fullscreen.wgsl");
    pub const COMMON: &str = include_str!("shaders/common.wgsl");
    pub const MESH: &str = include_str!("shaders/mesh.wgsl");
    pub const OUTLINE_FLOOD: &str = include_str!("shaders/outline_flood.wgsl");
    pub const CUSTOM_TYPES: &str = include_str!("shaders/custom_types.wgsl");
    pub const CUSTOM_BIND: &str = include_str!("shaders/custom_bind.wgsl");
    pub const CUSTOM_BIND_STUB: &str = include_str!("shaders/custom_bind_stub.wgsl");
    pub const DECAL: &str = include_str!("shaders/decal.wgsl");
    pub const DECAL_APPLY: &str = include_str!("shaders/decal_apply.wgsl");
    pub const NORMAL_PACK: &str = include_str!("shaders/normal_pack.wgsl");
    pub const SKY: &str = include_str!("shaders/sky.wgsl");
    pub const LINES: &str = include_str!("shaders/lines.wgsl");
    pub const PARTICLES: &str = include_str!("shaders/particles.wgsl");
    pub const TRAILS: &str = include_str!("shaders/trails.wgsl");
    pub const GPU_PARTICLE_TYPES: &str = include_str!("shaders/gpu_particle_types.wgsl");
    pub const GPU_PARTICLE_SIM: &str = include_str!("shaders/gpu_particle_sim.wgsl");
    pub const GPU_PARTICLES: &str = include_str!("shaders/gpu_particles.wgsl");
    pub const SSAO_PREPARE: &str = include_str!("shaders/ssao_prepare.wgsl");
    pub const SSAO: &str = include_str!("shaders/ssao.wgsl");
    pub const SSAO_BLUR: &str = include_str!("shaders/ssao_blur.wgsl");
    pub const BLOOM: &str = include_str!("shaders/bloom.wgsl");
    pub const TONEMAP: &str = include_str!("shaders/tonemap.wgsl");
    pub const DOF: &str = include_str!("shaders/dof.wgsl");
    pub const MIPGEN: &str = include_str!("shaders/mipgen.wgsl");
    pub const FXAA: &str = include_str!("shaders/fxaa.wgsl");
    pub const UPSCALE: &str = include_str!("shaders/upscale.wgsl");
    pub const EXPOSURE: &str = include_str!("shaders/exposure.wgsl");
    pub const MSAA_RESOLVE: &str = include_str!("shaders/msaa_resolve.wgsl");
    pub const IBL_COMMON: &str = include_str!("shaders/ibl_common.wgsl");
    pub const IBL_EQUIRECT: &str = include_str!("shaders/ibl_equirect.wgsl");
    pub const IBL_FACES: &str = include_str!("shaders/ibl_faces.wgsl");
    pub const IBL_CUBE_MIP: &str = include_str!("shaders/ibl_cube_mip.wgsl");
    pub const IBL_IRRADIANCE: &str = include_str!("shaders/ibl_irradiance.wgsl");
    pub const IBL_PREFILTER: &str = include_str!("shaders/ibl_prefilter.wgsl");
    pub const IBL_BRDF: &str = include_str!("shaders/ibl_brdf.wgsl");
    pub const GI: &str = include_str!("shaders/gi.wgsl");
    pub const AREA: &str = include_str!("shaders/area.wgsl");
    pub const FX_COMMON: &str = include_str!("shaders/fx_common.wgsl");
    pub const SCREEN_FX: &str = include_str!("shaders/screen_fx.wgsl");
    pub const SCREEN_PASSES: &str = include_str!("shaders/screen_passes.wgsl");
    pub const SSGI_COMMON: &str = include_str!("shaders/ssgi_common.wgsl");
    pub const SSGI_TRACE: &str = include_str!("shaders/ssgi_trace.wgsl");
    pub const SSGI_TEMPORAL: &str = include_str!("shaders/ssgi_temporal.wgsl");
    pub const SSGI_DENOISE: &str = include_str!("shaders/ssgi_denoise.wgsl");
    pub const SSGI_RESOLVE: &str = include_str!("shaders/ssgi_resolve.wgsl");
    pub const VFOG_COMMON: &str = include_str!("shaders/vfog_common.wgsl");
    pub const VFOG_INJECT: &str = include_str!("shaders/vfog_inject.wgsl");
    pub const VFOG_INTEGRATE: &str = include_str!("shaders/vfog_integrate.wgsl");
    pub const SH_PROJECT: &str = include_str!("shaders/sh_project.wgsl");
    pub const GI_BLEND: &str = include_str!("shaders/gi_blend.wgsl");
    pub const GI_RESHADE: &str = include_str!("shaders/gi_reshade.wgsl");
    pub const GI_STORE: &str = include_str!("shaders/gi_store.wgsl");

    /// The sources the forward shader is built on: view bindings, irradiance volumes,
    /// screen effects and area lights. The PBR shader itself is composed after them with
    /// the custom-shader hooks and decals by `custom_shader::builtin_mesh_source` (which
    /// the mesh pipelines, particles and the fog injection all use): `MESH` alone does
    /// not compile.
    pub const LIT_PRELUDE: [&str; 5] = [COMMON, GI, FX_COMMON, SCREEN_FX, AREA];
}

/// Layers to allocate for a texture of `layers` layers that shaders sample as a 2D array.
///
/// wgpu's OpenGL backend fixes a texture's GL target when the texture is created, from its
/// shape alone: one layer makes a `GL_TEXTURE_2D` and a square texture with a multiple of six
/// layers a cube map. Sampling either through a 2D-array binding reads nothing there, so
/// such textures get one spare layer (two at least) and stay 2D arrays on every backend.
pub(crate) fn array_layers(layers: u32, square: bool) -> u32 {
    let layers = layers.max(2);
    if square && layers.is_multiple_of(6) {
        layers + 1
    } else {
        layers
    }
}

/// Creates a shader module from concatenated WGSL sources (WGSL has no includes).
pub(crate) fn shader(device: &wgpu::Device, label: &str, parts: &[&str]) -> wgpu::ShaderModule {
    let source = parts.join("\n");
    #[cfg(any(test, feature = "shader-check"))]
    crate::shader_portability::check_source(label, &source);
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    })
}

pub(crate) fn uniform_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    dynamic: bool,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: dynamic,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(crate) fn storage_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(crate) fn texture_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    sample_type: wgpu::TextureSampleType,
    view_dimension: wgpu::TextureViewDimension,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type,
            view_dimension,
            multisampled: false,
        },
        count: None,
    }
}

pub(crate) fn float_texture(
    binding: u32,
    visibility: wgpu::ShaderStages,
    filterable: bool,
) -> wgpu::BindGroupLayoutEntry {
    texture_entry(
        binding,
        visibility,
        wgpu::TextureSampleType::Float { filterable },
        wgpu::TextureViewDimension::D2,
    )
}

pub(crate) fn sampler_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    ty: wgpu::SamplerBindingType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Sampler(ty),
        count: None,
    }
}

pub(crate) fn storage_texture_entry(
    binding: u32,
    view_dimension: wgpu::TextureViewDimension,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: HDR_FORMAT,
            view_dimension,
        },
        count: None,
    }
}

pub(crate) fn layout(
    device: &wgpu::Device,
    label: &str,
    groups: &[&wgpu::BindGroupLayout],
) -> wgpu::PipelineLayout {
    let groups: Vec<Option<&wgpu::BindGroupLayout>> = groups.iter().map(|g| Some(*g)).collect();
    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &groups,
        immediate_size: 0,
    })
}

pub(crate) fn linear_sampler(
    device: &wgpu::Device,
    label: &str,
    address: wgpu::AddressMode,
    mipmaps: bool,
) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some(label),
        address_mode_u: address,
        address_mode_v: address,
        address_mode_w: address,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: if mipmaps {
            wgpu::MipmapFilterMode::Linear
        } else {
            wgpu::MipmapFilterMode::Nearest
        },
        ..Default::default()
    })
}

/// Options for [`fullscreen_pipeline`].
pub(crate) struct FullscreenPipeline<'a> {
    pub label: &'a str,
    pub layout: &'a wgpu::PipelineLayout,
    pub module: &'a wgpu::ShaderModule,
    pub fragment: &'a str,
    pub format: wgpu::TextureFormat,
    pub blend: Option<wgpu::BlendState>,
    pub depth: Option<wgpu::DepthStencilState>,
    pub constants: &'a [(&'a str, f64)],
    /// MSAA sample count of the color (and depth) target.
    pub samples: u32,
}

pub(crate) fn fullscreen_pipeline(
    device: &wgpu::Device,
    p: &FullscreenPipeline<'_>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(p.label),
        layout: Some(p.layout),
        vertex: wgpu::VertexState {
            module: p.module,
            entry_point: Some("vs_fullscreen"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: p.depth.clone(),
        multisample: wgpu::MultisampleState {
            count: p.samples.max(1),
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module: p.module,
            entry_point: Some(p.fragment),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: p.constants,
                ..Default::default()
            },
            targets: &[Some(wgpu::ColorTargetState {
                format: p.format,
                blend: p.blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

pub(crate) fn compute_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    entry: &str,
) -> wgpu::ComputePipeline {
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        module,
        entry_point: Some(entry),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    })
}

/// Number of mip levels of a full chain for the given size.
#[must_use]
pub(crate) fn mip_count(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

/// A sampled 2D texture owned by the renderer.
#[derive(Debug)]
pub(crate) struct GpuTexture {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
}

/// Generates mip chains for RGBA8 textures by repeated bilinear blits.
#[derive(Debug)]
pub(crate) struct MipGenerator {
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    module: wgpu::ShaderModule,
    sampler: wgpu::Sampler,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl MipGenerator {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mipgen layout"),
            entries: &[
                float_texture(0, wgpu::ShaderStages::FRAGMENT, true),
                sampler_entry(
                    1,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::SamplerBindingType::Filtering,
                ),
            ],
        });
        let pipeline_layout = self::layout(device, "mipgen pipeline layout", &[&layout]);
        let module = shader(device, "mipgen", &[src::FULLSCREEN, src::MIPGEN]);
        let sampler = linear_sampler(
            device,
            "mipgen sampler",
            wgpu::AddressMode::ClampToEdge,
            false,
        );
        Self {
            layout,
            pipeline_layout,
            module,
            sampler,
            pipelines: HashMap::new(),
        }
    }

    fn pipeline(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> wgpu::RenderPipeline {
        self.pipelines
            .entry(format)
            .or_insert_with(|| {
                fullscreen_pipeline(
                    device,
                    &FullscreenPipeline {
                        label: "mipgen pipeline",
                        layout: &self.pipeline_layout,
                        module: &self.module,
                        fragment: "fs_blit",
                        format,
                        blend: None,
                        depth: None,
                        constants: &[],
                        samples: 1,
                    },
                )
            })
            .clone()
    }

    /// The filtered blit pipeline for render targets of `format` (created on first use).
    pub(crate) fn blit_pipeline(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> wgpu::RenderPipeline {
        self.pipeline(device, format)
    }

    /// A bind group making `source` the input of [`Self::blit_pipeline`] (for chains that
    /// are blitted every frame and keep their groups).
    pub(crate) fn source_group(
        &self,
        device: &wgpu::Device,
        source: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("blit source bind group"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    /// Records commands filling mips `1..` of `texture` from mip 0.
    pub(crate) fn generate(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
    ) {
        let pipeline = self.pipeline(device, texture.format());
        let views: Vec<wgpu::TextureView> = (0..texture.mip_level_count())
            .map(|mip| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("mip view"),
                    base_mip_level: mip,
                    mip_level_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        for target in 1..views.len() {
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mipgen bind group"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&views[target - 1]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mipgen pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &views[target],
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
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

/// Uploads RGBA8 pixels into a new texture, with a mip chain generated on the GPU when
/// `mipmaps` is set (otherwise a single level).
#[allow(clippy::too_many_arguments)]
pub(crate) fn upload_rgba8(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mipgen: &mut MipGenerator,
    width: u32,
    height: u32,
    pixels: &[u8],
    srgb: bool,
    mipmaps: bool,
    label: &str,
) -> Result<GpuTexture, RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidInput(format!(
            "texture '{label}' has zero size ({width}x{height})"
        )));
    }
    let expected = width as usize * height as usize * 4;
    if pixels.len() != expected {
        return Err(RenderError::InvalidInput(format!(
            "texture '{label}': expected {expected} bytes of RGBA8 data, got {}",
            pixels.len()
        )));
    }
    let max = device.limits().max_texture_dimension_2d;
    if width > max || height > max {
        return Err(RenderError::LimitExceeded(format!(
            "texture '{label}' is {width}x{height}, device maximum is {max}"
        )));
    }
    let format = if srgb {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    let mips = if mipmaps { mip_count(width, height) } else { 1 };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    queue.write_texture(
        texture.as_image_copy(),
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    if mips > 1 {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mipgen encoder"),
        });
        mipgen.generate(device, &mut encoder, &texture);
        queue.submit([encoder.finish()]);
    }
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    Ok(GpuTexture { texture, view })
}

/// Uploads a block-compressed texture ([`crate::texture_compress`]) with its levels. The
/// caller checks that the device supports the format.
pub(crate) fn upload_compressed(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &crate::texture_compress::CompressedTexture,
    label: &str,
) -> Result<GpuTexture, RenderError> {
    if !texture.is_consistent() {
        return Err(RenderError::InvalidInput(format!(
            "texture '{label}': compressed levels do not match its size {}x{}",
            texture.width, texture.height
        )));
    }
    let (width, height) = (texture.width, texture.height);
    let max = device.limits().max_texture_dimension_2d;
    if width > max || height > max {
        return Err(RenderError::LimitExceeded(format!(
            "texture '{label}' is {width}x{height}, device maximum is {max}"
        )));
    }
    let format = texture.wgpu_format();
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let gpu = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: texture.levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, bytes) in texture.levels.iter().enumerate() {
        let level = level as u32;
        // Levels smaller than a block still copy whole blocks.
        let extent = size
            .mip_level_size(level, wgpu::TextureDimension::D2)
            .physical_size(format);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &gpu,
                mip_level: level,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(extent.width / 4 * 16),
                rows_per_image: Some(extent.height / 4),
            },
            extent,
        );
    }
    let view = gpu.create_view(&wgpu::TextureViewDescriptor::default());
    Ok(GpuTexture { texture: gpu, view })
}

/// WebGPU guarantees 16 sampled textures per shader stage.
#[cfg(test)]
pub(crate) const MAX_SAMPLED_TEXTURES: usize = 16;

/// Sampled textures the forward (mesh) pipelines' layouts give the fragment stage:
/// material group 1 and lighting group 2 (view group 0 and morph group 3 have none).
/// Pinned, so a feature that adds one says so here. The decal array made it 16: the
/// forward shader is at the limit, a new forward texture must replace one (or become a
/// storage buffer or an array layer).
#[cfg(test)]
pub(crate) const FORWARD_SAMPLED_TEXTURES: usize = 16;

/// Sampled textures declared in `groups` by the WGSL `source` (bind group layouts are
/// built from these declarations, so this is what a pipeline layout over those groups
/// counts against the per-stage limit).
#[cfg(test)]
pub(crate) fn sampled_textures(source: &str, groups: &[u32]) -> usize {
    source
        .lines()
        .map(str::trim)
        .filter(|l| l.contains(": texture_") && !l.contains("texture_storage"))
        .filter(|l| {
            groups
                .iter()
                .any(|g| l.starts_with(&format!("@group({g})")))
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The forward shader is the one close to the limit (the screen-space reflections'
    /// linear depth and the irradiance probes are storage buffers for this reason). The
    /// particle pipelines append to it with their own groups 1 and 3: see
    /// `renderer::particles::tests`.
    #[test]
    fn forward_shader_uses_the_expected_sampled_textures() {
        let source = crate::custom_shader::builtin_mesh_source();
        let sampled = sampled_textures(&source, &[0, 1, 2, 3]);
        assert_eq!(
            sampled, FORWARD_SAMPLED_TEXTURES,
            "the forward shader declares {sampled} sampled textures: update \
             FORWARD_SAMPLED_TEXTURES if that is intended"
        );
        const { assert!(FORWARD_SAMPLED_TEXTURES <= MAX_SAMPLED_TEXTURES) };
    }

    /// Apple's Metal compiler miscompiles the float-packing builtins when their result is
    /// one component of a `vec4<u32>` (see `gi_pack_unorm4x8` in `gi.wgsl`), so the built-in
    /// shaders pack by hand. Linux and Windows runs cannot see the bug, hence this check.
    #[test]
    fn builtin_shaders_avoid_the_packing_builtins_metal_miscompiles() {
        const BUILTINS: [&str; 5] = [
            "pack4x8unorm",
            "pack4x8snorm",
            "pack2x16unorm",
            "pack2x16snorm",
            "pack2x16float",
        ];
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shaders");
        let mut files = vec![];
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            } else {
                files.push(path);
            }
        }
        let shaders: Vec<_> = files
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "wgsl"))
            .collect();
        assert!(shaders.len() > 40, "found {} shaders", shaders.len());
        for path in shaders {
            let source = std::fs::read_to_string(&path).unwrap();
            for (n, line) in source.lines().enumerate() {
                let code = line.split("//").next().unwrap_or_default();
                for name in BUILTINS {
                    let called = code.match_indices(name).any(|(at, _)| {
                        !code[..at]
                            .chars()
                            .next_back()
                            .is_some_and(|c| c.is_alphanumeric() || c == '_')
                    });
                    assert!(
                        !called,
                        "{}:{}: `{name}` is miscompiled by Metal; pack by hand",
                        path.display(),
                        n + 1
                    );
                }
            }
        }
    }

    #[test]
    fn mip_counts() {
        assert_eq!(mip_count(1, 1), 1);
        assert_eq!(mip_count(2, 1), 2);
        assert_eq!(mip_count(256, 256), 9);
        assert_eq!(mip_count(300, 20), 9);
        assert_eq!(mip_count(0, 0), 1);
    }

    #[test]
    fn array_textures_never_take_a_shape_opengl_reads_as_2d_or_cube() {
        // One layer would be a GL_TEXTURE_2D.
        assert_eq!(array_layers(1, true), 2);
        assert_eq!(array_layers(4, true), 4);
        // Six (or twelve) square layers would be a cube map (array).
        assert_eq!(array_layers(6, true), 7);
        assert_eq!(array_layers(12, true), 13);
        // Non-square textures can never be cube maps.
        assert_eq!(array_layers(6, false), 6);
    }
}
