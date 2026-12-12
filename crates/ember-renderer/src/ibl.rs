//! Image based lighting precomputation on the GPU: equirectangular -> cubemap conversion,
//! environment mip chain, diffuse irradiance convolution, GGX specular prefiltering and the
//! split-sum BRDF lookup table (with the area lights' LTC tables in its other layers).
//!
//! Reflection probes take a shorter path: their six rendered faces are remapped into a
//! cubemap by a compute pass (no read-back, no panorama), filtered like the sky, and only
//! the irradiance and prefiltered cubes are kept ([`ProbeMaps`]); the source cube is
//! dropped as soon as the filtering commands are submitted.
//!
//! Every pass writes cube maps one face at a time, through a 2D storage view of one layer and
//! mip (`face_view`), with the face in a uniform (`ibl_face` in `ibl_common.wgsl`), and the
//! mip chain is built from staging textures rather than from the cube itself
//! (`ibl_cube_mip.wgsl`). Both are what wgpu's OpenGL backend needs: GL cannot write a cube
//! map through a 2D-array image, and it drops writes to a mip level outside the range of the
//! view it last sampled the texture through. Other backends do the same work in more,
//! smaller dispatches.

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
/// Layers of the BRDF lookup texture: the split-sum table and the two LTC tables of area
/// lights (`ltc.rs`), which share it to save a texture binding in the forward shader.
pub(crate) const BRDF_LUT_LAYERS: u32 = 3;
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
/// Cosine-weighted samples per texel of the irradiance convolution.
const IRRADIANCE_SAMPLES: u32 = 1024;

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

/// GPU resources of one processed environment (cheap to clone: the views are reference
/// counted and share the textures).
#[derive(Clone, Debug)]
pub(crate) struct Environment {
    /// Radiance cubemap with full mip chain (skybox and source of the convolutions).
    pub env_view: wgpu::TextureView,
    pub irradiance_view: wgpu::TextureView,
    pub prefiltered_view: wgpu::TextureView,
    /// Number of mips in the prefiltered cubemap (roughness = mip / (count - 1)).
    pub prefiltered_mips: u32,
}

/// An environment processed for image-based lighting (radiance cube, irradiance and
/// prefiltered specular maps), ready to light a [`crate::Renderer`] with
/// [`crate::Renderer::set_filtered_environment`].
///
/// Filtering a sky is the expensive part of switching to it (uploading the panorama and
/// recording a few hundred compute dispatches), so callers that switch between skies often
/// (asset previews) keep the results and hand them back instead of filtering again; an
/// [`EnvironmentFilter`] does the work on any thread. Cloning is cheap (the GPU textures are
/// shared).
#[derive(Clone, Debug)]
pub struct FilteredEnvironment {
    pub(crate) env: Environment,
    gpu_bytes: u64,
}

impl FilteredEnvironment {
    /// GPU memory of the maps in bytes.
    #[must_use]
    pub fn gpu_bytes(&self) -> u64 {
        self.gpu_bytes
    }
}

/// Filters environments for image-based lighting on whichever thread owns it, with
/// pipelines of its own (the `Renderer` does not have to be at hand). Every submitted pass
/// is ordered before later submissions on the same queue, so a renderer can draw with the
/// result right away; [`Self::filter_and_wait`] also waits for the GPU, so the thread that
/// draws next never waits for the filtering.
#[derive(Debug)]
pub struct EnvironmentFilter {
    ibl: IblGenerator,
}

impl EnvironmentFilter {
    /// Builds the filtering pipelines (a few milliseconds of shader compilation).
    #[must_use]
    pub fn new(ctx: &crate::GpuContext) -> Self {
        Self {
            ibl: IblGenerator::new(&ctx.device, &ctx.queue),
        }
    }

    /// Filters an equirectangular radiance image (linear RGBA32F) and submits the work.
    ///
    /// # Errors
    /// The image is empty, malformed or larger than the device allows.
    pub fn filter(
        &self,
        ctx: &crate::GpuContext,
        equirect: &RgbaF32Image,
        options: &EnvironmentOptions,
    ) -> Result<FilteredEnvironment, RenderError> {
        Ok(self.filter_submitted(ctx, equirect, options)?.0)
    }

    /// [`Self::filter`], then blocks this thread until the GPU finished the work.
    ///
    /// # Errors
    /// As [`Self::filter`], or the device was lost while waiting.
    pub fn filter_and_wait(
        &self,
        ctx: &crate::GpuContext,
        equirect: &RgbaF32Image,
        options: &EnvironmentOptions,
    ) -> Result<FilteredEnvironment, RenderError> {
        let (env, index) = self.filter_submitted(ctx, equirect, options)?;
        ctx.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .map_err(|e| RenderError::Wait(format!("filtering the environment: {e}")))?;
        Ok(env)
    }

