//! Bind group layouts and render pipelines.
//!
//! Every mesh pipeline exists in a rigid and a *deformed* flavour. Deformed pipelines read a
//! second vertex stream (joint indices and weights) and the morph-target deltas of the mesh
//! (bind group 3), and skin/morph the vertex in `vs_main_deformed` / `vs_shadow_deformed`
//! before the shared shading code runs, so skinned meshes get the same prepass, shadows,
//! transparency and culling variants as rigid ones. The deformed set is only created the first
//! time a frame contains a deformed draw.

use std::collections::HashMap;

use crate::gpu_util::{
    self, AO_FORMAT, DEPTH_FORMAT, FullscreenPipeline, HDR_FORMAT, NORMAL_FORMAT, float_texture,
    fullscreen_pipeline, layout, sampler_entry, shader, src, storage_entry, texture_entry,
    uniform_entry,
};
use crate::mesh::{SkinVertex, Vertex};
use crate::uniforms::LineVertex;

/// Fragment stage of a mesh pipeline: entry point, color target format (none for
/// depth-only passes) and blending.
#[derive(Clone, Copy)]
struct MeshFragment<'a> {
    entry: &'a str,
    format: Option<wgpu::TextureFormat>,
    blend: Option<wgpu::BlendState>,
}

/// Culling and front-face winding of a mesh pipeline.
type MeshRaster = (Option<wgpu::Face>, wgpu::FrontFace);

/// Mesh pipeline variants indexed by `double_sided | mirrored << 1`. Mirrored transforms
/// (negative determinant) flip the screen-space winding, so they use clockwise front faces;
/// this keeps back-face culling and `@builtin(front_facing)` correct.
const MESH_VARIANTS: [MeshRaster; 4] = [
    (Some(wgpu::Face::Back), wgpu::FrontFace::Ccw),
    (None, wgpu::FrontFace::Ccw),
    (Some(wgpu::Face::Back), wgpu::FrontFace::Cw),
    (None, wgpu::FrontFace::Cw),
];

const VS_FS: wgpu::ShaderStages = wgpu::ShaderStages::VERTEX_FRAGMENT;
const FS: wgpu::ShaderStages = wgpu::ShaderStages::FRAGMENT;

/// Per-output-format pipelines (tonemap + debug lines).
#[derive(Clone, Debug)]
pub(crate) struct OutputPipelines {
    pub tonemap: wgpu::RenderPipeline,
    pub lines_depth: wgpu::RenderPipeline,
    pub lines_overlay: wgpu::RenderPipeline,
    pub fxaa: wgpu::RenderPipeline,
}

/// The mesh pipelines of one vertex flavour (rigid or deformed).
#[derive(Debug)]
pub(crate) struct MeshPipelines {
    /// Indexed by [`crate::uniforms::Batch::variant`] (double sided, mirrored).
    pub prepass: [wgpu::RenderPipeline; 4],
    /// Prepass for alpha-masked materials (alpha test, needs the material group).
    pub prepass_mask: [wgpu::RenderPipeline; 4],
    pub main: [wgpu::RenderPipeline; 4],
    /// Alpha-blended materials (premultiplied, no depth writes).
    pub blend: [wgpu::RenderPipeline; 4],
    pub shadow: wgpu::RenderPipeline,
    /// Shadow casters with alpha-masked materials.
    pub shadow_mask: wgpu::RenderPipeline,
}

#[derive(Debug)]
pub(crate) struct Pipelines {
    pub view_layout: wgpu::BindGroupLayout,
    pub material_layout: wgpu::BindGroupLayout,
    pub lighting_layout: wgpu::BindGroupLayout,
    /// Group 3 of deformed pipelines: the mesh's morph-target deltas.
    pub deform_layout: wgpu::BindGroupLayout,
    pub sky_layout: wgpu::BindGroupLayout,
    pub ssao_layout: wgpu::BindGroupLayout,
    pub blur_layout: wgpu::BindGroupLayout,
    pub bloom_layout: wgpu::BindGroupLayout,
    pub tonemap_layout: wgpu::BindGroupLayout,
    pub fxaa_layout: wgpu::BindGroupLayout,

    /// Pipelines for rigid meshes.
    pub rigid: MeshPipelines,
    /// Pipelines for skinned / morphed meshes, created on first use.
    pub deformed: Option<MeshPipelines>,
    mesh_module: wgpu::ShaderModule,
    pub sky: wgpu::RenderPipeline,
    pub ssao: wgpu::RenderPipeline,
    pub ssao_blur: wgpu::RenderPipeline,
    pub bloom_prefilter: wgpu::RenderPipeline,
    pub bloom_downsample: wgpu::RenderPipeline,
    pub bloom_upsample: wgpu::RenderPipeline,

