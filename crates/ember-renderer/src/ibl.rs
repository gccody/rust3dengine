//! Image based lighting precomputation on the GPU: equirectangular -> cubemap conversion,
//! environment mip chain, diffuse irradiance convolution, GGX specular prefiltering and the
//! split-sum BRDF lookup table.
//!
//! Reflection probes take a shorter path: their six rendered faces are remapped into a
//! cubemap by a compute pass (no read-back, no panorama), filtered like the sky, and only
//! the irradiance and prefiltered cubes are kept ([`ProbeMaps`]); the source cube is
//! dropped as soon as the filtering commands are submitted.

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::error::RenderError;
use crate::gpu_util::{
    self, HDR_FORMAT, compute_pipeline, layout, mip_count, shader, src, storage_texture_entry,
};
use crate::image_data::RgbaF32Image;

/// Edge length of the irradiance cubemap.
pub(crate) const IRRADIANCE_SIZE: u32 = 32;
/// Edge length of the BRDF lookup table.
pub(crate) const BRDF_LUT_SIZE: u32 = 256;
/// Maximum edge length of the prefiltered specular cubemap.
const MAX_PREFILTER_SIZE: u32 = 256;
/// Maximum number of roughness levels in the prefiltered cubemap.
const MAX_PREFILTER_MIPS: u32 = 6;
/// Prefiltered cubemap size of reflection probes: fixed, so every probe fits a slot of the
/// probe atlas (a cube array) and shares its roughness-to-mip mapping.
pub(crate) const PROBE_PREFILTER_SIZE: u32 = 128;
/// Prefiltered mip count of reflection probes (128 down to 4 texels).
pub(crate) const PROBE_PREFILTER_MIPS: u32 = 6;
/// GGX samples per texel for prefiltering.
const PREFILTER_SAMPLES: u32 = 512;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ConvolveParams {
    params: [f32; 4],
    limits: [f32; 4],
}

/// Options for processing an environment map.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvironmentOptions {
    /// Radiance values above this limit are clamped when computing the diffuse irradiance and
    /// specular reflections (the skybox is unaffected). Use a finite value (e.g. 20) to remove
    /// the sun from an HDRI when a [`crate::DirectionalLightDesc`] already represents it,
    /// otherwise the sun's light is counted twice and leaks into shadowed areas.
    pub max_radiance: f32,
}

impl Default for EnvironmentOptions {
    fn default() -> Self {
        Self {
            max_radiance: 65504.0,
        }
    }
}

/// GPU resources of one processed environment.
#[derive(Debug)]
pub(crate) struct Environment {
    /// Radiance cubemap with full mip chain (skybox and source of the convolutions).
    pub env_view: wgpu::TextureView,
    pub irradiance_view: wgpu::TextureView,
    pub prefiltered_view: wgpu::TextureView,
    /// Number of mips in the prefiltered cubemap (roughness = mip / (count - 1)).
    pub prefiltered_mips: u32,
}

/// The filtered cubemaps of a reflection probe (the source cube is not kept).
#[derive(Debug)]
pub(crate) struct ProbeMaps {
    /// Prefiltered specular cube ([`PROBE_PREFILTER_SIZE`], [`PROBE_PREFILTER_MIPS`]).
    pub prefiltered_texture: wgpu::Texture,
    /// Diffuse irradiance cube ([`IRRADIANCE_SIZE`]).
    pub irradiance_texture: wgpu::Texture,
    /// Number of mips in the prefiltered cubemap.
    pub prefiltered_mips: u32,
}

impl ProbeMaps {
    /// GPU memory of the maps in bytes.
    pub(crate) fn gpu_bytes(&self) -> u64 {
        cube_bytes(PROBE_PREFILTER_SIZE, self.prefiltered_mips) + cube_bytes(IRRADIANCE_SIZE, 1)
    }
}

/// Bytes of an `HDR_FORMAT` cubemap of edge `size` with `mips` levels.
pub(crate) fn cube_bytes(size: u32, mips: u32) -> u64 {
    (0..mips)
        .map(|m| {
            let s = u64::from((size >> m).max(1));
            s * s * 6 * 8
        })
        .sum()
}

/// Pipelines for environment processing plus the shared BRDF LUT.
#[derive(Debug)]
pub(crate) struct IblGenerator {
    equirect_layout: wgpu::BindGroupLayout,
    equirect_pipeline: wgpu::ComputePipeline,
    faces_layout: wgpu::BindGroupLayout,
    faces_pipeline: wgpu::ComputePipeline,
    downsample_layout: wgpu::BindGroupLayout,
    downsample_pipeline: wgpu::ComputePipeline,
    convolve_layout: wgpu::BindGroupLayout,
    irradiance_pipeline: wgpu::ComputePipeline,
    prefilter_pipeline: wgpu::ComputePipeline,
    sampler: wgpu::Sampler,
    pub brdf_lut_view: wgpu::TextureView,
}

