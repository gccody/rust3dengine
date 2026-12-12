//! Size- and settings-dependent GPU resources, recreated lazily when they change.
//!
//! With MSAA the prepass and forward pass render into multisampled depth, normal and HDR
//! targets; the HDR target resolves in hardware at the end of the forward pass, and a small
//! fullscreen pass resolves depth and normals (nearest sample) into the single-sample targets
//! that SSAO, the blur, eye adaptation, debug lines and the wireframe overlay read. Without
//! MSAA those single-sample targets are rendered directly.

use crate::gpu_util::{
    AO_FORMAT, AO_INPUT_FORMAT, DEPTH_FORMAT, DOF_TILE, DOF_TILE_FORMAT, HDR_FORMAT, LDR_FORMAT,
    NORMAL_FORMAT, SHADOW_FORMAT,
};
use crate::pipelines::{Pipelines, Samplers};
use crate::uniforms::bloom_mip_count;

/// Maximum number of bloom mip levels.
const BLOOM_MAX_MIPS: u32 = 6;

fn target(
    device: &wgpu::Device,
    label: &str,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    mips: u32,
    samples: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips,
        sample_count: samples,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

/// [`bind_group`] with further entries at explicit bindings.
pub(crate) fn bind_group_with(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::BindGroupLayout,
    resources: &[wgpu::BindingResource<'_>],
    extra: &[(u32, wgpu::BindingResource<'_>)],
) -> wgpu::BindGroup {
    let entries: Vec<wgpu::BindGroupEntry<'_>> = resources
        .iter()
        .enumerate()
        .map(|(i, r)| (i as u32, r))
        .chain(extra.iter().map(|(i, r)| (*i, r)))
        .map(|(binding, r)| wgpu::BindGroupEntry {
            binding,
            resource: r.clone(),
        })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &entries,
    })
}

pub(crate) fn bind_group(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::BindGroupLayout,
    resources: &[wgpu::BindingResource<'_>],
) -> wgpu::BindGroup {
    let entries: Vec<wgpu::BindGroupEntry<'_>> = resources
        .iter()
        .enumerate()
        .map(|(i, r)| wgpu::BindGroupEntry {
            binding: i as u32,
            resource: r.clone(),
        })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &entries,
    })
}

/// Bloom mip chain (half resolution) with per-pass bind groups.
#[derive(Debug)]
pub(crate) struct BloomChain {
    pub mip_views: Vec<wgpu::TextureView>,
    /// Prefilter reads the HDR target.
    pub prefilter_group: wgpu::BindGroup,
    /// `mip_groups[i]` reads mip `i`.
    pub mip_groups: Vec<wgpu::BindGroup>,
}

/// Multisampled render targets (MSAA on).
#[derive(Debug)]
pub(crate) struct MsaaTargets {
    pub depth_view: wgpu::TextureView,
    pub normal_view: wgpu::TextureView,
    pub hdr_view: wgpu::TextureView,
    /// Reads the multisampled depth and normals for the resolve pass.
    pub resolve_group: wgpu::BindGroup,
}

/// Screen-size dependent render targets.
#[derive(Debug)]
pub(crate) struct Targets {
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    /// Single-sample (resolved with MSAA) scene depth.
    pub depth_view: wgpu::TextureView,
    /// Single-sample (resolved with MSAA) view-space normals.
    pub normal_view: wgpu::TextureView,
    /// Single-sample (resolve target with MSAA) HDR scene color.
    pub hdr_view: wgpu::TextureView,
    pub msaa: Option<MsaaTargets>,
    /// Half-resolution packed normal + linear depth read by the SSAO passes.
    pub ao_input_view: wgpu::TextureView,
    pub ao_raw_view: wgpu::TextureView,
    pub ao_tmp_view: wgpu::TextureView,
    pub ao_view: wgpu::TextureView,
    pub bloom: Option<BloomChain>,
    pub ssao_prepare_group: wgpu::BindGroup,
    pub ssao_group: wgpu::BindGroup,
    pub blur_h_group: wgpu::BindGroup,
    pub blur_v_group: wgpu::BindGroup,
    pub exposure_group: wgpu::BindGroup,
    /// Tonemapped image (sRGB encoded) consumed by FXAA.
    pub ldr_view: wgpu::TextureView,
    pub fxaa_group: wgpu::BindGroup,
    /// Depth-of-field targets, created the first time a frame uses the effect.
    pub dof: Option<DofTargets>,
    /// Reads the scene depth (the multisampled depth with MSAA) for the particle depth
    /// copy (see [`ParticleDepth`]).
    pub particle_depth_group: wgpu::BindGroup,
    /// The soft-particle depth copy, created the first time a frame draws particles.
    pub particle_depth: Option<ParticleDepth>,
    /// Screen-effect targets (reflections, volumetric fog), created the first time a
    /// frame uses one of them.
    pub fx: Option<FxTargets>,
}

/// The scene depth as the particle pass samples it for the soft fade: an `R32Float` copy
/// (each pixel's farthest sample with MSAA) written by a fullscreen pass right before the
/// particle pass, or `R16Float` where 32-bit float colour targets are not renderable
/// (OpenGL ES and GL drivers without `EXT_color_buffer_float`; half floats keep about
/// 0.1 % relative precision, ample for a fade over a few centimetres).
///
/// The particle pass cannot sample the depth texture it tests against: wgpu records a
/// read-only depth attachment with a *store* operation, which Vulkan's synchronisation
/// validation reports as a write racing the sampled reads (SYNC-HAZARD-WRITE-AFTER-WRITE).
/// With the copy, the depth attachment is an ordinary load/store attachment that no
/// shader reads.
#[derive(Debug)]
pub(crate) struct ParticleDepth {
    pub view: wgpu::TextureView,
    /// Group 3 of the particle pipelines.
    pub group: wgpu::BindGroup,
}

impl ParticleDepth {
    /// Format of the copy on `adapter`.
    pub fn format(adapter: &wgpu::Adapter) -> wgpu::TextureFormat {
        Self::format_for(
            adapter
                .get_texture_format_features(wgpu::TextureFormat::R32Float)
                .allowed_usages,
        )
    }

    /// `R32Float` when its `usages` allow rendering, `R16Float` otherwise.
    fn format_for(usages: wgpu::TextureUsages) -> wgpu::TextureFormat {
        if usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT) {
            wgpu::TextureFormat::R32Float
        } else {
            wgpu::TextureFormat::R16Float
        }
    }

    pub fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        size: (u32, u32),
        format: wgpu::TextureFormat,
    ) -> Self {
        let view = target(device, "particle scene depth", size, format, 1, 1)
            .create_view(&wgpu::TextureViewDescriptor::default());
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("particle scene depth group"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        Self { view, group }
    }
}