    tonemap_module: wgpu::ShaderModule,
    tonemap_pl: wgpu::PipelineLayout,
    fxaa_module: wgpu::ShaderModule,
    fxaa_pl: wgpu::PipelineLayout,
    lines_module: wgpu::ShaderModule,
    lines_pl: wgpu::PipelineLayout,
    outputs: HashMap<wgpu::TextureFormat, OutputPipelines>,
}

const VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x3,
    2 => Float32x2,
    3 => Float32x4,
    4 => Float32x4
];

const SKIN_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    5 => Uint16x4,
    6 => Float32x4
];

/// Culling and front-face winding of a mesh pipeline.
fn mesh_primitive((cull, front_face): MeshRaster) -> wgpu::PrimitiveState {
    wgpu::PrimitiveState {
        topology: wgpu::PrimitiveTopology::TriangleList,
        front_face,
        cull_mode: cull,
        ..Default::default()
    }
}

/// Bind group layouts the mesh pipelines are built from.
struct MeshLayouts<'a> {
    view: &'a wgpu::BindGroupLayout,
    material: &'a wgpu::BindGroupLayout,
    lighting: &'a wgpu::BindGroupLayout,
    deform: &'a wgpu::BindGroupLayout,
}

/// Builds every mesh pipeline of one vertex flavour.
fn mesh_pipelines(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layouts: &MeshLayouts<'_>,
    deformed: bool,
) -> MeshPipelines {
    let rigid_buffers = [Some(wgpu::VertexBufferLayout {
        array_stride: Vertex::STRIDE,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &VERTEX_ATTRIBUTES,
    })];
    let deformed_buffers = [
        rigid_buffers[0].clone(),
        Some(wgpu::VertexBufferLayout {
            array_stride: SkinVertex::STRIDE,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &SKIN_ATTRIBUTES,
        }),
    ];
    let buffers: &[Option<wgpu::VertexBufferLayout<'_>>] = if deformed {
        &deformed_buffers
    } else {
        &rigid_buffers
    };
    let (vs_main, vs_shadow) = if deformed {
        ("vs_main_deformed", "vs_shadow_deformed")
    } else {
        ("vs_main", "vs_shadow")
    };
    // Deformed pipelines add the morph-delta group at index 3 (unused groups stay empty).
    let pipeline_layout = |label: &str, groups: [Option<&wgpu::BindGroupLayout>; 3]| {
        let mut list: Vec<Option<&wgpu::BindGroupLayout>> = groups.to_vec();
        if deformed {
            list.push(Some(layouts.deform));
        }
        while list.last().is_some_and(Option::is_none) {
            list.pop();
        }
        device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: &list,
            immediate_size: 0,
        })
    };
    let depth_only_pl = pipeline_layout("depth-only pl", [Some(layouts.view), None, None]);
    let masked_pl = pipeline_layout(
        "masked depth pl",
        [Some(layouts.view), Some(layouts.material), None],
    );
    let main_pl = pipeline_layout(
        "main pl",
        [
            Some(layouts.view),
            Some(layouts.material),
            Some(layouts.lighting),
        ],
    );
    let mesh_pipeline = |label: &str,
                         pl: &wgpu::PipelineLayout,
                         fragment: Option<MeshFragment<'_>>,
                         depth: wgpu::DepthStencilState,
                         raster: MeshRaster,
                         vs: &str| {
        let targets: Vec<Option<wgpu::ColorTargetState>> = fragment
            .and_then(|f| f.format)
            .map(|format| {
                vec![Some(wgpu::ColorTargetState {
                    format,
                    blend: fragment.and_then(|f| f.blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })]
            })
            .unwrap_or_default();
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(pl),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some(vs),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers,
            },
            primitive: mesh_primitive(raster),
            depth_stencil: Some(depth),
            multisample: wgpu::MultisampleState::default(),
            fragment: fragment.map(|f| wgpu::FragmentState {
                module,
                entry_point: Some(f.entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &targets,
            }),
            multiview_mask: None,
            cache: None,
        })
    };
    let fragment = |entry, format, blend| {
        Some(MeshFragment {
            entry,
            format,
            blend,
        })
    };
    let reversed_write = depth_state(true, wgpu::CompareFunction::Greater);
    let reversed_test = depth_state(false, wgpu::CompareFunction::GreaterEqual);
    let prepass = MESH_VARIANTS.map(|raster| {
        mesh_pipeline(
            "prepass pipeline",
            &depth_only_pl,
            fragment("fs_prepass", Some(NORMAL_FORMAT), None),
            reversed_write.clone(),
            raster,
            vs_main,
        )
    });
    let prepass_mask = MESH_VARIANTS.map(|raster| {
        mesh_pipeline(
            "masked prepass pipeline",
            &masked_pl,
            fragment("fs_prepass_mask", Some(NORMAL_FORMAT), None),
            reversed_write.clone(),
            raster,
            vs_main,
        )
    });
    let main = MESH_VARIANTS.map(|raster| {
        mesh_pipeline(
            "pbr pipeline",
            &main_pl,
            fragment("fs_main", Some(HDR_FORMAT), None),
            reversed_test.clone(),
            raster,
            vs_main,
        )
    });
    // Premultiplied alpha; depth tested against the opaque scene, never written.
    let premultiplied = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
    };
    let blend = MESH_VARIANTS.map(|raster| {
        mesh_pipeline(
            "transparent pbr pipeline",
            &main_pl,
            fragment("fs_blend", Some(HDR_FORMAT), Some(premultiplied)),
            reversed_test.clone(),
            raster,
            vs_main,
        )
    });
    let mut shadow_depth = depth_state(true, wgpu::CompareFunction::LessEqual);
    shadow_depth.bias = wgpu::DepthBiasState {
        constant: 0,
        slope_scale: 1.5,
        clamp: 0.0,
    };
    // Shadow casters are rendered without culling, so the winding of mirrored transforms
    // is irrelevant here.
    let shadow = mesh_pipeline(
        "shadow pipeline",
        &depth_only_pl,
        None,
        shadow_depth.clone(),
        (None, wgpu::FrontFace::Ccw),
        vs_shadow,
    );
    let shadow_mask = mesh_pipeline(
        "masked shadow pipeline",
        &masked_pl,
        fragment("fs_shadow_mask", None, None),
        shadow_depth,
        (None, wgpu::FrontFace::Ccw),
        vs_main,
    );
    MeshPipelines {
        prepass,
        prepass_mask,
        main,
        blend,
        shadow,
        shadow_mask,
    }
}

