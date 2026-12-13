//! Bind group layouts, render pipelines and samplers.
//!
//! Every mesh pipeline exists in a rigid and a *deformed* flavour. Deformed pipelines read a
//! second vertex stream (joint indices and weights) and the morph-target deltas of the mesh
//! (bind group 3), and skin/morph the vertex in `vs_main_deformed` / `vs_shadow_deformed`
//! before the shared shading code runs, so skinned meshes get the same prepass, shadows,
//! transparency and culling variants as rigid ones.
//!
//! Forward-pass pipelines (prepass, opaque, blended, sky, overdraw) also depend on the MSAA
//! sample count, and the wireframe overlay on the output format. All of these are created
//! lazily the first time a frame needs them, so a scene that never uses MSAA, skinning or a
//! debug view never pays for those pipelines. Material samplers are cached per
//! [`SamplerOptions`].

use std::collections::HashMap;

use crate::frame::{SamplerOptions, TextureFilter, TextureWrap};
use crate::gpu_util::{
    self, AO_FORMAT, AO_INPUT_FORMAT, DEPTH_FORMAT, DOF_TILE_FORMAT, FullscreenPipeline,
    HDR_FORMAT, NORMAL_FORMAT, SHADOW_FORMAT, float_texture, fullscreen_pipeline, layout,
    sampler_entry, shader, src, storage_entry, texture_entry, uniform_entry,
};
use crate::mesh::{SkinVertex, SlimVertex, Vertex};
use crate::uniforms::LineVertex;

/// Fragment stage of a mesh pipeline: entry point, color target format (none for
/// depth-only passes) and blending.
#[derive(Clone, Copy)]
struct MeshFragment<'a> {
    entry: &'a str,
    format: Option<wgpu::TextureFormat>,
    blend: Option<wgpu::BlendState>,
    constants: &'a [(&'a str, f64)],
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
const CS: wgpu::ShaderStages = wgpu::ShaderStages::COMPUTE;
/// The lighting group's stages: forward shading and the volumetric fog injection.
const LIT: wgpu::ShaderStages = FS.union(CS);

/// Per-output-format pipelines (tonemap, FXAA, debug lines, render-scale resampling).
#[derive(Clone, Debug)]
pub(crate) struct OutputPipelines {
    pub tonemap: wgpu::RenderPipeline,
    /// Resamples a frame rendered below the output size (Catmull-Rom).
    pub upscale: wgpu::RenderPipeline,
    /// Resamples a frame rendered above the output size (bilinear: a box filter at 2x).
    pub downscale: wgpu::RenderPipeline,
    pub lines_depth: wgpu::RenderPipeline,
    pub lines_overlay: wgpu::RenderPipeline,
    /// Translucent debug triangles, depth tested, no depth writes.
    pub triangles_depth: wgpu::RenderPipeline,
    pub fxaa: wgpu::RenderPipeline,
}

/// Shadow-caster pipelines of one vertex flavour (single-sample depth only).
#[derive(Debug)]
pub(crate) struct ShadowPipelines {
    /// Both faces (open meshes: a single-sided plane still casts).
    pub shadow: wgpu::RenderPipeline,
    /// Closed meshes: only the faces turned away from the light, half the rasterization for
    /// the same silhouette (and no self-shadowing acne on lit faces). Indexed by mirrored
    /// winding. Single-sided shadow casters (`DrawItem::single_sided_shadows`) use the
    /// opposite winding's pipeline, which culls their back faces instead.
    pub shadow_closed: [wgpu::RenderPipeline; 2],
    /// Shadow casters with alpha-masked materials.
    pub shadow_mask: wgpu::RenderPipeline,
    /// `shadow` and `shadow_closed` reading the slim vertex stream ([`SlimVertex`]): the
    /// built-in rigid flavour only (custom `vertex` hooks need the whole vertex).
    pub slim: Option<SlimShadowPipelines>,
}

/// Shadow pipelines of opaque rigid casters that read the slim vertex stream.
#[derive(Debug)]
pub(crate) struct SlimShadowPipelines {
    /// Like [`ShadowPipelines::shadow`].
    pub shadow: wgpu::RenderPipeline,
    /// Like [`ShadowPipelines::shadow_closed`].
    pub shadow_closed: [wgpu::RenderPipeline; 2],
}

/// Forward-pass pipelines of one vertex flavour and sample count.
#[derive(Debug)]
pub(crate) struct ForwardPipelines {
    /// Indexed by [`crate::uniforms::Batch::variant`] (double sided, mirrored).
    pub prepass: [wgpu::RenderPipeline; 4],
    /// Prepass for alpha-masked materials (alpha test, needs the material group).
    pub prepass_mask: [wgpu::RenderPipeline; 4],
    /// `prepass` reading the slim vertex stream ([`SlimVertex`]): the built-in rigid
    /// flavour only (custom `vertex` hooks need the whole vertex).
    pub prepass_slim: Option<[wgpu::RenderPipeline; 4]>,
    pub main: [wgpu::RenderPipeline; 4],
    /// Alpha-blended materials (premultiplied, no depth writes).
    pub blend: [wgpu::RenderPipeline; 4],
    /// Inverted-hull outlines (front faces culled), indexed by `mirrored`.
    pub outline: [wgpu::RenderPipeline; 2],
    /// Seeds of the screen-space outlines (single sample whatever the forward pass uses;
    /// see `renderer::outline_flood`), indexed like `main`.
    pub outline_seed: [wgpu::RenderPipeline; 4],
}

/// The mesh module of one custom material shader and its pipelines (created on first use
/// per vertex flavour and sample count, like the built-in ones).
#[derive(Debug)]
struct CustomPipelines {
    module: wgpu::ShaderModule,
    /// Its material groups have the textured layout ([`Pipelines::textured_layouts`]):
    /// the built-in pipelines cannot stand in for its own.
    textured: bool,
    /// `[rigid, deformed]`.
    shadow: [Option<ShadowPipelines>; 2],
    forward: HashMap<(bool, u32), ForwardPipelines>,
    /// Debug-view pipelines with the shader's `vertex` displacement (built on demand by
    /// [`Pipelines::custom_debug_build`]; `None` when the GPU refused them, so the view
    /// falls back to the undisplaced built-in ones).
    overdraw: HashMap<(bool, u32), Option<[wgpu::RenderPipeline; 4]>>,
    wire: HashMap<(wgpu::TextureFormat, bool), Option<wgpu::RenderPipeline>>,
}

/// Which debug-view pipelines of a custom shader to build ([`Pipelines::custom_debug_build`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CustomDebug {
    /// The overdraw heat map at a sample count.
    Overdraw { samples: u32 },
    /// The wireframe overlay for an output format.
    Wire { format: wgpu::TextureFormat },
}

/// Built debug-view pipelines of a custom shader, for [`Pipelines::install_custom_debug`].
#[derive(Debug)]
pub(crate) enum CustomDebugBuilt {
    /// See [`CustomDebug::Overdraw`].
    Overdraw([wgpu::RenderPipeline; 4]),
    /// See [`CustomDebug::Wire`].
    Wire(wgpu::RenderPipeline),
}

/// The inputs of building a custom shader's missing pipelines for one vertex flavour and
/// sample count, detached from [`Pipelines`] so a worker thread can do it.
#[derive(Debug)]
pub(crate) struct CustomBuild {
    module: wgpu::ShaderModule,
    layouts: MeshLayoutSet,
    deformed: bool,
    samples: u32,
    shadow: bool,
    forward: bool,
}

/// Pipelines made by [`CustomBuild::build`], for [`Pipelines::install_custom`].
#[derive(Debug)]
pub(crate) struct CustomBuilt {
    deformed: bool,
    samples: u32,
    shadow: Option<ShadowPipelines>,
    forward: Option<ForwardPipelines>,
}

impl CustomBuilt {
    /// Nothing built (a failed build).
    pub(crate) fn empty(deformed: bool, samples: u32) -> Self {
        Self {
            deformed,
            samples,
            shadow: None,
            forward: None,
        }
    }
}