/// Size-dependent targets of the screen effects (see `renderer/screen_fx.rs`).
#[derive(Debug)]
pub(crate) struct FxTargets {
    /// Linear view depth of the frame: a storage buffer of one `f32` per pixel, row by row
    /// (the forward pass reads it without using a sampled-texture slot).
    pub linear_depth: wgpu::Buffer,
    /// Reads the single-sample depth and writes `linear_depth` (the linear depth pass).
    pub linear_group: wgpu::BindGroup,
    /// The previous frame's HDR image (reflections and screen-space GI).
    pub history: Option<HistoryChain>,
    /// The fog composite's group and the serial of the fog volume it binds.
    pub composite: Option<(u64, wgpu::BindGroup)>,
    /// Screen-space GI's buffers (while a frame uses it; they read `history`).
    pub ssgi: Option<crate::renderer::SsgiTargets>,
}

/// The reflection history: a mip chain blitted from the HDR target every frame.
#[derive(Debug)]
pub(crate) struct HistoryChain {
    /// All mips (bound in the lighting group).
    pub view: wgpu::TextureView,
    /// One view per mip (blit targets).
    pub mip_views: Vec<wgpu::TextureView>,
    /// Reads the HDR target (mip 0's source).
    pub source_group: wgpu::BindGroup,
    /// `mip_groups[i]` reads mip `i` (mip `i + 1`'s source).
    pub mip_groups: Vec<wgpu::BindGroup>,
    pub mips: u32,
}