    fn filter_submitted(
        &self,
        ctx: &crate::GpuContext,
        equirect: &RgbaF32Image,
        options: &EnvironmentOptions,
    ) -> Result<(FilteredEnvironment, wgpu::SubmissionIndex), RenderError> {
        let (env, index) =
            self.ibl
                .generate_sized(&ctx.device, &ctx.queue, equirect, options, None)?;
        Ok((
            FilteredEnvironment::new(env, &ctx.device, equirect.width),
            index,
        ))
    }
}

impl FilteredEnvironment {
    pub(crate) fn new(env: Environment, device: &wgpu::Device, width: u32) -> Self {
        let size = env_size_for(width, device.limits().max_texture_dimension_2d);
        let prefilter = size.min(MAX_PREFILTER_SIZE);
        let gpu_bytes = cube_bytes(size, mip_count(size, size))
            + cube_bytes(prefilter, env.prefiltered_mips)
            + cube_bytes(IRRADIANCE_SIZE, 1);
        Self { env, gpu_bytes }
    }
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
    cube_mip_layout: wgpu::BindGroupLayout,
    cube_mip_pipeline: wgpu::ComputePipeline,
    convolve_layout: wgpu::BindGroupLayout,
    /// `ibl_face` uniforms: the face index of each per-face dispatch.
    face_params: [wgpu::Buffer; 6],
    irradiance_pipeline: wgpu::ComputePipeline,
    prefilter_pipeline: wgpu::ComputePipeline,
    sampler: wgpu::Sampler,
    /// The split-sum and LTC tables (copied into the light texture array by
    /// `Renderer::set_light_textures`).
    pub brdf_lut: wgpu::Texture,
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

/// A 2D storage view of one `face` of mip `mip` of a cube (or staging) texture.
fn face_view(texture: &wgpu::Texture, mip: u32, face: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("cube face view"),
        dimension: Some(wgpu::TextureViewDimension::D2),
        base_mip_level: mip,
        mip_level_count: Some(1),
        base_array_layer: face,
        array_layer_count: Some(1),
        ..Default::default()
    })
}

/// One level of the mip chain's staging: six `size`² faces in a 2D array (with a spare layer,
/// so OpenGL makes it an array rather than a cube map, see `gpu_util::array_layers`).
fn stage_texture(device: &wgpu::Device, size: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("cube mip staging"),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: gpu_util::array_layers(6, true),
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HDR_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
        view_formats: &[],
    })
}