/// The inputs of building one custom shader's debug-view pipelines, detached from
/// [`Pipelines`] like [`CustomBuild`].
#[derive(Debug)]
pub(crate) struct CustomDebugBuild {
    module: wgpu::ShaderModule,
    layouts: MeshLayoutSet,
    debug: CustomDebug,
    deformed: bool,
}

impl CustomDebugBuild {
    /// Creates the pipelines (the caller wraps this in wgpu error scopes).
    pub(crate) fn build(self, device: &wgpu::Device) -> CustomDebugBuilt {
        match self.debug {
            CustomDebug::Overdraw { samples } => {
                CustomDebugBuilt::Overdraw(Pipelines::build_overdraw(
                    device,
                    &self.layouts,
                    &self.module,
                    self.deformed,
                    samples,
                ))
            }
            CustomDebug::Wire { format } => CustomDebugBuilt::Wire(Pipelines::build_wire(
                device,
                &self.layouts,
                &self.module,
                format,
                self.deformed,
                true,
            )),
        }
    }
}

impl CustomBuild {
    /// Creates the pipelines (the caller wraps this in wgpu error scopes on its thread).
    pub(crate) fn build(self, device: &wgpu::Device) -> CustomBuilt {
        let shadow = self.shadow.then(|| {
            Pipelines::build_shadow(device, &self.layouts, &self.module, self.deformed, true)
        });
        let forward = self.forward.then(|| {
            Pipelines::build_forward(
                device,
                &self.layouts,
                &self.module,
                self.deformed,
                self.samples,
                true,
            )
        });
        CustomBuilt {
            deformed: self.deformed,
            samples: self.samples,
            shadow,
            forward,
        }
    }
}

/// Pipeline layouts of one vertex flavour.
#[derive(Clone, Debug)]
struct MeshLayoutSet {
    depth_only: wgpu::PipelineLayout,
    masked: wgpu::PipelineLayout,
    main: wgpu::PipelineLayout,
    /// Surface captures of dynamic irradiance volumes: the capture's tiles and instances
    /// as group 2.
    surface: wgpu::PipelineLayout,
}

#[derive(Debug)]
pub(crate) struct Pipelines {
    pub view_layout: wgpu::BindGroupLayout,
    pub material_layout: wgpu::BindGroupLayout,
    pub lighting_layout: wgpu::BindGroupLayout,
    /// Group 3 of deformed pipelines: the mesh's morph-target deltas.
    pub deform_layout: wgpu::BindGroupLayout,
    /// Group 2 of surface capture pipelines (see `renderer/gi_surface.rs`).
    pub surface_layout: wgpu::BindGroupLayout,
    pub sky_layout: wgpu::BindGroupLayout,
    /// SSAO input packing: parameters, full-resolution depth and normals.
    pub ssao_layout: wgpu::BindGroupLayout,
    /// SSAO occlusion: parameters and the packed half-resolution input.
    pub ssao_sample_layout: wgpu::BindGroupLayout,
    pub blur_layout: wgpu::BindGroupLayout,
    pub bloom_layout: wgpu::BindGroupLayout,
    pub tonemap_layout: wgpu::BindGroupLayout,
    pub fxaa_layout: wgpu::BindGroupLayout,
    pub exposure_layout: wgpu::BindGroupLayout,
    pub resolve_layout: wgpu::BindGroupLayout,
    /// Depth of field: HDR color, scene depth, parameters, tile CoCs.
    pub dof_layout: wgpu::BindGroupLayout,
    /// Group 3 of the particle pipelines: the scene depth (soft particles), single-sample
    /// and multisampled (MSAA).
    pub particle_depth_layout: wgpu::BindGroupLayout,
    pub particle_depth_ms_layout: wgpu::BindGroupLayout,

    mesh_module: wgpu::ShaderModule,
    /// Custom material shaders by [`crate::uniforms::Batch::shader`] key.
    custom: HashMap<u32, CustomPipelines>,
    /// `[rigid, deformed]`.
    mesh_layouts: [MeshLayoutSet; 2],
    /// The material layout of custom shaders with `// @texture`s: [`Self::material_layout`]
    /// plus their sampler and [`crate::custom_shader::MAX_SHADER_TEXTURES`] textures. `None`
    /// on devices below [`crate::custom_shader::SHADER_TEXTURE_LIMIT`] sampled textures
    /// per stage (such shaders then compile without their textures).
    pub textured_material_layout: Option<wgpu::BindGroupLayout>,
    /// [`Self::mesh_layouts`] over [`Self::textured_material_layout`].
    textured_layouts: Option<[MeshLayoutSet; 2]>,
    shadow: [Option<ShadowPipelines>; 2],
    forward: HashMap<(bool, u32), ForwardPipelines>,
    overdraw: HashMap<(bool, u32), [wgpu::RenderPipeline; 4]>,
    wire: HashMap<(wgpu::TextureFormat, bool), wgpu::RenderPipeline>,
    /// Surface captures of dynamic irradiance volumes by (batch shader, deformed), indexed
    /// by `mirrored` (built on first use, see [`Self::ensure_surface`]).
    surface: HashMap<(u32, bool), [wgpu::RenderPipeline; 2]>,
    sky_module: wgpu::ShaderModule,
    sky_pl: wgpu::PipelineLayout,
    sky: HashMap<u32, wgpu::RenderPipeline>,

    pub ssao_prepare: wgpu::RenderPipeline,
    pub ssao: wgpu::RenderPipeline,
    pub ssao_blur_h: wgpu::RenderPipeline,
    pub ssao_blur_v: wgpu::RenderPipeline,
    pub bloom_prefilter: wgpu::RenderPipeline,
    pub bloom_downsample: wgpu::RenderPipeline,
    pub bloom_upsample: wgpu::RenderPipeline,
    pub exposure: wgpu::ComputePipeline,
    /// The MSAA depth/normal resolve shader; [`Self::resolve_pipeline`] builds its pipeline
    /// for a sample count.
    resolve_module: wgpu::ShaderModule,
    resolve_pl: wgpu::PipelineLayout,
    /// Resets one local shadow atlas tile (set as viewport) to the far depth, so
    /// the atlas can be loaded and only changed tiles rendered again.
    pub shadow_clear: wgpu::RenderPipeline,
    /// Depth of field: near-field CoC per tile, its dilation, and the gather.
    pub dof_tile: wgpu::RenderPipeline,
    pub dof_dilate: wgpu::RenderPipeline,
    pub dof: wgpu::RenderPipeline,

    tonemap_module: wgpu::ShaderModule,
    tonemap_pl: wgpu::PipelineLayout,
    fxaa_module: wgpu::ShaderModule,
    fxaa_pl: wgpu::PipelineLayout,
    upscale_module: wgpu::ShaderModule,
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

/// The slim stream ([`SlimVertex`]): position and normal.
const SLIM_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Snorm16x4
];

/// The slim stream's position only (shadow casters).
const SLIM_POSITION_ATTRIBUTES: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![
    0 => Float32x3
];

const SKIN_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    5 => Uint16x4,
    6 => Float32x4
];

const LINE_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x4
];

/// Premultiplied alpha blending.
const PREMULTIPLIED: wgpu::BlendState = wgpu::BlendState {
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

/// Additive blending (bloom upsampling, overdraw counting).
const ADDITIVE: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent::REPLACE,
};

/// A fullscreen triangle at the far depth (1, standard depth) without a fragment stage.
const SHADOW_CLEAR_WGSL: &str = "
@vertex
fn vs_clear(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * 2.0 - vec2<f32>(1.0), 1.0, 1.0);
}
";

fn depth_state(write: bool, compare: wgpu::CompareFunction) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        depth_write_enabled: Some(write),
        depth_compare: Some(compare),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    }
}

/// Sample type of depth buffers that shaders read with `textureLoad` (see the lighting
/// layouts in `Pipelines::new`): the OpenGL backend cannot load from `texture_depth_*`.
pub(crate) const DEPTH_AS_FLOAT: wgpu::TextureSampleType =
    wgpu::TextureSampleType::Float { filterable: false };