/// Shared buffers and views referenced by size-dependent bind groups.
pub(crate) struct TargetBuffers<'a> {
    pub ssao: &'a wgpu::Buffer,
    pub bloom: &'a wgpu::Buffer,
    pub exposure_params: &'a wgpu::Buffer,
    pub exposure_state: &'a wgpu::Buffer,
}

/// Depth-of-field targets: the HDR output (read by the tonemap pass instead of the scene
/// color) and two tile-resolution images of the near-field circle of confusion.
#[derive(Debug)]
pub(crate) struct DofTargets {
    pub view: wgpu::TextureView,
    pub tile_view: wgpu::TextureView,
    pub dilated_view: wgpu::TextureView,
    /// Tile pass (reads depth), dilate pass (reads `tile_view`), gather (reads
    /// `dilated_view`).
    pub tile_group: wgpu::BindGroup,
    pub dilate_group: wgpu::BindGroup,
    pub gather_group: wgpu::BindGroup,
}

impl DofTargets {
    /// Targets for `targets`' size, bound to the parameters in `params`.
    pub(crate) fn new(
        device: &wgpu::Device,
        pipelines: &Pipelines,
        targets: &Targets,
        params: &wgpu::Buffer,
    ) -> Self {
        let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
        let size = (targets.width, targets.height);
        let tiles = (size.0.div_ceil(DOF_TILE), size.1.div_ceil(DOF_TILE));
        let out = view(&target(
            device,
            "depth of field target",
            size,
            HDR_FORMAT,
            1,
            1,
        ));
        let tile_view = view(&target(
            device,
            "depth of field tiles",
            tiles,
            DOF_TILE_FORMAT,
            1,
            1,
        ));
        let dilated_view = view(&target(
            device,
            "depth of field dilated tiles",
            tiles,
            DOF_TILE_FORMAT,
            1,
            1,
        ));
        let group = |label: &str, tiles: &wgpu::TextureView| {
            bind_group(
                device,
                label,
                &pipelines.dof_layout,
                &[
                    wgpu::BindingResource::TextureView(&targets.hdr_view),
                    wgpu::BindingResource::TextureView(&targets.depth_view),
                    params.as_entire_binding(),
                    wgpu::BindingResource::TextureView(tiles),
                ],
            )
        };
        Self {
            // The tile pass writes `tile_view`; it binds the dilated image, which it ignores.
            tile_group: group("depth of field tile bind group", &dilated_view),
            dilate_group: group("depth of field dilate bind group", &tile_view),
            gather_group: group("depth of field bind group", &dilated_view),
            view: out,
            tile_view,
            dilated_view,
        }
    }
}