const LINE_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x4
];

fn depth_state(write: bool, compare: wgpu::CompareFunction) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        depth_write_enabled: Some(write),
        depth_compare: Some(compare),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    }
}

impl Pipelines {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let view_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view layout"),
            entries: &[
                uniform_entry(0, VS_FS, true),
                storage_entry(1, VS_FS),
                storage_entry(2, wgpu::ShaderStages::VERTEX),
                // Joint palettes and morph weights of deformed draws.
                storage_entry(3, wgpu::ShaderStages::VERTEX),
                storage_entry(4, wgpu::ShaderStages::VERTEX),
            ],
        });
        let deform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("deform layout"),
            entries: &[storage_entry(0, wgpu::ShaderStages::VERTEX)],
        });
        let material_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("material layout"),
            entries: &[
                float_texture(0, FS, true),
                float_texture(1, FS, true),
                float_texture(2, FS, true),
                float_texture(3, FS, true),
                float_texture(4, FS, true),
                sampler_entry(5, FS, wgpu::SamplerBindingType::Filtering),
                // Texture-coordinate transforms of the five textures.
                uniform_entry(6, FS, false),
            ],
        });
        let cube = |binding| {
            texture_entry(
                binding,
                FS,
                wgpu::TextureSampleType::Float { filterable: true },
                wgpu::TextureViewDimension::Cube,
            )
        };
        let lighting_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lighting layout"),
            entries: &[
                uniform_entry(0, FS, false),
                texture_entry(
                    1,
                    FS,
                    wgpu::TextureSampleType::Depth,
                    wgpu::TextureViewDimension::D2Array,
                ),
                sampler_entry(2, FS, wgpu::SamplerBindingType::Comparison),
                cube(3),
                cube(4),
                float_texture(5, FS, true),
                sampler_entry(6, FS, wgpu::SamplerBindingType::Filtering),
                float_texture(7, FS, false),
            ],
        });
        let sky_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky layout"),
            entries: &[
                cube(0),
                sampler_entry(1, FS, wgpu::SamplerBindingType::Filtering),
                uniform_entry(2, FS, false),
            ],
        });
        let depth_texture = |binding| {
            texture_entry(
                binding,
                FS,
                wgpu::TextureSampleType::Depth,
                wgpu::TextureViewDimension::D2,
            )
        };
        let ssao_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssao layout"),
            entries: &[
                uniform_entry(0, FS, false),
                depth_texture(1),
                float_texture(2, FS, false),
                float_texture(3, FS, false),
            ],
        });
        let blur_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssao blur layout"),
            entries: &[
                float_texture(0, FS, false),
                depth_texture(1),
                uniform_entry(2, FS, false),
            ],
        });
        let bloom_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bloom layout"),
            entries: &[
                float_texture(0, FS, true),
                sampler_entry(1, FS, wgpu::SamplerBindingType::Filtering),
                uniform_entry(2, FS, false),
            ],
        });
        let fxaa_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fxaa layout"),
            entries: &[
                float_texture(0, FS, true),
                sampler_entry(1, FS, wgpu::SamplerBindingType::Filtering),
            ],
        });
        let tonemap_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tonemap layout"),
            entries: &[
                float_texture(0, FS, false),
                float_texture(1, FS, true),
                sampler_entry(2, FS, wgpu::SamplerBindingType::Filtering),
                uniform_entry(3, FS, false),
            ],
        });

        let mesh_module = shader(device, "mesh", &[src::COMMON, src::MESH]);
        let rigid = mesh_pipelines(
            device,
            &mesh_module,
            &MeshLayouts {
                view: &view_layout,
                material: &material_layout,
                lighting: &lighting_layout,
                deform: &deform_layout,
            },
            false,
        );

        let sky_module = shader(device, "sky", &[src::COMMON, src::FULLSCREEN, src::SKY]);
        let sky = fullscreen_pipeline(
            device,
            &FullscreenPipeline {
                label: "sky pipeline",
                layout: &layout(device, "sky pl", &[&view_layout, &sky_layout]),
                module: &sky_module,
                fragment: "fs_sky",
                format: HDR_FORMAT,
                blend: None,
                depth: Some(depth_state(false, wgpu::CompareFunction::GreaterEqual)),
                constants: &[],
            },
        );

        let ssao_module = shader(device, "ssao", &[src::FULLSCREEN, src::SSAO]);
        let ssao = fullscreen_pipeline(
            device,
            &FullscreenPipeline {
                label: "ssao pipeline",
                layout: &layout(device, "ssao pl", &[&ssao_layout]),
                module: &ssao_module,
                fragment: "fs_ssao",
                format: AO_FORMAT,
                blend: None,
                depth: None,
                constants: &[],
            },
        );
        let blur_module = shader(device, "ssao blur", &[src::FULLSCREEN, src::SSAO_BLUR]);
        let ssao_blur = fullscreen_pipeline(
            device,
            &FullscreenPipeline {
                label: "ssao blur pipeline",
                layout: &layout(device, "ssao blur pl", &[&blur_layout]),
                module: &blur_module,
                fragment: "fs_blur",
                format: AO_FORMAT,
                blend: None,
                depth: None,
                constants: &[],
            },
        );

        let bloom_module = shader(device, "bloom", &[src::FULLSCREEN, src::BLOOM]);
        let bloom_pl = layout(device, "bloom pl", &[&bloom_layout]);
        let bloom = |label: &str, fragment: &str, blend: Option<wgpu::BlendState>| {
            fullscreen_pipeline(
                device,
                &FullscreenPipeline {
                    label,
                    layout: &bloom_pl,
                    module: &bloom_module,
                    fragment,
                    format: HDR_FORMAT,
                    blend,
                    depth: None,
                    constants: &[],
                },
            )
        };
        let additive = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::REPLACE,
        };
        let bloom_prefilter = bloom("bloom prefilter", "fs_prefilter", None);
        let bloom_downsample = bloom("bloom downsample", "fs_downsample", None);
        let bloom_upsample = bloom("bloom upsample", "fs_upsample", Some(additive));

        let tonemap_module = shader(device, "tonemap", &[src::FULLSCREEN, src::TONEMAP]);
        let tonemap_pl = layout(device, "tonemap pl", &[&tonemap_layout]);
        let fxaa_module = shader(device, "fxaa", &[src::FULLSCREEN, src::FXAA]);
        let fxaa_pl = layout(device, "fxaa pl", &[&fxaa_layout]);
        let lines_module = shader(device, "lines", &[src::COMMON, src::FULLSCREEN, src::LINES]);
        let lines_pl = layout(device, "lines pl", &[&view_layout]);

        Self {
            view_layout,
            material_layout,
            lighting_layout,
            deform_layout,
            sky_layout,
            ssao_layout,
            blur_layout,
            bloom_layout,
            tonemap_layout,
            fxaa_layout,
            rigid,
            deformed: None,
            mesh_module,
            sky,
            ssao,
            ssao_blur,
            bloom_prefilter,
            bloom_downsample,
            bloom_upsample,
            tonemap_module,
            tonemap_pl,
            fxaa_module,
            fxaa_pl,
            lines_module,
            lines_pl,
            outputs: HashMap::new(),
        }
    }

    /// Creates the deformed mesh pipelines if they do not exist yet.
    pub(crate) fn ensure_deformed(&mut self, device: &wgpu::Device) {
        if self.deformed.is_none() {
            self.deformed = Some(mesh_pipelines(
                device,
                &self.mesh_module,
                &MeshLayouts {
                    view: &self.view_layout,
                    material: &self.material_layout,
                    lighting: &self.lighting_layout,
                    deform: &self.deform_layout,
                },
                true,
            ));
        }
    }

    /// The mesh pipelines for rigid or deformed batches. Deformed pipelines must have been
    /// created with [`Self::ensure_deformed`]; until then rigid ones are returned.
    pub(crate) fn mesh(&self, deformed: bool) -> &MeshPipelines {
        match (&self.deformed, deformed) {
            (Some(d), true) => d,
            _ => &self.rigid,
        }
    }

    /// Tonemap and debug-line pipelines for `format`, created on first use.
    pub(crate) fn output(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> OutputPipelines {
        if let Some(p) = self.outputs.get(&format) {
            return p.clone();
        }
        let encode = if format.is_srgb() { 0.0 } else { 1.0 };
        let constants = [("ENCODE_SRGB", encode)];
        let tonemap = fullscreen_pipeline(
            device,
            &FullscreenPipeline {
                label: "tonemap pipeline",
                layout: &self.tonemap_pl,
                module: &self.tonemap_module,
                fragment: "fs_tonemap",
                format,
                blend: None,
                depth: None,
                constants: &constants,
            },
        );
        let line_layout = [Some(wgpu::VertexBufferLayout {
            array_stride: size_of::<LineVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &LINE_ATTRIBUTES,
        })];
        let lines = |label: &str, compare: wgpu::CompareFunction| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&self.lines_pl),
                vertex: wgpu::VertexState {
                    module: &self.lines_module,
                    entry_point: Some("vs_line"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &line_layout,
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::LineList,
                    ..Default::default()
                },
                depth_stencil: Some(depth_state(false, compare)),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.lines_module,
                    entry_point: Some("fs_line"),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: &constants,
                        ..Default::default()
                    },
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let srgb_constants = [("OUTPUT_IS_SRGB", 1.0 - encode)];
        let fxaa = fullscreen_pipeline(
            device,
            &FullscreenPipeline {
                label: "fxaa pipeline",
                layout: &self.fxaa_pl,
                module: &self.fxaa_module,
                fragment: "fs_fxaa",
                format,
                blend: None,
                depth: None,
                constants: &srgb_constants,
            },
        );
        let pipelines = OutputPipelines {
            fxaa,
            tonemap,
            lines_depth: lines(
                "debug lines (depth tested)",
                wgpu::CompareFunction::GreaterEqual,
            ),
            lines_overlay: lines("debug lines (overlay)", wgpu::CompareFunction::Always),
        };
        self.outputs.insert(format, pipelines.clone());
        pipelines
    }
}

/// Samplers shared by the passes.
#[derive(Debug)]
pub(crate) struct Samplers {
    pub material: wgpu::Sampler,
    pub shadow: wgpu::Sampler,
    pub ibl: wgpu::Sampler,
    pub linear_clamp: wgpu::Sampler,
}

impl Samplers {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let material = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("material sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        let shadow = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        Self {
            material,
            shadow,
            ibl: gpu_util::linear_sampler(
                device,
                "ibl sampler",
                wgpu::AddressMode::ClampToEdge,
                true,
            ),
            linear_clamp: gpu_util::linear_sampler(
                device,
                "linear clamp sampler",
                wgpu::AddressMode::ClampToEdge,
                false,
            ),
        }
    }
}