fn multisampled_texture(
    binding: u32,
    sample_type: wgpu::TextureSampleType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: FS,
        ty: wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: true,
        },
        count: None,
    }
}

pub(crate) fn storage_rw_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// Everything needed to build one mesh pipeline.
struct MeshPipelineDesc<'a> {
    label: &'a str,
    module: &'a wgpu::ShaderModule,
    layout: &'a wgpu::PipelineLayout,
    fragment: Option<MeshFragment<'a>>,
    depth: wgpu::DepthStencilState,
    raster: MeshRaster,
    topology: wgpu::PrimitiveTopology,
    deformed: bool,
    vertex: VertexStage,
    samples: u32,
}

/// Which vertex entry point a mesh pipeline uses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum VertexStage {
    /// Full vertex output for shading.
    Main,
    /// Position only (shadow casters).
    Shadow,
    /// Main output pulled slightly towards the camera (wireframe lines; WebGPU forbids
    /// depth bias on line topologies).
    Wire,
    /// Position extruded along the screen-space normal (inverted-hull outlines).
    Outline,
    /// Projected into a tile of a surface capture atlas (`vs_surface`, see
    /// `renderer/gi_surface.rs`).
    Surface,
    /// Prepass of the slim stream (`vs_prepass_slim`; rigid meshes only).
    SlimPrepass,
    /// Shadow casters of the slim stream (`vs_shadow_slim`; rigid meshes only).
    SlimShadow,
}