impl Targets {
    pub(crate) fn new(
        device: &wgpu::Device,
        pipelines: &Pipelines,
        samplers: &Samplers,
        buffers: &TargetBuffers<'_>,
        size: (u32, u32),
        samples: u32,
    ) -> Self {
        let (width, height) = size;
        let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
        let depth = view(&target(device, "depth target", size, DEPTH_FORMAT, 1, 1));
        let normal = view(&target(device, "normal target", size, NORMAL_FORMAT, 1, 1));
        let hdr = view(&target(device, "hdr target", size, HDR_FORMAT, 1, 1));
        // Occlusion is computed and blurred horizontally at half resolution; the vertical blur
        // writes the full-resolution result, upsampling with depth- and normal-aware weights.
        let half = (width.div_ceil(2).max(1), height.div_ceil(2).max(1));
        let ao_input = view(&target(
            device,
            "ssao input target",
            half,
            AO_INPUT_FORMAT,
            1,
            1,
        ));
        let ao_raw = view(&target(device, "ssao raw target", half, AO_FORMAT, 1, 1));
        let ao_tmp = view(&target(device, "ssao blur target", half, AO_FORMAT, 1, 1));
        let ao = view(&target(device, "ssao target", size, AO_FORMAT, 1, 1));

        let msaa = (samples > 1).then(|| {
            let depth_view = view(&target(
                device,
                "msaa depth",
                size,
                DEPTH_FORMAT,
                1,
                samples,
            ));
            let normal_view = view(&target(
                device,
                "msaa normals",
                size,
                NORMAL_FORMAT,
                1,
                samples,
            ));
            let hdr_view = view(&target(device, "msaa hdr", size, HDR_FORMAT, 1, samples));
            let resolve_group = bind_group(
                device,
                "msaa resolve bind group",
                &pipelines.resolve_layout,
                &[
                    wgpu::BindingResource::TextureView(&depth_view),
                    wgpu::BindingResource::TextureView(&normal_view),
                ],
            );
            MsaaTargets {
                depth_view,
                normal_view,
                hdr_view,
                resolve_group,
            }
        });

        let ssao_prepare_group = bind_group(
            device,
            "ssao prepare bind group",
            &pipelines.ssao_layout,
            &[
                buffers.ssao.as_entire_binding(),
                wgpu::BindingResource::TextureView(&depth),
                wgpu::BindingResource::TextureView(&normal),
            ],
        );
        let ssao_group = bind_group(
            device,
            "ssao bind group",
            &pipelines.ssao_sample_layout,
            &[
                buffers.ssao.as_entire_binding(),
                wgpu::BindingResource::TextureView(&ao_input),
            ],
        );
        let blur = |source: &wgpu::TextureView| {
            bind_group(
                device,
                "ssao blur bind group",
                &pipelines.blur_layout,
                &[
                    wgpu::BindingResource::TextureView(source),
                    wgpu::BindingResource::TextureView(&ao_input),
                    buffers.ssao.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&depth),
                    wgpu::BindingResource::TextureView(&normal),
                ],
            )
        };
        let blur_h_group = blur(&ao_raw);
        let blur_v_group = blur(&ao_tmp);
        let exposure_group = bind_group(
            device,
            "eye adaptation bind group",
            &pipelines.exposure_layout,
            &[
                wgpu::BindingResource::TextureView(&hdr),
                buffers.exposure_params.as_entire_binding(),
                buffers.exposure_state.as_entire_binding(),
            ],
        );

        let bloom_mips = bloom_mip_count(width, height, BLOOM_MAX_MIPS);
        let bloom = (bloom_mips > 0).then(|| {
            let texture = target(
                device,
                "bloom chain",
                (width / 2, height / 2),
                HDR_FORMAT,
                bloom_mips,
                1,
            );
            let mip_views: Vec<wgpu::TextureView> = (0..bloom_mips)
                .map(|mip| {
                    texture.create_view(&wgpu::TextureViewDescriptor {
                        label: Some("bloom mip"),
                        base_mip_level: mip,
                        mip_level_count: Some(1),
                        ..Default::default()
                    })
                })
                .collect();
            let source = |view: &wgpu::TextureView| {
                bind_group(
                    device,
                    "bloom bind group",
                    &pipelines.bloom_layout,
                    &[
                        wgpu::BindingResource::TextureView(view),
                        wgpu::BindingResource::Sampler(&samplers.linear_clamp),
                        buffers.bloom.as_entire_binding(),
                        buffers.exposure_state.as_entire_binding(),
                    ],
                )
            };
            let prefilter_group = source(&hdr);
            let mip_groups = mip_views.iter().map(source).collect();
            BloomChain {
                mip_views,
                prefilter_group,
                mip_groups,
            }
        });

