//! Size- and settings-dependent GPU resources, recreated lazily when they change.

use crate::gpu_util::{AO_FORMAT, DEPTH_FORMAT, HDR_FORMAT, LDR_FORMAT, NORMAL_FORMAT};
use crate::pipelines::{Pipelines, Samplers};
use crate::uniforms::bloom_mip_count;

/// Maximum number of bloom mip levels.
const BLOOM_MAX_MIPS: u32 = 6;

fn target(
    device: &wgpu::Device,
    label: &str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    mips: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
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
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

fn bind_group(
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
    /// `down_groups[i]` reads mip `i` (used to render mip `i + 1`).
    pub mip_groups: Vec<wgpu::BindGroup>,
}

/// Screen-size dependent render targets.
#[derive(Debug)]
pub(crate) struct Targets {
    pub width: u32,
    pub height: u32,
    pub depth_view: wgpu::TextureView,
    pub normal_view: wgpu::TextureView,
    pub hdr_view: wgpu::TextureView,
    pub ao_raw_view: wgpu::TextureView,
    pub ao_view: wgpu::TextureView,
    pub bloom: Option<BloomChain>,
    pub ssao_group: wgpu::BindGroup,
    pub blur_group: wgpu::BindGroup,
    pub tonemap_group: wgpu::BindGroup,
    /// Tonemapped image (sRGB encoded) consumed by FXAA.
    pub ldr_view: wgpu::TextureView,
    pub fxaa_group: wgpu::BindGroup,
}

/// Shared uniform buffers referenced by size-dependent bind groups.
pub(crate) struct TargetBuffers<'a> {
    pub ssao: &'a wgpu::Buffer,
    pub bloom: &'a wgpu::Buffer,
    pub tonemap: &'a wgpu::Buffer,
    pub noise_view: &'a wgpu::TextureView,
    pub black_view: &'a wgpu::TextureView,
}

impl Targets {
    pub(crate) fn new(
        device: &wgpu::Device,
        pipelines: &Pipelines,
        samplers: &Samplers,
        buffers: &TargetBuffers<'_>,
        width: u32,
        height: u32,
    ) -> Self {
        let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
        let depth = target(device, "depth target", width, height, DEPTH_FORMAT, 1);
        let normal = target(device, "normal target", width, height, NORMAL_FORMAT, 1);
        let hdr = target(device, "hdr target", width, height, HDR_FORMAT, 1);
        let ao_raw = target(device, "ssao raw target", width, height, AO_FORMAT, 1);
        let ao = target(device, "ssao target", width, height, AO_FORMAT, 1);
        let (depth_view, normal_view, hdr_view, ao_raw_view, ao_view) = (
            view(&depth),
            view(&normal),
            view(&hdr),
            view(&ao_raw),
            view(&ao),
        );

        let ssao_group = bind_group(
            device,
            "ssao bind group",
            &pipelines.ssao_layout,
            &[
                buffers.ssao.as_entire_binding(),
                wgpu::BindingResource::TextureView(&depth_view),
                wgpu::BindingResource::TextureView(&normal_view),
                wgpu::BindingResource::TextureView(buffers.noise_view),
            ],
        );
        let blur_group = bind_group(
            device,
            "ssao blur bind group",
            &pipelines.blur_layout,
            &[
                wgpu::BindingResource::TextureView(&ao_raw_view),
                wgpu::BindingResource::TextureView(&depth_view),
                buffers.ssao.as_entire_binding(),
            ],
        );

        let bloom_mips = bloom_mip_count(width, height, BLOOM_MAX_MIPS);
        let bloom = (bloom_mips > 0).then(|| {
            let texture = target(
                device,
                "bloom chain",
                width / 2,
                height / 2,
                HDR_FORMAT,
                bloom_mips,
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
                    ],
                )
            };
            let prefilter_group = source(&hdr_view);
            let mip_groups = mip_views.iter().map(source).collect();
            BloomChain {
                mip_views,
                prefilter_group,
                mip_groups,
            }
        });

        let bloom_source = bloom
            .as_ref()
            .map_or(buffers.black_view, |b| &b.mip_views[0]);
        let tonemap_group = bind_group(
            device,
            "tonemap bind group",
            &pipelines.tonemap_layout,
            &[
                wgpu::BindingResource::TextureView(&hdr_view),
                wgpu::BindingResource::TextureView(bloom_source),
                wgpu::BindingResource::Sampler(&samplers.linear_clamp),
                buffers.tonemap.as_entire_binding(),
            ],
        );

        let ldr = target(device, "ldr target", width, height, LDR_FORMAT, 1);
        let ldr_view = view(&ldr);
        let fxaa_group = bind_group(
            device,
            "fxaa bind group",
            &pipelines.fxaa_layout,
            &[
                wgpu::BindingResource::TextureView(&ldr_view),
                wgpu::BindingResource::Sampler(&samplers.linear_clamp),
            ],
        );

        Self {
            width,
            height,
            ldr_view,
            fxaa_group,
            depth_view,
            normal_view,
            hdr_view,
            ao_raw_view,
            ao_view,
            bloom,
            ssao_group,
            blur_group,
            tonemap_group,
        }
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
                depth_or_array_layers: cascades,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let array_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("shadow map array view"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            array_layer_count: Some(cascades),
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