impl Pipelines {
    fn mesh_pipeline(device: &wgpu::Device, d: &MeshPipelineDesc<'_>) -> wgpu::RenderPipeline {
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
        let slim_buffers = [Some(wgpu::VertexBufferLayout {
            array_stride: SlimVertex::STRIDE,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: if d.vertex == VertexStage::SlimShadow {
                &SLIM_POSITION_ATTRIBUTES
            } else {
                &SLIM_ATTRIBUTES
            },
        })];
        let buffers: &[Option<wgpu::VertexBufferLayout<'_>>] = match d.vertex {
            VertexStage::SlimPrepass | VertexStage::SlimShadow => &slim_buffers,
            _ if d.deformed => &deformed_buffers,
            _ => &rigid_buffers,
        };
        let vs = match (d.deformed, d.vertex) {
            // Built for rigid flavours only (`build_forward`, `build_shadow`).
            (_, VertexStage::SlimPrepass) => "vs_prepass_slim",
            (_, VertexStage::SlimShadow) => "vs_shadow_slim",
            (false, VertexStage::Main) => "vs_main",
            (false, VertexStage::Shadow) => "vs_shadow",
            (false, VertexStage::Wire) => "vs_wire",
            (false, VertexStage::Outline) => "vs_outline",
            (false, VertexStage::Surface) => "vs_surface",
            (true, VertexStage::Main) => "vs_main_deformed",
            (true, VertexStage::Shadow) => "vs_shadow_deformed",
            (true, VertexStage::Wire) => "vs_wire_deformed",
            (true, VertexStage::Outline) => "vs_outline_deformed",
            (true, VertexStage::Surface) => "vs_surface_deformed",
        };
        let targets: Vec<Option<wgpu::ColorTargetState>> = d
            .fragment
            .and_then(|f| f.format)
            .map(|format| {
                vec![Some(wgpu::ColorTargetState {
                    format,
                    blend: d.fragment.and_then(|f| f.blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })]
            })
            .unwrap_or_default();
        let (cull, front_face) = d.raster;
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(d.label),
            layout: Some(d.layout),
            vertex: wgpu::VertexState {
                module: d.module,
                entry_point: Some(vs),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers,
            },
            primitive: wgpu::PrimitiveState {
                topology: d.topology,
                front_face,
                cull_mode: cull,
                ..Default::default()
            },
            depth_stencil: Some(d.depth.clone()),
            multisample: wgpu::MultisampleState {
                count: d.samples.max(1),
                ..Default::default()
            },
            fragment: d.fragment.map(|f| wgpu::FragmentState {
                module: d.module,
                entry_point: Some(f.entry),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: f.constants,
                    ..Default::default()
                },
                targets: &targets,
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    /// The material layout entries (shared by the plain and the textured layout).
    fn material_entries() -> Vec<wgpu::BindGroupLayoutEntry> {
        vec![
            // Visible to vertex shaders too: custom shaders' `vertex` may sample the
            // material's textures (`sample_material_level`).
            float_texture(0, VS_FS, true),
            float_texture(1, VS_FS, true),
            float_texture(2, VS_FS, true),
            float_texture(3, VS_FS, true),
            float_texture(4, VS_FS, true),
            // The base colour sampler (`s_material`), then the other slots' (11..=14;
            // 7 and 8 are the particle texture's in the particle shader).
            sampler_entry(5, VS_FS, wgpu::SamplerBindingType::Filtering),
            // Texture-coordinate transforms of the five textures.
            uniform_entry(6, FS, false),
            sampler_entry(11, VS_FS, wgpu::SamplerBindingType::Filtering),
            sampler_entry(12, VS_FS, wgpu::SamplerBindingType::Filtering),
            sampler_entry(13, VS_FS, wgpu::SamplerBindingType::Filtering),
            sampler_entry(14, VS_FS, wgpu::SamplerBindingType::Filtering),
        ]
    }

    /// The textured material layout, if the device has the sampled-texture slots.
    fn textured_material_layout(device: &wgpu::Device) -> Option<wgpu::BindGroupLayout> {
        use crate::custom_shader::{
            MAX_SHADER_TEXTURES, SHADER_TEXTURE_BINDING, SHADER_TEXTURE_LIMIT,
        };
        if device.limits().max_sampled_textures_per_shader_stage < SHADER_TEXTURE_LIMIT {
            return None;
        }
        let mut entries = Self::material_entries();
        entries.push(sampler_entry(
            SHADER_TEXTURE_BINDING,
            VS_FS,
            wgpu::SamplerBindingType::Filtering,
        ));
        for i in 0..MAX_SHADER_TEXTURES as u32 {
            entries.push(float_texture(SHADER_TEXTURE_BINDING + 1 + i, VS_FS, true));
        }
        Some(
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("textured material layout"),
                entries: &entries,
            }),
        )
    }

    /// Whether custom shaders' `// @texture`s are bound on this device.
    pub(crate) fn shader_textures(&self) -> bool {
        self.textured_layouts.is_some()
    }

    /// The layouts a custom shader's pipelines use.
    fn custom_layouts(&self, textured: bool, deformed: bool) -> &MeshLayoutSet {
        let flavour = usize::from(deformed);
        match &self.textured_layouts {
            Some(layouts) if textured => &layouts[flavour],
            _ => &self.mesh_layouts[flavour],
        }
    }

    fn mesh_layout_set(
        device: &wgpu::Device,
        layouts: [&wgpu::BindGroupLayout; 5],
        deformed: bool,
    ) -> MeshLayoutSet {
        let [view, material, lighting, deform, surface] = layouts;
        // Deformed pipelines add the morph-delta group at index 3 (unused groups stay empty).
        let make = |label: &str, groups: [Option<&wgpu::BindGroupLayout>; 3]| {
            let mut list: Vec<Option<&wgpu::BindGroupLayout>> = groups.to_vec();
            if deformed {
                list.push(Some(deform));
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
        MeshLayoutSet {
            depth_only: make("depth-only pl", [Some(view), None, None]),
            masked: make("masked depth pl", [Some(view), Some(material), None]),
            main: make("main pl", [Some(view), Some(material), Some(lighting)]),
            surface: make(
                "surface capture pl",
                [Some(view), Some(material), Some(surface)],
            ),
        }
    }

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
                // Lightmap UVs (`renderer/lightmaps.rs`).
                storage_entry(5, wgpu::ShaderStages::VERTEX),
            ],
        });
        let deform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("deform layout"),
            entries: &[storage_entry(0, wgpu::ShaderStages::VERTEX)],
        });
        let material_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("material layout"),
            entries: &Self::material_entries(),
        });
        let cube = |binding| {
            texture_entry(
                binding,
                FS,
                wgpu::TextureSampleType::Float { filterable: true },
                wgpu::TextureViewDimension::Cube,
            )
        };
        // Depth buffers read with `textureLoad` bind as unfilterable floats (`texture_2d<f32>`)
        // rather than `texture_depth_2d`: WebGPU allows both, but the OpenGL backend cannot
        // translate `textureLoad` from depth textures, so the renderer would fail to start on
        // GL-only machines. Comparison sampling (shadow maps) keeps the depth type.
        let depth_texture =
            |binding| texture_entry(binding, FS, DEPTH_AS_FLOAT, wgpu::TextureViewDimension::D2);
        // The lighting group is also read by the volumetric fog's light injection (compute).
        let lit_texture =
            |binding, sample_type, dimension| texture_entry(binding, LIT, sample_type, dimension);
        let filterable = wgpu::TextureSampleType::Float { filterable: true };
        let lighting_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lighting layout"),
            entries: &[
                uniform_entry(0, LIT, false),
                lit_texture(
                    1,
                    wgpu::TextureSampleType::Depth,
                    wgpu::TextureViewDimension::D2Array,
                ),
                sampler_entry(2, LIT, wgpu::SamplerBindingType::Comparison),
                lit_texture(3, filterable, wgpu::TextureViewDimension::Cube),
                lit_texture(4, filterable, wgpu::TextureViewDimension::Cube),
                // BRDF lookup layers: split sum, then the area lights' LTC tables.
                lit_texture(5, filterable, wgpu::TextureViewDimension::D2Array),
                sampler_entry(6, LIT, wgpu::SamplerBindingType::Filtering),
                float_texture(7, LIT, false),
                // Fog.
                uniform_entry(8, LIT, false),
                // Local-light shadow atlas.
                lit_texture(
                    9,
                    wgpu::TextureSampleType::Depth,
                    wgpu::TextureViewDimension::D2,
                ),
                // Reflection probes: parameters, the prefiltered and irradiance atlases (cube
                // arrays, one cube per slot; arrays keep the fragment stage within the
                // WebGPU limit of 16 sampled textures).
                uniform_entry(10, LIT, false),
                lit_texture(11, filterable, wgpu::TextureViewDimension::CubeArray),
                lit_texture(12, filterable, wgpu::TextureViewDimension::CubeArray),
                // Irradiance volumes: parameters and the frame's probes (a storage buffer:
                // no sampled texture is left in the fragment stage's budget).
                uniform_entry(13, LIT, false),
                storage_entry(14, LIT),
                // Screen effects: parameters, the integrated volumetric fog, the linear
                // depth (a storage buffer) and the previous frame (reflections). With
                // the decal buffer below, the mesh pipelines use all 16 sampled textures
                // the fragment stage may (`gpu_util::FORWARD_SAMPLED_TEXTURES`).
                uniform_entry(15, LIT, false),
                lit_texture(16, filterable, wgpu::TextureViewDimension::D3),
                storage_entry(17, LIT),
                float_texture(18, LIT, true),
                // Area lights.
                uniform_entry(19, LIT, false),
                // The decal buffer (`renderer/decals.rs`): the 16th sampled texture.
                texture_entry(
                    crate::renderer::DECAL_BINDING,
                    LIT,
                    wgpu::TextureSampleType::Float { filterable: false },
                    wgpu::TextureViewDimension::D2Array,
                ),
                // Lightmap texels (`renderer/lightmaps.rs`; a storage buffer, no sampled
                // texture is left).
                storage_entry(crate::renderer::LIGHTMAP_BINDING, LIT),
            ],
        });
        let sky_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky layout"),
            entries: &[
                cube(0),
                sampler_entry(1, FS, wgpu::SamplerBindingType::Filtering),
                uniform_entry(2, FS, false),
                uniform_entry(3, FS, false),
                cube(4),
            ],
        });
        let ssao_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssao layout"),
            entries: &[
                uniform_entry(0, FS, false),
                depth_texture(1),
                float_texture(2, FS, false),
            ],
        });
        let ssao_sample_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("ssao sample layout"),
                entries: &[uniform_entry(0, FS, false), float_texture(1, FS, false)],
            });
        let blur_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssao blur layout"),
            entries: &[
                float_texture(0, FS, false),
                float_texture(1, FS, false),
                uniform_entry(2, FS, false),
                depth_texture(3),
                float_texture(4, FS, false),
            ],
        });
        let bloom_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bloom layout"),
            entries: &[
                float_texture(0, FS, true),
                sampler_entry(1, FS, wgpu::SamplerBindingType::Filtering),
                uniform_entry(2, FS, false),
                storage_entry(3, FS),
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
                float_texture(0, FS, true),
                float_texture(1, FS, true),
                sampler_entry(2, FS, wgpu::SamplerBindingType::Filtering),
                uniform_entry(3, FS, false),
                texture_entry(
                    4,
                    FS,
                    wgpu::TextureSampleType::Float { filterable: true },
                    wgpu::TextureViewDimension::D3,
                ),
                storage_entry(5, FS),
                texture_entry(
                    6,
                    FS,
                    wgpu::TextureSampleType::Float { filterable: true },
                    wgpu::TextureViewDimension::D3,
                ),
                // Lens dirt.
                float_texture(7, FS, true),
            ],
        });
        let exposure_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("exposure layout"),
            entries: &[
                texture_entry(
                    0,
                    CS,
                    wgpu::TextureSampleType::Float { filterable: false },
                    wgpu::TextureViewDimension::D2,
                ),
                uniform_entry(1, CS, false),
                storage_rw_entry(2, CS),
            ],
        });
        let dof_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("depth of field layout"),
            entries: &[
                float_texture(0, FS, false),
                depth_texture(1),
                uniform_entry(2, FS, false),
                float_texture(3, FS, false),
            ],
        });
        let particle_depth_ms_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("particle depth layout (msaa)"),
                entries: &[multisampled_texture(1, DEPTH_AS_FLOAT)],
            });
        let particle_depth_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("particle depth layout"),
                entries: &[depth_texture(1)],
            });
        let resolve_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("msaa resolve layout"),
            entries: &[
                multisampled_texture(0, DEPTH_AS_FLOAT),
                multisampled_texture(1, wgpu::TextureSampleType::Float { filterable: false }),
            ],
        });

        let mesh_module = shader(
            device,
            "mesh",
            &[&crate::custom_shader::builtin_mesh_source()],
        );
        // Group 2 of surface capture pipelines: the atlas tiles and the (draw, tile) pairs
        // (`surface_tiles`, `surface_instances` in mesh.wgsl).
        let surface_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("surface capture layout"),
            entries: &[
                storage_entry(30, VS_FS),
                storage_entry(31, wgpu::ShaderStages::VERTEX),
            ],
        });
        let group_layouts = [
            &view_layout,
            &material_layout,
            &lighting_layout,
            &deform_layout,
            &surface_layout,
        ];
        let mesh_layouts = [
            Self::mesh_layout_set(device, group_layouts, false),
            Self::mesh_layout_set(device, group_layouts, true),
        ];
        let textured_material_layout = Self::textured_material_layout(device);
        let textured_layouts = textured_material_layout.as_ref().map(|material| {
            let groups = [
                &view_layout,
                material,
                &lighting_layout,
                &deform_layout,
                &surface_layout,
            ];
            [
                Self::mesh_layout_set(device, groups, false),
                Self::mesh_layout_set(device, groups, true),
            ]
        });

        let sky_module = shader(device, "sky", &[src::COMMON, src::FULLSCREEN, src::SKY]);
        let sky_pl = layout(device, "sky pl", &[&view_layout, &sky_layout]);

        let fullscreen = |label: &str,
                          pl: &wgpu::PipelineLayout,
                          module: &wgpu::ShaderModule,
                          fragment: &str,
                          format: wgpu::TextureFormat,
                          blend: Option<wgpu::BlendState>| {
            fullscreen_pipeline(
                device,
                &FullscreenPipeline {
                    label,
                    layout: pl,
                    module,
                    fragment,
                    format,
                    blend,
                    depth: None,
                    constants: &[],
                    samples: 1,
                },
            )
        };
        let prepare_module = shader(
            device,
            "ssao prepare",
            &[src::FULLSCREEN, src::NORMAL_PACK, src::SSAO_PREPARE],
        );
        let prepare_pl = layout(device, "ssao prepare pl", &[&ssao_layout]);
        let ssao_prepare = fullscreen(
            "ssao prepare pipeline",
            &prepare_pl,
            &prepare_module,
            "fs_prepare",
            AO_INPUT_FORMAT,
            None,
        );
        let ssao_module = shader(device, "ssao", &[src::FULLSCREEN, src::SSAO]);
        let ssao_pl = layout(device, "ssao pl", &[&ssao_sample_layout]);
        let ssao = fullscreen(
            "ssao pipeline",
            &ssao_pl,
            &ssao_module,
            "fs_ssao",
            AO_FORMAT,
            None,
        );
        let blur_module = shader(
            device,
            "ssao blur",
            &[src::FULLSCREEN, src::NORMAL_PACK, src::SSAO_BLUR],
        );
        let blur_pl = layout(device, "ssao blur pl", &[&blur_layout]);
        let ssao_blur_h = fullscreen(
            "ssao blur h",
            &blur_pl,
            &blur_module,
            "fs_blur_h",
            AO_FORMAT,
            None,
        );
        let ssao_blur_v = fullscreen(
            "ssao blur v",
            &blur_pl,
            &blur_module,
            "fs_blur_v",
            AO_FORMAT,
            None,
        );

        let bloom_module = shader(device, "bloom", &[src::FULLSCREEN, src::BLOOM]);
        let bloom_pl = layout(device, "bloom pl", &[&bloom_layout]);
        let bloom_prefilter = fullscreen(
            "bloom prefilter",
            &bloom_pl,
            &bloom_module,
            "fs_prefilter",
            HDR_FORMAT,
            None,
        );
        let bloom_downsample = fullscreen(
            "bloom downsample",
            &bloom_pl,
            &bloom_module,
            "fs_downsample",
            HDR_FORMAT,
            None,
        );
        let bloom_upsample = fullscreen(
            "bloom upsample",
            &bloom_pl,
            &bloom_module,
            "fs_upsample",
            HDR_FORMAT,
            Some(ADDITIVE),
        );

        let exposure_module = shader(device, "eye adaptation", &[src::EXPOSURE]);
        let exposure = gpu_util::compute_pipeline(
            device,
            "eye adaptation pipeline",
            &layout(device, "eye adaptation pl", &[&exposure_layout]),
            &exposure_module,
            "cs_meter",
        );

        let resolve_module = shader(
            device,
            "msaa resolve",
            &[src::FULLSCREEN, src::MSAA_RESOLVE],
        );
        let resolve_pl = layout(device, "msaa resolve pl", &[&resolve_layout]);

        let shadow_clear_module = shader(device, "shadow tile clear", &[SHADOW_CLEAR_WGSL]);
        let shadow_clear = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow tile clear pipeline"),
            layout: Some(&layout(device, "shadow tile clear pl", &[])),
            vertex: wgpu::VertexState {
                module: &shadow_clear_module,
                entry_point: Some("vs_clear"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: SHADOW_FORMAT,
                ..depth_state(true, wgpu::CompareFunction::Always)
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        });

        let dof_module = shader(device, "depth of field", &[src::FULLSCREEN, src::DOF]);
        let dof_pl = layout(device, "depth of field pl", &[&dof_layout]);
        let dof_tile = fullscreen(
            "depth of field tile pipeline",
            &dof_pl,
            &dof_module,
            "fs_dof_tile",
            DOF_TILE_FORMAT,
            None,
        );
        let dof_dilate = fullscreen(
            "depth of field dilate pipeline",
            &dof_pl,
            &dof_module,
            "fs_dof_dilate",
            DOF_TILE_FORMAT,
            None,
        );
        let dof = fullscreen(
            "depth of field pipeline",
            &dof_pl,
            &dof_module,
            "fs_dof",
            HDR_FORMAT,
            None,
        );

        let tonemap_module = shader(device, "tonemap", &[src::FULLSCREEN, src::TONEMAP]);
        let tonemap_pl = layout(device, "tonemap pl", &[&tonemap_layout]);
        let fxaa_module = shader(device, "fxaa", &[src::FULLSCREEN, src::FXAA]);
        let fxaa_pl = layout(device, "fxaa pl", &[&fxaa_layout]);
        // Same bindings as FXAA (one texture and a filtering sampler).
        let upscale_module = shader(device, "upscale", &[src::FULLSCREEN, src::UPSCALE]);
        let lines_module = shader(device, "lines", &[src::COMMON, src::FULLSCREEN, src::LINES]);
        let lines_pl = layout(device, "lines pl", &[&view_layout]);

        let mut pipelines = Self {
            view_layout,
            material_layout,
            lighting_layout,
            surface_layout,
            deform_layout,
            sky_layout,
            ssao_layout,
            ssao_sample_layout,
            blur_layout,
            bloom_layout,
            tonemap_layout,
            fxaa_layout,
            exposure_layout,
            resolve_layout,
            dof_layout,
            particle_depth_layout,
            particle_depth_ms_layout,
            mesh_module,
            custom: HashMap::new(),
            mesh_layouts,
            textured_material_layout,
            textured_layouts,
            shadow: [None, None],
            forward: HashMap::new(),
            overdraw: HashMap::new(),
            wire: HashMap::new(),
            surface: HashMap::new(),
            sky_module,
            sky_pl,
            sky: HashMap::new(),
            ssao_prepare,
            ssao,
            ssao_blur_h,
            ssao_blur_v,
            bloom_prefilter,
            bloom_downsample,
            bloom_upsample,
            exposure,
            resolve_module,
            resolve_pl,
            shadow_clear,
            dof_tile,
            dof_dilate,
            dof,
            tonemap_module,
            tonemap_pl,
            fxaa_module,
            fxaa_pl,
            upscale_module,
            lines_module,
            lines_pl,
            outputs: HashMap::new(),
        };
        // Rigid single-sample pipelines are needed by almost every frame: build them now.
        pipelines.ensure_mesh(device, false, 1);
        pipelines
    }

    /// Creates the shadow and forward pipelines for a vertex flavour and sample count, and
    /// the sky pipeline for the sample count, if they do not exist yet.
    /// The MSAA depth/normal resolve pipeline for `samples` per pixel. The count is a
    /// pipeline constant because GLSL ES cannot query it (`textureNumSamples`).
    pub(crate) fn resolve_pipeline(
        &self,
        device: &wgpu::Device,
        samples: u32,
    ) -> wgpu::RenderPipeline {
        fullscreen_pipeline(
            device,
            &FullscreenPipeline {
                label: "msaa resolve pipeline",
                layout: &self.resolve_pl,
                module: &self.resolve_module,
                fragment: "fs_resolve",
                format: NORMAL_FORMAT,
                blend: None,
                depth: Some(depth_state(true, wgpu::CompareFunction::Always)),
                constants: &[("SAMPLES", f64::from(samples))],
                samples: 1,
            },
        )
    }

    pub(crate) fn ensure_mesh(&mut self, device: &wgpu::Device, deformed: bool, samples: u32) {
        let flavour = usize::from(deformed);
        if self.shadow[flavour].is_none() {
            let shadow = Self::build_shadow(
                device,
                &self.mesh_layouts[flavour],
                &self.mesh_module,
                deformed,
                false,
            );
            self.shadow[flavour] = Some(shadow);
        }
        if !self.forward.contains_key(&(deformed, samples)) {
            let forward = Self::build_forward(
                device,
                &self.mesh_layouts[flavour],
                &self.mesh_module,
                deformed,
                samples,
                false,
            );
            self.forward.insert((deformed, samples), forward);
        }
        if !self.sky.contains_key(&samples) {
            let sky = fullscreen_pipeline(
                device,
                &FullscreenPipeline {
                    label: "sky pipeline",
                    layout: &self.sky_pl,
                    module: &self.sky_module,
                    fragment: "fs_sky",
                    format: HDR_FORMAT,
                    blend: None,
                    depth: Some(depth_state(false, wgpu::CompareFunction::GreaterEqual)),
                    constants: &[],
                    samples,
                },
            );
            self.sky.insert(samples, sky);
        }
    }

    /// Registers the mesh module of a custom shader under `key` (its pipelines are created
    /// by [`Self::ensure_custom`]).
    /// `textured`: its material groups have the textured layout.
    pub(crate) fn add_custom(&mut self, key: u32, module: wgpu::ShaderModule, textured: bool) {
        self.surface.retain(|&(shader, _), _| shader != key);
        self.custom.insert(
            key,
            CustomPipelines {
                module,
                textured,
                shadow: [None, None],
                forward: HashMap::new(),
                overdraw: HashMap::new(),
                wire: HashMap::new(),
            },
        );
    }

    /// Drops a custom shader's module and pipelines.
    pub(crate) fn remove_custom(&mut self, key: u32) {
        self.custom.remove(&key);
        self.surface.retain(|&(shader, _), _| shader != key);
    }

    /// What building a custom shader's missing pipelines for a flavour and sample count
    /// takes (`None` when the shader is not registered or nothing is missing). The build
    /// runs on any thread ([`CustomBuild::build`]); [`Self::install_custom`] takes the result.
    pub(crate) fn custom_build(
        &self,
        key: u32,
        deformed: bool,
        samples: u32,
    ) -> Option<CustomBuild> {
        let flavour = usize::from(deformed);
        let set = self.custom.get(&key)?;
        let shadow = set.shadow[flavour].is_none();
        let forward = !set.forward.contains_key(&(deformed, samples));
        (shadow || forward).then(|| CustomBuild {
            module: set.module.clone(),
            layouts: self.custom_layouts(set.textured, deformed).clone(),
            deformed,
            samples,
            shadow,
            forward,
        })
    }

    /// Stores pipelines built by [`CustomBuild::build`] (ignored when the shader was removed
    /// meanwhile; pipelines another build already stored are kept).
    pub(crate) fn install_custom(&mut self, key: u32, built: CustomBuilt) {
        let Some(set) = self.custom.get_mut(&key) else {
            return;
        };
        let flavour = usize::from(built.deformed);
        if let Some(shadow) = built.shadow
            && set.shadow[flavour].is_none()
        {
            set.shadow[flavour] = Some(shadow);
        }
        if let Some(forward) = built.forward {
            set.forward
                .entry((built.deformed, built.samples))
                .or_insert(forward);
        }
    }

    /// Whether a custom shader's pipelines for a flavour and sample count exist.
    pub(crate) fn has_custom(&self, key: u32, deformed: bool, samples: u32) -> bool {
        self.custom.get(&key).is_some_and(|set| {
            set.shadow[usize::from(deformed)].is_some()
                && set.forward.contains_key(&(deformed, samples))
        })
    }

    /// Shadow-caster pipelines of one vertex flavour. Custom shaders (`custom`) read the
    /// material group in every pass (their functions may sample the material's textures),
    /// so their depth-only pipelines use the masked layout.
    fn build_shadow(
        device: &wgpu::Device,
        layouts: &MeshLayoutSet,
        module: &wgpu::ShaderModule,
        deformed: bool,
        custom: bool,
    ) -> ShadowPipelines {
        let mut shadow_depth = depth_state(true, wgpu::CompareFunction::LessEqual);
        shadow_depth.format = SHADOW_FORMAT;
        shadow_depth.bias = wgpu::DepthBiasState {
            constant: 0,
            slope_scale: 1.5,
            clamp: 0.0,
        };
        // Open casters render both faces (the winding of mirrored transforms is irrelevant);
        // closed ones cull the faces towards the light.
        let depth_only =
            |label: &str, cull: Option<wgpu::Face>, front: wgpu::FrontFace, vertex: VertexStage| {
                Self::mesh_pipeline(
                    device,
                    &MeshPipelineDesc {
                        label,
                        module,
                        layout: if custom {
                            &layouts.masked
                        } else {
                            &layouts.depth_only
                        },
                        fragment: None,
                        depth: shadow_depth.clone(),
                        raster: (cull, front),
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        deformed,
                        vertex,
                        samples: 1,
                    },
                )
            };
        let shadow_set = |vertex: VertexStage| {
            (
                depth_only("shadow pipeline", None, wgpu::FrontFace::Ccw, vertex),
                [
                    depth_only(
                        "closed shadow pipeline",
                        Some(wgpu::Face::Front),
                        wgpu::FrontFace::Ccw,
                        vertex,
                    ),
                    depth_only(
                        "closed mirrored shadow pipeline",
                        Some(wgpu::Face::Front),
                        wgpu::FrontFace::Cw,
                        vertex,
                    ),
                ],
            )
        };
        let (shadow, shadow_closed) = shadow_set(VertexStage::Shadow);
        let slim = (!deformed && !custom).then(|| {
            let (shadow, shadow_closed) = shadow_set(VertexStage::SlimShadow);
            SlimShadowPipelines {
                shadow,
                shadow_closed,
            }
        });
        let shadow_mask = Self::mesh_pipeline(
            device,
            &MeshPipelineDesc {
                label: "masked shadow pipeline",
                module,
                layout: &layouts.masked,
                fragment: Some(MeshFragment {
                    entry: "fs_shadow_mask",
                    format: None,
                    blend: None,
                    constants: &[],
                }),
                depth: shadow_depth,
                raster: (None, wgpu::FrontFace::Ccw),
                topology: wgpu::PrimitiveTopology::TriangleList,
                deformed,
                vertex: VertexStage::Main,
                samples: 1,
            },
        );
        ShadowPipelines {
            shadow,
            shadow_closed,
            shadow_mask,
            slim,
        }
    }

    fn build_forward(
        device: &wgpu::Device,
        layouts: &MeshLayoutSet,
        module: &wgpu::ShaderModule,
        deformed: bool,
        samples: u32,
        custom: bool,
    ) -> ForwardPipelines {
        let reversed_write = depth_state(true, wgpu::CompareFunction::Greater);
        let reversed_test = depth_state(false, wgpu::CompareFunction::GreaterEqual);
        let build_with = |label: &str,
                          pl: &wgpu::PipelineLayout,
                          entry: &str,
                          format: wgpu::TextureFormat,
                          blend: Option<wgpu::BlendState>,
                          depth: &wgpu::DepthStencilState,
                          vertex: VertexStage| {
            MESH_VARIANTS.map(|raster| {
                Self::mesh_pipeline(
                    device,
                    &MeshPipelineDesc {
                        label,
                        module,
                        layout: pl,
                        fragment: Some(MeshFragment {
                            entry,
                            format: Some(format),
                            blend,
                            constants: &[],
                        }),
                        depth: depth.clone(),
                        raster,
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        deformed,
                        vertex,
                        samples,
                    },
                )
            })
        };
        let build = |label: &str,
                     pl: &wgpu::PipelineLayout,
                     entry: &str,
                     format: wgpu::TextureFormat,
                     blend: Option<wgpu::BlendState>,
                     depth: &wgpu::DepthStencilState| {
            build_with(label, pl, entry, format, blend, depth, VertexStage::Main)
        };
        ForwardPipelines {
            prepass_slim: (!deformed && !custom).then(|| {
                build_with(
                    "slim prepass pipeline",
                    &layouts.depth_only,
                    "fs_prepass_slim",
                    NORMAL_FORMAT,
                    None,
                    &reversed_write,
                    VertexStage::SlimPrepass,
                )
            }),
            prepass: build(
                "prepass pipeline",
                if custom {
                    &layouts.masked
                } else {
                    &layouts.depth_only
                },
                "fs_prepass",
                NORMAL_FORMAT,
                None,
                &reversed_write,
            ),
            prepass_mask: build(
                "masked prepass pipeline",
                &layouts.masked,
                "fs_prepass_mask",
                NORMAL_FORMAT,
                None,
                &reversed_write,
            ),
            main: build(
                "pbr pipeline",
                &layouts.main,
                "fs_main",
                HDR_FORMAT,
                None,
                &reversed_test,
            ),
            // Premultiplied alpha; depth tested against the opaque scene, never written.
            blend: build(
                "transparent pbr pipeline",
                &layouts.main,
                "fs_blend",
                HDR_FORMAT,
                Some(PREMULTIPLIED),
                &reversed_test,
            ),
            outline_seed: MESH_VARIANTS.map(|raster| {
                Self::mesh_pipeline(
                    device,
                    &MeshPipelineDesc {
                        label: "outline seed pipeline",
                        module,
                        layout: &layouts.main,
                        fragment: Some(MeshFragment {
                            entry: "fs_outline_seed",
                            format: Some(crate::renderer::OUTLINE_SEED_FORMAT),
                            blend: None,
                            constants: &[],
                        }),
                        depth: reversed_write.clone(),
                        raster,
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        deformed,
                        vertex: VertexStage::Main,
                        samples: 1,
                    },
                )
            }),
            // The hull's back faces only (front faces culled), written into the depth so
            // nearer geometry hides the outline.
            outline: [wgpu::FrontFace::Ccw, wgpu::FrontFace::Cw].map(|front_face| {
                Self::mesh_pipeline(
                    device,
                    &MeshPipelineDesc {
                        label: "outline pipeline",
                        module,
                        layout: &layouts.main,
                        fragment: Some(MeshFragment {
                            entry: "fs_outline",
                            format: Some(HDR_FORMAT),
                            blend: None,
                            constants: &[],
                        }),
                        depth: reversed_write.clone(),
                        raster: (Some(wgpu::Face::Front), front_face),
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        deformed,
                        vertex: VertexStage::Outline,
                        samples,
                    },
                )
            }),
        }
    }

    /// Makes sure the surface-capture pipelines of a batch's shader exist (custom shaders
    /// with their own module, so their `surface` and `vertex` hooks apply; the built-in
    /// ones for shaders not registered). Rendered with both faces (irradiance captures),
    /// so only the two windings exist.
    pub(crate) fn ensure_surface(&mut self, device: &wgpu::Device, shader: u32, deformed: bool) {
        let custom = self.custom.get(&shader);
        let key = (if custom.is_some() { shader } else { 0 }, deformed);
        if self.surface.contains_key(&key) {
            return;
        }
        let (module, layout) = match custom {
            Some(set) => (
                &set.module,
                &self.custom_layouts(set.textured, deformed).surface,
            ),
            None => (
                &self.mesh_module,
                &self.mesh_layouts[usize::from(deformed)].surface,
            ),
        };
        let pipelines = [wgpu::FrontFace::Ccw, wgpu::FrontFace::Cw].map(|front_face| {
            Self::mesh_pipeline(
                device,
                &MeshPipelineDesc {
                    label: "surface capture pipeline",
                    module,
                    layout,
                    fragment: Some(MeshFragment {
                        entry: "fs_surface",
                        format: Some(crate::renderer::SURFACE_ATLAS_FORMAT),
                        blend: None,
                        constants: &[],
                    }),
                    depth: depth_state(true, wgpu::CompareFunction::Greater),
                    raster: (None, front_face),
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    deformed,
                    vertex: VertexStage::Surface,
                    samples: 1,
                },
            )
        });
        self.surface.insert(key, pipelines);
    }

    /// The surface-capture pipelines of a batch's shader (see [`Self::ensure_surface`]),
    /// indexed by `mirrored`.
    pub(crate) fn surface_for(
        &self,
        shader: u32,
        deformed: bool,
    ) -> Option<&[wgpu::RenderPipeline; 2]> {
        let key = if self.custom.contains_key(&shader) {
            shader
        } else {
            0
        };
        self.surface.get(&(key, deformed))
    }

    /// Shadow pipelines of a flavour (created by [`Self::ensure_mesh`]).
    pub(crate) fn shadow(&self, deformed: bool) -> Option<&ShadowPipelines> {
        self.shadow[usize::from(deformed)].as_ref()
    }

    /// Forward pipelines of a flavour and sample count (created by [`Self::ensure_mesh`]).
    pub(crate) fn forward(&self, deformed: bool, samples: u32) -> Option<&ForwardPipelines> {
        self.forward.get(&(deformed, samples))
    }

    /// Forward pipelines of a batch's shader (see [`crate::uniforms::Batch::shader`]):
    /// the custom shader's when they exist, else the built-in ones.
    pub(crate) fn forward_for(
        &self,
        shader: u32,
        deformed: bool,
        samples: u32,
    ) -> Option<&ForwardPipelines> {
        let set = self.custom.get(&shader);
        let own = set.and_then(|set| set.forward.get(&(deformed, samples)));
        // A textured shader's groups do not fit the built-in layout.
        if set.is_some_and(|set| set.textured) {
            return own;
        }
        own.or_else(|| self.forward(deformed, samples))
    }

    /// Shadow pipelines of a batch's shader (custom when they exist, else built-in).
    pub(crate) fn shadow_for(&self, shader: u32, deformed: bool) -> Option<&ShadowPipelines> {
        let set = self.custom.get(&shader);
        let own = set.and_then(|set| set.shadow[usize::from(deformed)].as_ref());
        if set.is_some_and(|set| set.textured) {
            return own;
        }
        own.or_else(|| self.shadow(deformed))
    }

    /// Sky pipeline for a sample count (created by [`Self::ensure_mesh`]).
    pub(crate) fn sky(&self, samples: u32) -> Option<&wgpu::RenderPipeline> {
        self.sky.get(&samples)
    }

    /// Creates the overdraw pipelines (additive, no depth test) of a flavour and sample count.
    pub(crate) fn ensure_overdraw(&mut self, device: &wgpu::Device, deformed: bool, samples: u32) {
        if self.overdraw.contains_key(&(deformed, samples)) {
            return;
        }
        let set = Self::build_overdraw(
            device,
            &self.mesh_layouts[usize::from(deformed)],
            &self.mesh_module,
            deformed,
            samples,
        );
        self.overdraw.insert((deformed, samples), set);
    }

    /// The overdraw pipelines (additive, no depth test) of a module.
    fn build_overdraw(
        device: &wgpu::Device,
        layouts: &MeshLayoutSet,
        module: &wgpu::ShaderModule,
        deformed: bool,
        samples: u32,
    ) -> [wgpu::RenderPipeline; 4] {
        let depth = depth_state(false, wgpu::CompareFunction::Always);
        MESH_VARIANTS.map(|raster| {
            Self::mesh_pipeline(
                device,
                &MeshPipelineDesc {
                    label: "overdraw pipeline",
                    module,
                    layout: &layouts.masked,
                    fragment: Some(MeshFragment {
                        entry: "fs_overdraw",
                        format: Some(HDR_FORMAT),
                        blend: Some(ADDITIVE),
                        constants: &[],
                    }),
                    depth: depth.clone(),
                    raster,
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    deformed,
                    vertex: VertexStage::Main,
                    samples,
                },
            )
        })
    }

    /// Overdraw pipelines (created by [`Self::ensure_overdraw`]).
    pub(crate) fn overdraw(
        &self,
        deformed: bool,
        samples: u32,
    ) -> Option<&[wgpu::RenderPipeline; 4]> {
        self.overdraw.get(&(deformed, samples))
    }

    /// Creates the wireframe overlay pipeline (edge line lists drawn over the tonemapped
    /// image, depth tested against the resolved scene depth) for an output format.
    pub(crate) fn ensure_wire(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        deformed: bool,
    ) {
        if self.wire.contains_key(&(format, deformed)) {
            return;
        }
        let pipeline = Self::build_wire(
            device,
            &self.mesh_layouts[usize::from(deformed)],
            &self.mesh_module,
            format,
            deformed,
            false,
        );
        self.wire.insert((format, deformed), pipeline);
    }

    /// The wireframe overlay pipeline of a module. Custom shaders (`custom`) read the
    /// material group (their `vertex` function may sample the material's textures).
    fn build_wire(
        device: &wgpu::Device,
        layouts: &MeshLayoutSet,
        module: &wgpu::ShaderModule,
        format: wgpu::TextureFormat,
        deformed: bool,
        custom: bool,
    ) -> wgpu::RenderPipeline {
        let depth = depth_state(false, wgpu::CompareFunction::GreaterEqual);
        let constants = [("WIRE_ENCODE_SRGB", if format.is_srgb() { 0.0 } else { 1.0 })];
        Self::mesh_pipeline(
            device,
            &MeshPipelineDesc {
                label: "wireframe pipeline",
                module,
                layout: if custom {
                    &layouts.masked
                } else {
                    &layouts.depth_only
                },
                fragment: Some(MeshFragment {
                    entry: "fs_wire",
                    format: Some(format),
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    constants: &constants,
                }),
                depth,
                raster: (None, wgpu::FrontFace::Ccw),
                topology: wgpu::PrimitiveTopology::LineList,
                deformed,
                vertex: VertexStage::Wire,
                samples: 1,
            },
        )
    }

    /// What building a custom shader's debug-view pipelines takes: `None` when the shader
    /// is not registered or they were built (or refused) already. Call
    /// [`Self::install_custom_debug`] with the result of [`CustomDebugBuild::build`].
    pub(crate) fn custom_debug_build(
        &self,
        key: u32,
        debug: CustomDebug,
        deformed: bool,
    ) -> Option<CustomDebugBuild> {
        let set = self.custom.get(&key)?;
        let missing = match debug {
            CustomDebug::Overdraw { samples } => !set.overdraw.contains_key(&(deformed, samples)),
            CustomDebug::Wire { format } => !set.wire.contains_key(&(format, deformed)),
        };
        missing.then(|| CustomDebugBuild {
            module: set.module.clone(),
            layouts: self.custom_layouts(set.textured, deformed).clone(),
            debug,
            deformed,
        })
    }

    /// Stores debug-view pipelines of a custom shader (`None`: the GPU refused them; the
    /// view keeps using the built-in ones for this shader).
    pub(crate) fn install_custom_debug(
        &mut self,
        key: u32,
        debug: CustomDebug,
        deformed: bool,
        built: Option<CustomDebugBuilt>,
    ) {
        let Some(set) = self.custom.get_mut(&key) else {
            return;
        };
        match (debug, built) {
            (CustomDebug::Overdraw { samples }, Some(CustomDebugBuilt::Overdraw(p))) => {
                set.overdraw.insert((deformed, samples), Some(p));
            }
            (CustomDebug::Wire { format }, Some(CustomDebugBuilt::Wire(p))) => {
                set.wire.insert((format, deformed), Some(p));
            }
            (CustomDebug::Overdraw { samples }, _) => {
                set.overdraw.insert((deformed, samples), None);
            }
            (CustomDebug::Wire { format }, _) => {
                set.wire.insert((format, deformed), None);
            }
        }
    }

    /// Overdraw pipelines for draws of custom shader `shader` (0: built-in): the shader's
    /// own, which displace vertices like its lit pipelines, else the built-in ones (not for
    /// a textured shader, whose material groups the built-in layout cannot bind: its draws
    /// are left out of the view then).
    pub(crate) fn overdraw_for(
        &self,
        shader: u32,
        deformed: bool,
        samples: u32,
    ) -> Option<&[wgpu::RenderPipeline; 4]> {
        let set = self.custom.get(&shader);
        let own = set
            .and_then(|set| set.overdraw.get(&(deformed, samples)))
            .and_then(Option::as_ref);
        if set.is_some_and(|set| set.textured) {
            return own;
        }
        own.or_else(|| self.overdraw(deformed, samples))
    }

    /// The wireframe pipeline for draws of custom shader `shader` and whether it reads the
    /// material group (a custom one), else the built-in pipeline.
    pub(crate) fn wire_for(
        &self,
        shader: u32,
        format: wgpu::TextureFormat,
        deformed: bool,
    ) -> Option<(&wgpu::RenderPipeline, bool)> {
        self.custom
            .get(&shader)
            .and_then(|set| set.wire.get(&(format, deformed)))
            .and_then(Option::as_ref)
            .map(|p| (p, true))
            .or_else(|| self.wire(format, deformed).map(|p| (p, false)))
    }

    /// Wireframe overlay pipeline (created by [`Self::ensure_wire`]).
    pub(crate) fn wire(
        &self,
        format: wgpu::TextureFormat,
        deformed: bool,
    ) -> Option<&wgpu::RenderPipeline> {
        self.wire.get(&(format, deformed))
    }

    /// Tonemap, FXAA, debug-line and resampling pipelines for `format`, created on first use.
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
                samples: 1,
            },
        );
        let line_layout = [Some(wgpu::VertexBufferLayout {
            array_stride: size_of::<LineVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &LINE_ATTRIBUTES,
        })];
        let lines =
            |label: &str, compare: wgpu::CompareFunction, topology: wgpu::PrimitiveTopology| {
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
                        topology,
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
                samples: 1,
            },
        );
        let resample = |label: &str, fragment: &str| {
            fullscreen_pipeline(
                device,
                &FullscreenPipeline {
                    label,
                    layout: &self.fxaa_pl,
                    module: &self.upscale_module,
                    fragment,
                    format,
                    blend: None,
                    depth: None,
                    constants: &[],
                    samples: 1,
                },
            )
        };
        let pipelines = OutputPipelines {
            fxaa,
            tonemap,
            upscale: resample("render scale upscale pipeline", "fs_upscale_bicubic"),
            downscale: resample("render scale downscale pipeline", "fs_upscale_bilinear"),
            lines_depth: lines(
                "debug lines (depth tested)",
                wgpu::CompareFunction::GreaterEqual,
                wgpu::PrimitiveTopology::LineList,
            ),
            lines_overlay: lines(
                "debug lines (overlay)",
                wgpu::CompareFunction::Always,
                wgpu::PrimitiveTopology::LineList,
            ),
            triangles_depth: lines(
                "debug triangles (depth tested)",
                wgpu::CompareFunction::GreaterEqual,
                wgpu::PrimitiveTopology::TriangleList,
            ),
        };
        self.outputs.insert(format, pipelines.clone());
        pipelines
    }
}