        let ldr_view = view(&target(device, "ldr target", size, LDR_FORMAT, 1, 1));
        let fxaa_group = bind_group(
            device,
            "fxaa bind group",
            &pipelines.fxaa_layout,
            &[
                wgpu::BindingResource::TextureView(&ldr_view),
                wgpu::BindingResource::Sampler(&samplers.linear_clamp),
            ],
        );

        let (particle_layout, particle_depth) = match &msaa {
            Some(ms) => (&pipelines.particle_depth_ms_layout, &ms.depth_view),
            None => (&pipelines.particle_depth_layout, &depth),
        };
        let particle_depth_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("particle depth bind group"),
            layout: particle_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(particle_depth),
            }],
        });

        Self {
            width,
            height,
            samples,
            dof: None,
            fx: None,
            particle_depth_group,
            particle_depth: None,
            depth_view: depth,
            normal_view: normal,
            hdr_view: hdr,
            msaa,
            ao_input_view: ao_input,
            ao_raw_view: ao_raw,
            ao_tmp_view: ao_tmp,
            ao_view: ao,
            bloom,
            ssao_prepare_group,
            ssao_group,
            blur_h_group,
            blur_v_group,
            exposure_group,
            ldr_view,
            fxaa_group,
        }
    }

    /// The bloom source of the tonemap pass (black without a bloom chain).
    pub(crate) fn bloom_source<'a>(
        &'a self,
        black: &'a wgpu::TextureView,
    ) -> &'a wgpu::TextureView {
        self.bloom.as_ref().map_or(black, |b| &b.mip_views[0])
    }
}

/// Cascaded shadow map depth array.
#[derive(Debug)]
pub(crate) struct ShadowMap {
    pub resolution: u32,
    pub cascades: u32,
    pub array_view: wgpu::TextureView,
    pub layer_views: Vec<wgpu::TextureView>,
}

impl ShadowMap {
    pub(crate) fn new(device: &wgpu::Device, resolution: u32, cascades: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cascaded shadow map"),
            size: wgpu::Extent3d {
                width: resolution,
                height: resolution,
                depth_or_array_layers: crate::gpu_util::array_layers(cascades, true),
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SHADOW_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let array_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("shadow map array view"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let layer_views = (0..cascades)
            .map(|layer| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("shadow cascade view"),
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        Self {
            resolution,
            cascades,
            array_view,
            layer_views,
        }
    }
}

/// Depth atlas for point and spot light shadows. A 1×1 placeholder is used until a frame
/// actually has a shadowed local light, so scenes without them pay no memory.
#[derive(Debug)]
pub(crate) struct ShadowAtlas {
    pub size: u32,
    pub view: wgpu::TextureView,
}

impl ShadowAtlas {
    pub(crate) fn new(device: &wgpu::Device, size: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("local shadow atlas"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SHADOW_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        Self {
            size,
            view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
        }
    }
}

/// Offscreen color target plus readback buffer for [`crate::Renderer::render_to_rgba`].
#[derive(Debug)]
pub(crate) struct Readback {
    pub width: u32,
    pub height: u32,
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub buffer: wgpu::Buffer,
    pub padded_row: u32,
}

impl Readback {
    pub(crate) const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

    pub(crate) fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("readback target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: Self::FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let padded_row = crate::uniforms::padded_bytes_per_row(width, 4);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback buffer"),
            size: u64::from(padded_row) * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            width,
            height,
            texture,
            view,
            buffer,
            padded_row,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ParticleDepth;

    #[test]
    fn particle_depth_falls_back_to_half_floats_where_floats_are_not_renderable() {
        let all = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT;
        assert_eq!(
            ParticleDepth::format_for(all),
            wgpu::TextureFormat::R32Float
        );
        // OpenGL ES without `EXT_color_buffer_float` samples but cannot render R32Float.
        assert_eq!(
            ParticleDepth::format_for(wgpu::TextureUsages::TEXTURE_BINDING),
            wgpu::TextureFormat::R16Float
        );
    }
}