fn view_entry(binding: u32, view: &wgpu::TextureView) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: wgpu::BindingResource::TextureView(view),
    }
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
        let face_entry = gpu_util::uniform_entry(15, cs, false);
        let d2 = wgpu::TextureViewDimension::D2;
        let equirect_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ibl equirect layout"),
            entries: &[
                gpu_util::float_texture(0, cs, false),
                storage_texture_entry(1, d2),
                storage_texture_entry(2, d2),
                face_entry,
            ],
        });
        // Capture faces -> cube (probes) and staging level -> next cube mip share a layout.
        let array_source_layout = |label| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries: &[
                    gpu_util::texture_entry(
                        0,
                        cs,
                        wgpu::TextureSampleType::Float { filterable: false },
                        wgpu::TextureViewDimension::D2Array,
                    ),
                    storage_texture_entry(1, d2),
                    storage_texture_entry(2, d2),
                    face_entry,
                ],
            })
        };
        let faces_layout = array_source_layout("ibl faces layout");
        let cube_mip_layout = array_source_layout("ibl cube mip layout");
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
                storage_texture_entry(2, d2),
                gpu_util::uniform_entry(3, cs, false),
                face_entry,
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
        let cube_mip_module = shader(
            device,
            "ibl cube mip",
            &[src::IBL_COMMON, src::IBL_CUBE_MIP],
        );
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
        let cube_mip_pipeline = compute_pipeline(
            device,
            "ibl cube mip pipeline",
            &layout(device, "ibl cube mip pl", &[&cube_mip_layout]),
            &cube_mip_module,
            "cs_cube_mip",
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

        // BRDF LUT (environment independent, computed once): layer 0 the split-sum table,
        // layers 1 and 2 the area lights' LTC tables (see `ltc.rs`), uploaded.
        let lut = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("brdf lut"),
            size: wgpu::Extent3d {
                width: BRDF_LUT_SIZE,
                height: BRDF_LUT_SIZE,
                depth_or_array_layers: BRDF_LUT_LAYERS,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HDR_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        for (i, layer) in crate::ltc::ltc_layers(BRDF_LUT_SIZE).iter().enumerate() {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &lut,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: i as u32 + 1,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(layer),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(BRDF_LUT_SIZE * 8),
                    rows_per_image: Some(BRDF_LUT_SIZE),
                },
                wgpu::Extent3d {
                    width: BRDF_LUT_SIZE,
                    height: BRDF_LUT_SIZE,
                    depth_or_array_layers: 1,
                },
            );
        }
        let brdf_lut_view = lut.create_view(&wgpu::TextureViewDescriptor {
            label: Some("brdf lut layers"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let split_sum_view = lut.create_view(&wgpu::TextureViewDescriptor {
            label: Some("brdf lut split sum"),
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_array_layer: 0,
            array_layer_count: Some(1),
            ..Default::default()
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("brdf lut bind group"),
            layout: &brdf_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&split_sum_view),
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
            cube_mip_layout,
            cube_mip_pipeline,
            convolve_layout,
            face_params: std::array::from_fn(|face| {
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("ibl face"),
                    contents: bytemuck::bytes_of(&[face as u32, 0, 0, 0]),
                    usage: wgpu::BufferUsages::UNIFORM,
                })
            }),
            irradiance_pipeline,
            prefilter_pipeline,
            sampler,
            brdf_lut: lut,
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
        Ok(self
            .generate_sized(device, queue, equirect, options, None)?
            .0)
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
            self.fill_cube(
                device,
                &mut pass,
                (&self.faces_pipeline, &self.faces_layout),
                &faces_view,
                (&env, size, env_mips),
            );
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

    /// The `ibl_face` uniform binding of `face`'s dispatches.
    fn face_entry(&self, face: u32) -> wgpu::BindGroupEntry<'_> {
        wgpu::BindGroupEntry {
            binding: 15,
            resource: self.face_params[face as usize].as_entire_binding(),
        }
    }

    /// Fills every mip of `cube` (`size`², `mips` levels): mip 0 from `source` with `first`
    /// (the panorama or the probe faces), then each level as the 2x2 box average of the one
    /// above, read from that level's staging copy (see the module docs).
    fn fill_cube(
        &self,
        device: &wgpu::Device,
        pass: &mut wgpu::ComputePass<'_>,
        (first, first_layout): (&wgpu::ComputePipeline, &wgpu::BindGroupLayout),
        source: &wgpu::TextureView,
        (cube, size, mips): (&wgpu::Texture, u32, u32),
    ) {
        let mut stage = stage_texture(device, size);
        pass.set_pipeline(first);
        for face in 0..6 {
            let (out, next) = (face_view(cube, 0, face), face_view(&stage, 0, face));
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("env face bind group"),
                layout: first_layout,
                entries: &[
                    view_entry(0, source),
                    view_entry(1, &out),
                    view_entry(2, &next),
                    self.face_entry(face),
                ],
            });
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(groups(size), groups(size), 1);
        }
        pass.set_pipeline(&self.cube_mip_pipeline);
        for mip in 1..mips {
            let level = (size >> mip).max(1);
            let next_stage = stage_texture(device, level);
            let src = stage.create_view(&wgpu::TextureViewDescriptor {
                label: Some("cube mip source"),
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            });
            for face in 0..6 {
                let (out, next) = (face_view(cube, mip, face), face_view(&next_stage, 0, face));
                let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("env downsample bind group"),
                    layout: &self.cube_mip_layout,
                    entries: &[
                        view_entry(0, &src),
                        view_entry(1, &out),
                        view_entry(2, &next),
                        self.face_entry(face),
                    ],
                });
                pass.set_bind_group(0, &bg, &[]);
                pass.dispatch_workgroups(groups(level), groups(level), 1);
            }
            stage = next_stage;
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
        // One parameter buffer per convolution, one bind group per face it writes.
        let convolve = |pass: &mut wgpu::ComputePass<'_>,
                        target: &wgpu::Texture,
                        (mip, size): (u32, u32),
                        roughness: f32,
                        samples: u32| {
            let params = ConvolveParams {
                params: [roughness, env_size as f32, samples as f32, env_mips as f32],
                limits: [max_radiance, 0.0, 0.0, 0.0],
            };
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("ibl convolve params"),
                contents: bytemuck::bytes_of(&params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            for face in 0..6 {
                let out = face_view(target, mip, face);
                let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("ibl convolve bind group"),
                    layout: &self.convolve_layout,
                    entries: &[
                        view_entry(0, env_view),
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                        view_entry(2, &out),
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: buffer.as_entire_binding(),
                        },
                        self.face_entry(face),
                    ],
                });
                pass.set_bind_group(0, &bg, &[]);
                pass.dispatch_workgroups(groups(size), groups(size), 1);
            }
        };
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("ibl convolution pass"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.irradiance_pipeline);
        convolve(
            &mut pass,
            &irradiance,
            (0, IRRADIANCE_SIZE),
            0.0,
            IRRADIANCE_SAMPLES,
        );

        pass.set_pipeline(&self.prefilter_pipeline);
        for mip in 0..prefiltered_mips {
            let roughness = if prefiltered_mips > 1 {
                mip as f32 / (prefiltered_mips - 1) as f32
            } else {
                0.0
            };
            let size = (prefilter_size >> mip).max(1);
            convolve(
                &mut pass,
                &prefiltered,
                (mip, size),
                roughness,
                PREFILTER_SAMPLES,
            );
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
    ) -> Result<(Environment, wgpu::SubmissionIndex), RenderError> {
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
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("ibl environment pass"),
                timestamp_writes: None,
            });
            self.fill_cube(
                device,
                &mut pass,
                (&self.equirect_pipeline, &self.equirect_layout),
                &source_view,
                (&env, env_size, env_mips),
            );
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
        let index = queue.submit([encoder.finish()]);

        Ok((
            Environment {
                env_view,
                irradiance_view: cube_view(&irradiance),
                prefiltered_view: cube_view(&prefiltered),
                prefiltered_mips: prefilter.1,
            },
            index,
        ))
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

    /// Half floats of every face of mip `mip` of a `size`² cube.
    fn read_cube(ctx: &crate::GpuContext, cube: &wgpu::Texture, mip: u32, size: u32) -> Vec<f32> {
        let row = (size * 8).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * size * 6),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = ctx.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: cube,
                mip_level: mip,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(size),
                },
            },
            wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 6,
            },
        );
        ctx.queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        ctx.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let data = buffer.slice(..).get_mapped_range().unwrap().to_vec();
        let halves: &[u16] = bytemuck::cast_slice(&data);
        let row_halves = (row / 2) as usize;
        let mut out = Vec::new();
        for r in 0..(size * 6) as usize {
            for x in 0..(size * 4) as usize {
                out.push(half_to_f32(halves[r * row_halves + x]));
            }
        }
        out
    }

    fn half_to_f32(h: u16) -> f32 {
        let exp = i32::from((h >> 10) & 0x1f);
        let mantissa = f32::from(h & 0x3ff);
        let magnitude = if exp == 0 {
            mantissa * 2f32.powi(-24)
        } else {
            (1.0 + mantissa / 1024.0) * 2f32.powi(exp - 15)
        };
        if h & 0x8000 != 0 {
            -magnitude
        } else {
            magnitude
        }
    }

    /// White furnace: a constant environment must come out as the same constant in every
    /// face of the irradiance cube and every mip of the prefiltered cube. Covers the per-face
    /// writes, the staged mip chain and both estimators.
    #[test]
    fn a_constant_environment_filters_to_the_same_constant() {
        let Ok(ctx) = crate::GpuContext::new_headless() else {
            log::warn!("no GPU adapter: skipping");
            return;
        };
        let device = &ctx.device;
        let ibl = IblGenerator::new(device, &ctx.queue);
        let size = 32;
        let faces = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: gpu_util::array_layers(6, true),
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HDR_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // 2.0 in half floats, alpha 1.
        let texel = [0x4000u16, 0x4000, 0x4000, 0x3c00];
        let pixels: Vec<u16> = texel.repeat((size * size * 6) as usize);
        ctx.queue.write_texture(
            faces.as_image_copy(),
            bytemuck::cast_slice(&pixels),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size * 8),
                rows_per_image: Some(size),
            },
            wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 6,
            },
        );
        let maps = ibl.generate_probe(device, &ctx.queue, &faces, size);
        let check = |what: &str, values: Vec<f32>| {
            for (i, v) in values.iter().enumerate() {
                let want = if i % 4 == 3 { 1.0 } else { 2.0 };
                assert!(
                    (v - want).abs() < 0.03,
                    "{what}: value {i} is {v}, want {want}"
                );
            }
        };
        check(
            "irradiance",
            read_cube(&ctx, &maps.irradiance_texture, 0, IRRADIANCE_SIZE),
        );
        for mip in 0..PROBE_PREFILTER_MIPS {
            check(
                &format!("prefiltered mip {mip}"),
                read_cube(
                    &ctx,
                    &maps.prefiltered_texture,
                    mip,
                    PROBE_PREFILTER_SIZE >> mip,
                ),
            );
        }
    }
}