fn cube_texture(device: &wgpu::Device, label: &str, size: u32, mips: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 6,
        },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HDR_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn array_mip_view(texture: &wgpu::Texture, mip: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("cube mip array view"),
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        base_mip_level: mip,
        mip_level_count: Some(1),
        base_array_layer: 0,
        array_layer_count: Some(6),
        ..Default::default()
    })
}

fn cube_view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("cube view"),
        dimension: Some(wgpu::TextureViewDimension::Cube),
        array_layer_count: Some(6),
        ..Default::default()
    })
}

fn groups(size: u32) -> u32 {
    size.div_ceil(8)
}

/// Environment cubemap size for an equirect image of the given width: one cube face spans 90
/// degrees, i.e. a quarter of the panorama width.
#[must_use]
pub(crate) fn env_size_for(width: u32, max_dimension: u32) -> u32 {
    (width / 4)
        .max(1)
        .next_power_of_two()
        .clamp(32, 1024.min(max_dimension))
}

impl IblGenerator {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let cs = wgpu::ShaderStages::COMPUTE;
        let equirect_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ibl equirect layout"),
            entries: &[
                gpu_util::float_texture(0, cs, false),
                storage_texture_entry(1, wgpu::TextureViewDimension::D2Array),
            ],
        });
        let faces_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ibl faces layout"),
            entries: &[
                gpu_util::texture_entry(
                    0,
                    cs,
                    wgpu::TextureSampleType::Float { filterable: false },
                    wgpu::TextureViewDimension::D2Array,
                ),
                storage_texture_entry(1, wgpu::TextureViewDimension::D2Array),
            ],
        });
        let downsample_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ibl downsample layout"),
            entries: &[
                gpu_util::texture_entry(
                    0,
                    cs,
                    wgpu::TextureSampleType::Float { filterable: false },
                    wgpu::TextureViewDimension::D2Array,
                ),
                storage_texture_entry(1, wgpu::TextureViewDimension::D2Array),
            ],
        });
        let convolve_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ibl convolve layout"),
            entries: &[
                gpu_util::texture_entry(
                    0,
                    cs,
                    wgpu::TextureSampleType::Float { filterable: true },
                    wgpu::TextureViewDimension::Cube,
                ),
                gpu_util::sampler_entry(1, cs, wgpu::SamplerBindingType::Filtering),
                storage_texture_entry(2, wgpu::TextureViewDimension::D2Array),
                gpu_util::uniform_entry(3, cs, false),
            ],
        });
        let brdf_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ibl brdf layout"),
            entries: &[storage_texture_entry(0, wgpu::TextureViewDimension::D2)],
        });

        let equirect_module = shader(
            device,
            "ibl equirect",
            &[src::IBL_COMMON, src::IBL_EQUIRECT],
        );
        let faces_module = shader(device, "ibl faces", &[src::IBL_COMMON, src::IBL_FACES]);
        let downsample_module = shader(device, "ibl downsample", &[src::IBL_DOWNSAMPLE]);
        let irradiance_module = shader(
            device,
            "ibl irradiance",
            &[src::IBL_COMMON, src::IBL_IRRADIANCE],
        );
        let prefilter_module = shader(
            device,
            "ibl prefilter",
            &[src::IBL_COMMON, src::IBL_PREFILTER],
        );
        let brdf_module = shader(device, "ibl brdf", &[src::IBL_COMMON, src::IBL_BRDF]);

        let equirect_pipeline = compute_pipeline(
            device,
            "ibl equirect pipeline",
            &layout(device, "ibl equirect pl", &[&equirect_layout]),
            &equirect_module,
            "cs_equirect_to_cube",
        );
        let faces_pipeline = compute_pipeline(
            device,
            "ibl faces pipeline",
            &layout(device, "ibl faces pl", &[&faces_layout]),
            &faces_module,
            "cs_faces_to_cube",
        );
        let downsample_pipeline = compute_pipeline(
            device,
            "ibl downsample pipeline",
            &layout(device, "ibl downsample pl", &[&downsample_layout]),
            &downsample_module,
            "cs_downsample",
        );
        let convolve_pl = layout(device, "ibl convolve pl", &[&convolve_layout]);
        let irradiance_pipeline = compute_pipeline(
            device,
            "ibl irradiance pipeline",
            &convolve_pl,
            &irradiance_module,
            "cs_irradiance",
        );
        let prefilter_pipeline = compute_pipeline(
            device,
            "ibl prefilter pipeline",
            &convolve_pl,
            &prefilter_module,
            "cs_prefilter",
        );
        let brdf_pipeline = compute_pipeline(
            device,
            "ibl brdf pipeline",
            &layout(device, "ibl brdf pl", &[&brdf_layout]),
            &brdf_module,
            "cs_brdf_lut",
        );
        let sampler =
            gpu_util::linear_sampler(device, "ibl sampler", wgpu::AddressMode::ClampToEdge, true);

        // BRDF LUT (environment independent, computed once).
        let lut = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("brdf lut"),
            size: wgpu::Extent3d {
                width: BRDF_LUT_SIZE,
                height: BRDF_LUT_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HDR_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            view_formats: &[],
        });
        let brdf_lut_view = lut.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("brdf lut bind group"),
            layout: &brdf_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&brdf_lut_view),
            }],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("brdf lut encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("brdf lut pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&brdf_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(groups(BRDF_LUT_SIZE), groups(BRDF_LUT_SIZE), 1);
        }
        queue.submit([encoder.finish()]);

        Self {
            equirect_layout,
            equirect_pipeline,
            faces_layout,
            faces_pipeline,
            downsample_layout,
            downsample_pipeline,
            convolve_layout,
            irradiance_pipeline,
            prefilter_pipeline,
            sampler,
            brdf_lut_view,
        }
    }

    /// Converts an equirectangular radiance image into a fully processed environment.
    pub(crate) fn generate(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        equirect: &RgbaF32Image,
        options: &EnvironmentOptions,
    ) -> Result<Environment, RenderError> {
        self.generate_sized(device, queue, equirect, options, None)
    }

    /// Filters the six rendered faces of a reflection probe capture (`faces`: a
    /// `size`² 2D array of 6 `HDR_FORMAT` layers, cameras of
    /// [`crate::effects::cube_face_basis`]) into [`ProbeMaps`]. Everything runs on the GPU:
    /// the commands are submitted and nothing is waited for.
    pub(crate) fn generate_probe(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        faces: &wgpu::Texture,
        size: u32,
    ) -> ProbeMaps {
        let env_mips = mip_count(size, size);
        let env = cube_texture(device, "probe source cubemap", size, env_mips);
        let env_mip_views: Vec<wgpu::TextureView> =
            (0..env_mips).map(|m| array_mip_view(&env, m)).collect();
        let faces_view = faces.create_view(&wgpu::TextureViewDescriptor {
            label: Some("probe faces view"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            array_layer_count: Some(6),
            ..Default::default()
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("probe ibl encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("probe faces to cube"),
                timestamp_writes: None,
            });
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("probe faces bind group"),
                layout: &self.faces_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&faces_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&env_mip_views[0]),
                    },
                ],
            });
            pass.set_pipeline(&self.faces_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(groups(size), groups(size), 6);
            self.downsample_chain(device, &mut pass, &env_mip_views, size);
        }
        let (irradiance, prefiltered) = self.filter(
            device,
            &mut encoder,
            &cube_view(&env),
            (size, env_mips),
            65504.0,
            (PROBE_PREFILTER_SIZE, PROBE_PREFILTER_MIPS),
        );
        queue.submit([encoder.finish()]);
        // `env` drops here; wgpu keeps it alive until the submitted work is done.
        ProbeMaps {
            prefiltered_texture: prefiltered,
            irradiance_texture: irradiance,
            prefiltered_mips: PROBE_PREFILTER_MIPS,
        }
    }

    /// Fills mips `1..` of a cube from mip 0 (`views`: one 2D-array view per mip).
    fn downsample_chain(
        &self,
        device: &wgpu::Device,
        pass: &mut wgpu::ComputePass<'_>,
        views: &[wgpu::TextureView],
        size: u32,
    ) {
        pass.set_pipeline(&self.downsample_pipeline);
        for mip in 1..views.len() {
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("env downsample bind group"),
                layout: &self.downsample_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&views[mip - 1]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&views[mip]),
                    },
                ],
            });
            let size = (size >> mip).max(1);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(groups(size), groups(size), 6);
        }
    }

    /// Records the irradiance convolution and GGX prefiltering of the cube `env_view`
    /// (`env`: size and mips) and returns `(irradiance, prefiltered)`.
    fn filter(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        env_view: &wgpu::TextureView,
        env: (u32, u32),
        max_radiance: f32,
        (prefilter_size, prefiltered_mips): (u32, u32),
    ) -> (wgpu::Texture, wgpu::Texture) {
        let (env_size, env_mips) = env;
        let irradiance = cube_texture(device, "irradiance cubemap", IRRADIANCE_SIZE, 1);
        let prefiltered = cube_texture(
            device,
            "prefiltered cubemap",
            prefilter_size,
            prefiltered_mips,
        );
        let convolve_bg = |target: &wgpu::TextureView, roughness: f32, samples: u32| {
            let params = ConvolveParams {
                params: [roughness, env_size as f32, samples as f32, env_mips as f32],
                limits: [max_radiance, 0.0, 0.0, 0.0],
            };
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("ibl convolve params"),
                contents: bytemuck::bytes_of(&params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ibl convolve bind group"),
                layout: &self.convolve_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(env_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(target),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: buffer.as_entire_binding(),
                    },
                ],
            })
        };
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("ibl convolution pass"),
            timestamp_writes: None,
        });
        let irr_view = array_mip_view(&irradiance, 0);
        let bg = convolve_bg(&irr_view, 0.0, 0);
        pass.set_pipeline(&self.irradiance_pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(groups(IRRADIANCE_SIZE), groups(IRRADIANCE_SIZE), 6);

        pass.set_pipeline(&self.prefilter_pipeline);
        for mip in 0..prefiltered_mips {
            let roughness = if prefiltered_mips > 1 {
                mip as f32 / (prefiltered_mips - 1) as f32
            } else {
                0.0
            };
            let view = array_mip_view(&prefiltered, mip);
            let bg = convolve_bg(&view, roughness, PREFILTER_SAMPLES);
            let size = (prefilter_size >> mip).max(1);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(groups(size), groups(size), 6);
        }
        drop(pass);
        (irradiance, prefiltered)
    }

    /// Environment processing; `prefilter` fixes the prefiltered cubemap's `(size, mips)`
    /// instead of deriving them from the source.
    fn generate_sized(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        equirect: &RgbaF32Image,
        options: &EnvironmentOptions,
        prefilter: Option<(u32, u32)>,
    ) -> Result<Environment, RenderError> {
        let max_radiance = if options.max_radiance.is_finite() && options.max_radiance > 0.0 {
            options.max_radiance.min(65504.0)
        } else {
            65504.0
        };
        let max_dim = device.limits().max_texture_dimension_2d;
        if equirect.width == 0 || equirect.height == 0 {
            return Err(RenderError::InvalidInput(
                "environment image has zero size".into(),
            ));
        }
        if equirect.width > max_dim || equirect.height > max_dim {
            return Err(RenderError::LimitExceeded(format!(
                "environment image is {}x{}, device maximum is {max_dim}",
                equirect.width, equirect.height
            )));
        }
        let expected = equirect.width as usize * equirect.height as usize * 4;
        if equirect.pixels.len() != expected {
            return Err(RenderError::InvalidInput(format!(
                "environment image: expected {expected} floats, got {}",
                equirect.pixels.len()
            )));
        }

        let extent = wgpu::Extent3d {
            width: equirect.width,
            height: equirect.height,
            depth_or_array_layers: 1,
        };
        let source = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("equirect source"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            source.as_image_copy(),
            bytemuck::cast_slice(&equirect.pixels),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(equirect.width * 16),
                rows_per_image: Some(equirect.height),
            },
            extent,
        );
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());

        let env_size = env_size_for(equirect.width, max_dim);
        let env_mips = mip_count(env_size, env_size);
        let env = cube_texture(device, "environment cubemap", env_size, env_mips);
        let prefilter = prefilter.unwrap_or_else(|| {
            let size = env_size.min(MAX_PREFILTER_SIZE);
            let mips = (mip_count(size, size).saturating_sub(2)).clamp(1, MAX_PREFILTER_MIPS);
            (size, mips)
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ibl encoder"),
        });
        let env_mip_views: Vec<wgpu::TextureView> =
            (0..env_mips).map(|m| array_mip_view(&env, m)).collect();
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("ibl environment pass"),
                timestamp_writes: None,
            });
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("equirect bind group"),
                layout: &self.equirect_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&source_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&env_mip_views[0]),
                    },
                ],
            });
            pass.set_pipeline(&self.equirect_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(groups(env_size), groups(env_size), 6);

            self.downsample_chain(device, &mut pass, &env_mip_views, env_size);
        }
        let env_view = cube_view(&env);

        let (irradiance, prefiltered) = self.filter(
            device,
            &mut encoder,
            &env_view,
            (env_size, env_mips),
            max_radiance,
            prefilter,
        );
        queue.submit([encoder.finish()]);

        Ok(Environment {
            env_view,
            irradiance_view: cube_view(&irradiance),
            prefiltered_view: cube_view(&prefiltered),
            prefiltered_mips: prefilter.1,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_sizes() {
        assert_eq!(env_size_for(1024, 8192), 256);
        assert_eq!(env_size_for(2048, 8192), 512);
        assert_eq!(env_size_for(1000, 8192), 256);
        assert_eq!(env_size_for(16, 8192), 32);
        assert_eq!(env_size_for(16384, 8192), 1024);
        assert_eq!(env_size_for(16384, 512), 512);
    }
}