/// Samplers shared by the passes, plus per-material samplers created on demand.
#[derive(Debug)]
pub(crate) struct Samplers {
    material: HashMap<SamplerOptions, wgpu::Sampler>,
    pub shadow: wgpu::Sampler,
    pub ibl: wgpu::Sampler,
    pub linear_clamp: wgpu::Sampler,
}

fn address_mode(wrap: TextureWrap) -> wgpu::AddressMode {
    match wrap {
        TextureWrap::Repeat => wgpu::AddressMode::Repeat,
        TextureWrap::Clamp => wgpu::AddressMode::ClampToEdge,
        TextureWrap::Mirror => wgpu::AddressMode::MirrorRepeat,
    }
}

impl Samplers {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shadow = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let mut samplers = Self {
            material: HashMap::new(),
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
        };
        samplers.material(device, SamplerOptions::default());
        samplers
    }

    /// The sampler for a texture's options (created on first use and shared; at most 18
    /// exist, so a material with a different sampler per texture costs no new objects).
    pub(crate) fn material(
        &mut self,
        device: &wgpu::Device,
        options: SamplerOptions,
    ) -> wgpu::Sampler {
        self.material
            .entry(options)
            .or_insert_with(|| {
                let (filter, mipmap, anisotropy) = match options.filter {
                    TextureFilter::Linear => {
                        (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Linear, 8)
                    }
                    TextureFilter::Nearest => (
                        wgpu::FilterMode::Nearest,
                        wgpu::MipmapFilterMode::Nearest,
                        1,
                    ),
                };
                device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("material sampler"),
                    address_mode_u: address_mode(options.wrap_u),
                    address_mode_v: address_mode(options.wrap_v),
                    address_mode_w: wgpu::AddressMode::Repeat,
                    mag_filter: filter,
                    min_filter: filter,
                    mipmap_filter: mipmap,
                    anisotropy_clamp: anisotropy,
                    ..Default::default()
                })
            })
            .clone()
    }
}
