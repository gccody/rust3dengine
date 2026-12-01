//! The [`Renderer`]: resource management and the per-frame render graph.

use std::collections::HashMap;
use std::sync::mpsc;

use glam::{Mat3, Mat4, Quat, Vec3, Vec4};
use wgpu::util::DeviceExt;

use crate::context::GpuContext;
use crate::error::RenderError;
use crate::frame::{AlphaMode, FrameDesc, MaterialParams, MeshHandle, TextureHandle};
use crate::gltf_import::{GltfMaterial, parse_gltf};
use crate::gpu_util::{self, GpuTexture, LDR_FORMAT, MipGenerator};
use crate::ibl::{Environment, EnvironmentOptions, IblGenerator};
use crate::image_data::{ProceduralSky, RgbaF32Image, decode_hdr, decode_rgba8};
use crate::math::Frustum;
use crate::mesh::{Aabb, MeshData};
use crate::pipelines::{OutputPipelines, Pipelines, Samplers};
use crate::pool::Pool;
use crate::shadow::{Cascade, CascadeParams, MAX_CASCADES, compute_cascades};
use crate::targets::{Readback, ShadowMap, TargetBuffers, Targets};
use crate::uniforms::{
    Batch, GpuDraw, LightsUniform, LineVertex, Params4, SSAO_SAMPLES, SortItem, SsaoUniform,
    ViewUniform, build_batches, clamp_radiance, merge_batches, select_point_lights, ssao_kernel,
    ssao_noise,
};

/// Number of view uniform slots: main camera + one per shadow cascade.
const VIEW_SLOTS: u64 = 1 + MAX_CASCADES as u64;
/// Resolution of the procedural sky panorama.
const PROCEDURAL_SKY_SIZE: (u32, u32) = (256, 128);

/// A node of an imported glTF model.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedNode {
    /// Node name (`node{index}` when unnamed).
    pub name: String,
    /// Parent node index into [`ImportedModel::nodes`].
    pub parent: Option<usize>,
    /// Local translation relative to the parent.
    pub translation: Vec3,
    /// Local rotation relative to the parent.
    pub rotation: Quat,
    /// Local scale relative to the parent.
    pub scale: Vec3,
    /// Meshes drawn at this node with their materials (one entry per glTF primitive).
    pub primitives: Vec<(MeshHandle, MaterialParams)>,
}

impl ImportedNode {
    /// Local transform matrix.
    #[must_use]
    pub fn local_transform(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }
}

/// Result of [`Renderer::import_gltf`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportedModel {
    /// All nodes in document order; parents are referenced by index.
    pub nodes: Vec<ImportedNode>,
    /// Every mesh created by the import (for [`Renderer::destroy_mesh`]).
    pub meshes: Vec<MeshHandle>,
    /// Every texture created by the import (for [`Renderer::destroy_texture`]).
    pub textures: Vec<TextureHandle>,
}

impl ImportedModel {
    /// Model-space transform of every node (parent transforms applied).
    ///
    /// Iterative, so arbitrarily deep hierarchies are fine. Nodes whose parent index is out of
    /// range are treated as roots; nodes on a parent cycle (only constructible by editing the
    /// public fields) use their local transform.
    #[must_use]
    pub fn world_transforms(&self) -> Vec<Mat4> {
        const UNVISITED: u8 = 0;
        const IN_PROGRESS: u8 = 1;
        const DONE: u8 = 2;
        let n = self.nodes.len();
        let mut out = vec![Mat4::IDENTITY; n];
        let mut state = vec![UNVISITED; n];
        let mut path: Vec<usize> = Vec::new();
        let parent_of = |i: usize| self.nodes[i].parent.filter(|&p| p < n && p != i);
        for start in 0..n {
            if state[start] == DONE {
                continue;
            }
            // Walk up until a resolved node, a root or a cycle.
            let mut base = Mat4::IDENTITY;
            let mut current = Some(start);
            while let Some(node) = current {
                match state[node] {
                    DONE => {
                        base = out[node];
                        break;
                    }
                    IN_PROGRESS => {
                        // Cycle: its members fall back to their local transforms.
                        let cycle_start = path
                            .iter()
                            .position(|&p| p == node)
                            .expect("in-progress nodes are on the path");
                        for &member in &path[cycle_start..] {
                            out[member] = self.nodes[member].local_transform();
                            state[member] = DONE;
                        }
                        path.truncate(cycle_start);
                        base = out[node];
                        break;
                    }
                    _ => {
                        state[node] = IN_PROGRESS;
                        path.push(node);
                        current = parent_of(node);
                    }
                }
            }
            // Resolve top-down.
            while let Some(node) = path.pop() {
                base *= self.nodes[node].local_transform();
                out[node] = base;
                state[node] = DONE;
            }
        }
        out
    }

    /// Indices of nodes without a parent.
    #[must_use]
    pub fn roots(&self) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| self.nodes[i].parent.is_none())
            .collect()
    }
}

#[derive(Debug)]
struct GpuMesh {
    vertex: Option<wgpu::Buffer>,
    index: Option<wgpu::Buffer>,
    index_count: u32,
    aabb: Option<Aabb>,
}

/// Buffer that grows (power of two) when more space is needed.
#[derive(Debug)]
struct GrowBuffer {
    buffer: wgpu::Buffer,
    label: &'static str,
    usage: wgpu::BufferUsages,
}

impl GrowBuffer {
    fn new(
        device: &wgpu::Device,
        label: &'static str,
        usage: wgpu::BufferUsages,
        size: u64,
    ) -> Self {
        let usage = usage | wgpu::BufferUsages::COPY_DST;
        Self {
            buffer: Self::create(device, label, usage, size),
            label,
            usage,
        }
    }

    fn create(
        device: &wgpu::Device,
        label: &str,
        usage: wgpu::BufferUsages,
        size: u64,
    ) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: size.max(256).next_power_of_two(),
            usage,
            mapped_at_creation: false,
        })
    }

    /// Ensures capacity for `size` bytes; returns `true` when the buffer was recreated.
    fn ensure(&mut self, device: &wgpu::Device, size: u64) -> bool {
        if size <= self.buffer.size() {
            return false;
        }
        self.buffer = Self::create(device, self.label, self.usage, size);
        true
    }
}

/// Per-frame scratch storage reused between frames to avoid allocations.
#[derive(Debug, Default)]
struct Scratch {
    draws: Vec<GpuDraw>,
    instances: Vec<u32>,
    visible: Vec<SortItem>,
    /// Visible alpha-blended draws with their squared camera distance.
    transparent: Vec<(f32, SortItem)>,
    sorted_transparent: Vec<SortItem>,
    casters: Vec<(SortItem, Aabb)>,
    cascade_items: Vec<SortItem>,
    lines: Vec<LineVertex>,
    material_keys: Vec<[Option<TextureHandle>; 5]>,
    material_lookup: HashMap<[Option<TextureHandle>; 5], usize>,
}

/// The wgpu renderer. See the crate documentation for an overview.
#[derive(Debug)]
pub struct Renderer {
    output_format: wgpu::TextureFormat,
    pipelines: Pipelines,
    samplers: Samplers,
    mipgen: MipGenerator,
    ibl: IblGenerator,
    environment: Environment,

    meshes: Pool<GpuMesh>,
    textures: Pool<GpuTexture>,
    white: GpuTexture,
    flat_normal: GpuTexture,
    black_view: wgpu::TextureView,
    noise_view: wgpu::TextureView,
    material_groups: HashMap<[Option<TextureHandle>; 5], wgpu::BindGroup>,

    view_buffer: wgpu::Buffer,
    view_stride: u64,
    draw_buffer: GrowBuffer,
    instance_buffer: GrowBuffer,
    line_buffer: GrowBuffer,
    lights_buffer: wgpu::Buffer,
    ssao_buffer: wgpu::Buffer,
    bloom_buffer: wgpu::Buffer,
    tonemap_buffer: wgpu::Buffer,
    sky_buffer: wgpu::Buffer,
    view_group: wgpu::BindGroup,

    targets: Option<Targets>,
    shadow_map: ShadowMap,
    lighting_group: Option<wgpu::BindGroup>,
    sky_group: Option<wgpu::BindGroup>,
    readback: Option<Readback>,
    scratch: Scratch,
}

fn uniform_buffer(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn solid_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    rgba: [u8; 4],
) -> GpuTexture {
    let texture = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        &rgba,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    GpuTexture { texture, view }
}

impl Renderer {
    /// Creates the renderer for output targets of `output_format` (any color format usable
    /// as a render attachment; for non-sRGB formats the sRGB transfer function is applied in
    /// the shader). Builds all pipelines, the BRDF LUT and the procedural sky environment.
    pub fn new(ctx: &GpuContext, output_format: wgpu::TextureFormat) -> Result<Self, RenderError> {
        if output_format.is_depth_stencil_format() || output_format.is_compressed() {
            return Err(RenderError::InvalidInput(format!(
                "{output_format:?} is not a color render target format"
            )));
        }
        let device = &ctx.device;
        let queue = &ctx.queue;
        let mut pipelines = Pipelines::new(device);
        let samplers = Samplers::new(device);
        let mipgen = MipGenerator::new(device);
        let ibl = IblGenerator::new(device, queue);
        let sky =
            ProceduralSky::default().to_equirect(PROCEDURAL_SKY_SIZE.0, PROCEDURAL_SKY_SIZE.1);
        let environment = ibl.generate(device, queue, &sky, &EnvironmentOptions::default())?;

        let white = solid_texture(device, queue, "white texture", [255, 255, 255, 255]);
        let flat_normal = solid_texture(device, queue, "flat normal texture", [128, 128, 255, 255]);
        let black = solid_texture(device, queue, "black texture", [0, 0, 0, 255]);
        let black_view = black.view.clone();
        let noise = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("ssao noise"),
                size: wgpu::Extent3d {
                    width: 4,
                    height: 4,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            bytemuck::cast_slice(&ssao_noise()),
        );
        let noise_view = noise.create_view(&wgpu::TextureViewDescriptor::default());

        let alignment = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let view_stride = (size_of::<ViewUniform>() as u64).div_ceil(alignment) * alignment;
        let view_buffer = uniform_buffer(device, "view uniforms", view_stride * VIEW_SLOTS);
        let storage = wgpu::BufferUsages::STORAGE;
        let draw_buffer = GrowBuffer::new(
            device,
            "draw data",
            storage,
            64 * size_of::<GpuDraw>() as u64,
        );
        let instance_buffer = GrowBuffer::new(device, "instance indices", storage, 1024);
        let line_buffer = GrowBuffer::new(device, "debug lines", wgpu::BufferUsages::VERTEX, 4096);
        let view_group = Self::create_view_group(
            device,
            &pipelines,
            &view_buffer,
            &draw_buffer.buffer,
            &instance_buffer.buffer,
        );

        let ssao_buffer = uniform_buffer(device, "ssao params", size_of::<SsaoUniform>() as u64);
        let params4 = size_of::<Params4>() as u64;
        let renderer = Self {
            output_format,
            samplers,
            mipgen,
            ibl,
            environment,
            meshes: Pool::default(),
            textures: Pool::default(),
            white,
            flat_normal,
            black_view,
            noise_view,
            material_groups: HashMap::new(),
            view_buffer,
            view_stride,
            draw_buffer,
            instance_buffer,
            line_buffer,
            lights_buffer: uniform_buffer(device, "lights", size_of::<LightsUniform>() as u64),
            ssao_buffer,
            bloom_buffer: uniform_buffer(device, "bloom params", params4),
            tonemap_buffer: uniform_buffer(device, "tonemap params", params4),
            sky_buffer: uniform_buffer(device, "sky params", params4),
            view_group,
            targets: None,
            shadow_map: ShadowMap::new(device, 1024, 1),
            lighting_group: None,
            sky_group: None,
            readback: None,
            scratch: Scratch::default(),
            pipelines: {
                // Pre-create the pipelines for the primary output and readback formats.
                pipelines.output(device, output_format);
                pipelines.output(device, Readback::FORMAT);
                pipelines
            },
        };
        Ok(renderer)
    }

    /// The output format passed to [`Self::new`].
    #[must_use]
    pub fn output_format(&self) -> wgpu::TextureFormat {
        self.output_format
    }

    fn create_view_group(
        device: &wgpu::Device,
        pipelines: &Pipelines,
        view: &wgpu::Buffer,
        draws: &wgpu::Buffer,
        instances: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("view bind group"),
            layout: &pipelines.view_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: view,
                        offset: 0,
                        size: wgpu::BufferSize::new(size_of::<ViewUniform>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: draws.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: instances.as_entire_binding(),
                },
            ],
        })
    }

    // ------------------------------------------------------------------------------------
    // Meshes

    /// Uploads a mesh. Invalid data (indices out of range, NaN attributes, too large for the
    /// device) is logged and produces an empty mesh whose draws are skipped; use
    /// [`Self::try_create_mesh`] to handle the error instead.
    pub fn create_mesh(&mut self, ctx: &GpuContext, data: &MeshData) -> MeshHandle {
        match self.try_create_mesh(ctx, data) {
            Ok(handle) => handle,
            Err(e) => {
                log::error!("create_mesh: {e}; creating an empty mesh instead");
                self.insert_mesh(GpuMesh {
                    vertex: None,
                    index: None,
                    index_count: 0,
                    aabb: None,
                })
            }
        }
    }

    /// Uploads a mesh, returning an error for invalid data.
    pub fn try_create_mesh(
        &mut self,
        ctx: &GpuContext,
        data: &MeshData,
    ) -> Result<MeshHandle, RenderError> {
        data.validate()?;
        let max = ctx.device.limits().max_buffer_size;
        let vertex_bytes = size_of_val(data.vertices.as_slice()) as u64;
        let index_bytes = size_of_val(data.indices.as_slice()) as u64;
        if vertex_bytes > max || index_bytes > max {
            return Err(RenderError::LimitExceeded(format!(
                "mesh needs {vertex_bytes} vertex / {index_bytes} index bytes, device maximum buffer size is {max}"
            )));
        }
        let index_count = u32::try_from(data.indices.len())
            .map_err(|_| RenderError::LimitExceeded("more than u32::MAX indices".into()))?;
        let (vertex, index) = if data.indices.is_empty() {
            (None, None)
        } else {
            (
                Some(
                    ctx.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("mesh vertices"),
                            contents: bytemuck::cast_slice(&data.vertices),
                            usage: wgpu::BufferUsages::VERTEX,
                        }),
                ),
                Some(
                    ctx.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("mesh indices"),
                            contents: bytemuck::cast_slice(&data.indices),
                            usage: wgpu::BufferUsages::INDEX,
                        }),
                ),
            )
        };
        Ok(self.insert_mesh(GpuMesh {
            vertex,
            index,
            index_count: if data.indices.is_empty() {
                0
            } else {
                index_count
            },
            aabb: data.aabb(),
        }))
    }

    fn insert_mesh(&mut self, mesh: GpuMesh) -> MeshHandle {
        let (index, generation) = self.meshes.insert(mesh);
        MeshHandle { index, generation }
    }

    /// Local-space bounds of a mesh (`None` for unknown handles and empty meshes).
    #[must_use]
    pub fn mesh_bounds(&self, mesh: MeshHandle) -> Option<Aabb> {
        self.meshes.get(mesh.index, mesh.generation)?.aabb
    }

    /// Frees a mesh. Returns `false` if the handle was already invalid.
    pub fn destroy_mesh(&mut self, mesh: MeshHandle) -> bool {
        self.meshes.remove(mesh.index, mesh.generation).is_some()
    }

    /// Number of live meshes.
    #[must_use]
    pub fn mesh_count(&self) -> usize {
        self.meshes.len()
    }

    // ------------------------------------------------------------------------------------
    // Textures

    /// Decodes a PNG or JPEG image and uploads it with a full mip chain. `srgb` selects
    /// sRGB (color) or linear (data) sampling.
    pub fn create_texture_from_bytes(
        &mut self,
        ctx: &GpuContext,
        bytes: &[u8],
        srgb: bool,
    ) -> Result<TextureHandle, RenderError> {
        let image = decode_rgba8(bytes)?;
        self.create_texture_rgba8(ctx, image.width, image.height, &image.pixels, srgb)
    }

    /// Uploads tightly packed RGBA8 pixels with a full mip chain.
    pub fn create_texture_rgba8(
        &mut self,
        ctx: &GpuContext,
        width: u32,
        height: u32,
        pixels: &[u8],
        srgb: bool,
    ) -> Result<TextureHandle, RenderError> {
        let texture = gpu_util::upload_rgba8(
            &ctx.device,
            &ctx.queue,
            &mut self.mipgen,
            width,
            height,
            pixels,
            srgb,
            "user texture",
        )?;
        let (index, generation) = self.textures.insert(texture);
        Ok(TextureHandle { index, generation })
    }

    /// Frees a texture. Materials still referencing it fall back to defaults.
    pub fn destroy_texture(&mut self, texture: TextureHandle) -> bool {
        let removed = self
            .textures
            .remove(texture.index, texture.generation)
            .is_some();
        if removed {
            self.material_groups
                .retain(|key, _| !key.contains(&Some(texture)));
        }
        removed
    }

    /// Size in pixels of a texture (`None` for unknown handles).
    #[must_use]
    pub fn texture_size(&self, texture: TextureHandle) -> Option<(u32, u32)> {
        self.textures
            .get(texture.index, texture.generation)
            .map(|t| (t.texture.width(), t.texture.height()))
    }

    /// Number of live textures.
    #[must_use]
    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }

    // ------------------------------------------------------------------------------------
    // glTF

    /// Imports a glTF/GLB document: uploads meshes and textures and returns the node
    /// hierarchy with per-primitive materials. External files are requested through
    /// `loader` (relative URI -> bytes). On error nothing stays allocated.
    pub fn import_gltf(
        &mut self,
        ctx: &GpuContext,
        bytes: &[u8],
        loader: &dyn Fn(&str) -> Option<Vec<u8>>,
    ) -> Result<ImportedModel, RenderError> {
        let scene = parse_gltf(bytes, loader)?;
        self.import_parsed_gltf(ctx, &scene)
    }

    /// Uploads a glTF document already parsed with
    /// [`crate::gltf_import::parse_gltf`] (which can run on another thread:
    /// loaders decode models off the main thread and only upload here). On
    /// error nothing stays allocated.
    pub fn import_parsed_gltf(
        &mut self,
        ctx: &GpuContext,
        scene: &crate::gltf_import::GltfScene,
    ) -> Result<ImportedModel, RenderError> {
        let mut model = ImportedModel::default();
        let result = self.upload_gltf(ctx, scene, &mut model);
        if let Err(e) = result {
            for mesh in model.meshes.drain(..) {
                self.destroy_mesh(mesh);
            }
            for texture in model.textures.drain(..) {
                self.destroy_texture(texture);
            }
            return Err(e);
        }
        Ok(model)
    }

    fn upload_gltf(
        &mut self,
        ctx: &GpuContext,
        scene: &crate::gltf_import::GltfScene,
        model: &mut ImportedModel,
    ) -> Result<(), RenderError> {
        for tex in &scene.textures {
            let handle = self.create_texture_rgba8(
                ctx,
                tex.image.width,
                tex.image.height,
                &tex.image.pixels,
                tex.srgb,
            )?;
            model.textures.push(handle);
        }
        let to_params = |m: &GltfMaterial, textures: &[TextureHandle]| MaterialParams {
            base_color: m.base_color,
            metallic: m.metallic,
            roughness: m.roughness,
            emissive: m.emissive,
            emissive_strength: m.emissive_strength,
            normal_scale: m.normal_scale,
            occlusion_strength: m.occlusion_strength,
            base_color_texture: m.base_color_texture.and_then(|i| textures.get(i).copied()),
            metallic_roughness_texture: m
                .metallic_roughness_texture
                .and_then(|i| textures.get(i).copied()),
            normal_texture: m.normal_texture.and_then(|i| textures.get(i).copied()),
            occlusion_texture: m.occlusion_texture.and_then(|i| textures.get(i).copied()),
            emissive_texture: m.emissive_texture.and_then(|i| textures.get(i).copied()),
            double_sided: m.double_sided,
            alpha_mode: m.alpha_mode,
        };
        let default_material = to_params(&GltfMaterial::default(), &[]);
        let materials: Vec<MaterialParams> = scene
            .materials
            .iter()
            .map(|m| to_params(m, &model.textures))
            .collect();
        let mut mesh_primitives: Vec<Vec<(MeshHandle, MaterialParams)>> = Vec::new();
        for primitives in &scene.meshes {
            let mut list = Vec::new();
            for p in primitives {
                let handle = self.try_create_mesh(ctx, &p.mesh)?;
                model.meshes.push(handle);
                let material = p
                    .material
                    .and_then(|i| materials.get(i).copied())
                    .unwrap_or(default_material);
                list.push((handle, material));
            }
            mesh_primitives.push(list);
        }
        model.nodes = scene
            .nodes
            .iter()
            .map(|n| ImportedNode {
                name: n.name.clone(),
                parent: n.parent,
                translation: n.translation,
                rotation: n.rotation,
                scale: n.scale,
                primitives: n
                    .mesh
                    .and_then(|m| mesh_primitives.get(m).cloned())
                    .unwrap_or_default(),
            })
            .collect();
        Ok(())
    }

    // ------------------------------------------------------------------------------------
    // Environment

    /// Sets the environment from a Radiance `.hdr` equirectangular panorama, or restores the
    /// procedural gradient sky with `None`. Irradiance, specular prefiltering and the skybox
    /// cubemap are computed on the GPU. On error the previous environment stays active.
    pub fn set_environment_hdr(
        &mut self,
        ctx: &GpuContext,
        hdr_bytes: Option<&[u8]>,
    ) -> Result<(), RenderError> {
        self.set_environment_hdr_with_options(ctx, hdr_bytes, &EnvironmentOptions::default())
    }

    /// [`Self::set_environment_hdr`] with processing options (e.g. sun clamping).
    pub fn set_environment_hdr_with_options(
        &mut self,
        ctx: &GpuContext,
        hdr_bytes: Option<&[u8]>,
        options: &EnvironmentOptions,
    ) -> Result<(), RenderError> {
        let image = match hdr_bytes {
            Some(bytes) => decode_hdr(bytes)?,
            None => {
                ProceduralSky::default().to_equirect(PROCEDURAL_SKY_SIZE.0, PROCEDURAL_SKY_SIZE.1)
            }
        };
        self.set_environment_image(ctx, &image, options)
    }

    /// Sets the environment from a procedural gradient sky with custom colors.
    pub fn set_environment_procedural(
        &mut self,
        ctx: &GpuContext,
        sky: &ProceduralSky,
    ) -> Result<(), RenderError> {
        let image = sky.to_equirect(PROCEDURAL_SKY_SIZE.0, PROCEDURAL_SKY_SIZE.1);
        self.set_environment_image(ctx, &image, &EnvironmentOptions::default())
    }

    /// Sets the environment from an already decoded linear RGBA32F equirectangular image.
    pub fn set_environment_image(
        &mut self,
        ctx: &GpuContext,
        image: &RgbaF32Image,
        options: &EnvironmentOptions,
    ) -> Result<(), RenderError> {
        self.environment = self.ibl.generate(&ctx.device, &ctx.queue, image, options)?;
        self.lighting_group = None;
        self.sky_group = None;
        Ok(())
    }

    // ------------------------------------------------------------------------------------
    // Rendering

    /// Renders `frame` into `target`, which must be a `width` x `height` view of a texture
    /// with [`Self::output_format`] and `RENDER_ATTACHMENT` usage. Size-dependent resources
    /// are recreated when the size changes. Commands are submitted before returning.
    /// Zero-sized or oversized (beyond the device texture limit) requests are skipped.
    pub fn render(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) {
        self.render_with_format(ctx, frame, target, self.output_format, width, height);
    }

    /// Like [`Self::render`] for a target of a different color `format` than the one the
    /// renderer was created with (pipelines for new formats are created on first use).
    pub fn render_with_format(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) {
        if width == 0 || height == 0 {
            return;
        }
        let max = ctx.device.limits().max_texture_dimension_2d;
        if width > max || height > max {
            log::error!(
                "render: {width}x{height} exceeds the device maximum texture size {max}; frame skipped"
            );
            return;
        }
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ember frame"),
            });
        self.encode_frame(ctx, &mut encoder, frame, target, format, width, height);
        ctx.queue.submit([encoder.finish()]);
    }

    /// Renders offscreen and reads the result back as tightly packed sRGB-encoded RGBA8
    /// (`width * height * 4` bytes, top row first).
    pub fn render_to_rgba(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, RenderError> {
        self.render_to_rgba_with_overlay(ctx, frame, width, height, &mut |_, _, _, _| {})
    }

    /// Like [`Self::render_to_rgba`], letting `overlay` encode extra passes
    /// (e.g. a 2D HUD) into the frame's color target before readback. The
    /// overlay receives the context, the frame's encoder, the target view
    /// and its format; it must load (not clear) the existing contents.
    pub fn render_to_rgba_with_overlay(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        width: u32,
        height: u32,
        overlay: &mut dyn FnMut(
            &GpuContext,
            &mut wgpu::CommandEncoder,
            &wgpu::TextureView,
            wgpu::TextureFormat,
        ),
    ) -> Result<Vec<u8>, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidInput(format!(
                "cannot render a {width}x{height} image"
            )));
        }
        let max = ctx.device.limits().max_texture_dimension_2d;
        if width > max || height > max {
            return Err(RenderError::LimitExceeded(format!(
                "{width}x{height} exceeds the device maximum of {max}"
            )));
        }
        if self
            .readback
            .as_ref()
            .is_none_or(|r| r.width != width || r.height != height)
        {
            self.readback = Some(Readback::new(&ctx.device, width, height));
        }
        let readback = self.readback.take().expect("readback target created above");
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ember readback frame"),
            });
        self.encode_frame(
            ctx,
            &mut encoder,
            frame,
            &readback.view,
            Readback::FORMAT,
            width,
            height,
        );
        overlay(ctx, &mut encoder, &readback.view, Readback::FORMAT);
        encoder.copy_texture_to_buffer(
            readback.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(readback.padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        ctx.queue.submit([encoder.finish()]);
        let result = Self::read_buffer(ctx, &readback);
        self.readback = Some(readback);
        result
    }

    fn read_buffer(ctx: &GpuContext, readback: &Readback) -> Result<Vec<u8>, RenderError> {
        let (tx, rx) = mpsc::channel();
        readback
            .buffer
            .map_async(wgpu::MapMode::Read, .., move |result| {
                // The receiver only disappears if this function already returned.
                let _ = tx.send(result);
            });
        ctx.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| RenderError::Readback(e.to_string()))?;
        rx.recv()
            .map_err(|e| RenderError::Readback(e.to_string()))?
            .map_err(|e| RenderError::Readback(e.to_string()))?;
        let row = readback.width as usize * 4;
        let mut pixels = Vec::with_capacity(row * readback.height as usize);
        {
            let mapped = readback
                .buffer
                .get_mapped_range(..)
                .map_err(|e| RenderError::Readback(e.to_string()))?;
            for chunk in mapped
                .chunks(readback.padded_row as usize)
                .take(readback.height as usize)
            {
                pixels.extend_from_slice(&chunk[..row]);
            }
        }
        readback.buffer.unmap();
        Ok(pixels)
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        if self
            .targets
            .as_ref()
            .is_some_and(|t| t.width == width && t.height == height)
        {
            return;
        }
        self.targets = Some(Targets::new(
            device,
            &self.pipelines,
            &self.samplers,
            &TargetBuffers {
                ssao: &self.ssao_buffer,
                bloom: &self.bloom_buffer,
                tonemap: &self.tonemap_buffer,
                noise_view: &self.noise_view,
                black_view: &self.black_view,
            },
            width,
            height,
        ));
        self.lighting_group = None;
    }

    fn ensure_shadow_map(&mut self, device: &wgpu::Device, resolution: u32, cascades: u32) {
        let resolution = resolution.min(device.limits().max_texture_dimension_2d);
        if self.shadow_map.resolution == resolution && self.shadow_map.cascades == cascades {
            return;
        }
        self.shadow_map = ShadowMap::new(device, resolution, cascades);
        self.lighting_group = None;
    }

    fn ensure_lighting_groups(&mut self, device: &wgpu::Device) {
        if self.lighting_group.is_none() {
            let targets = self
                .targets
                .as_ref()
                .expect("targets exist before lighting");
            self.lighting_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lighting bind group"),
                layout: &self.pipelines.lighting_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.lights_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&self.shadow_map.array_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.samplers.shadow),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(
                            &self.environment.irradiance_view,
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(
                            &self.environment.prefiltered_view,
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(&self.ibl.brdf_lut_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::Sampler(&self.samplers.ibl),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(&targets.ao_view),
                    },
                ],
            }));
        }
        if self.sky_group.is_none() {
            self.sky_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sky bind group"),
                layout: &self.pipelines.sky_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&self.environment.env_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.samplers.ibl),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.sky_buffer.as_entire_binding(),
                    },
                ],
            }));
        }
    }

    fn texture_view(
        &self,
        handle: Option<TextureHandle>,
        fallback: &GpuTexture,
    ) -> wgpu::TextureView {
        handle
            .and_then(|h| self.textures.get(h.index, h.generation))
            .map_or_else(|| fallback.view.clone(), |t| t.view.clone())
    }

    fn ensure_material_group(&mut self, device: &wgpu::Device, key: [Option<TextureHandle>; 5]) {
        if self.material_groups.contains_key(&key) {
            return;
        }
        let views = [
            self.texture_view(key[0], &self.white),
            self.texture_view(key[1], &self.white),
            self.texture_view(key[2], &self.flat_normal),
            self.texture_view(key[3], &self.white),
            self.texture_view(key[4], &self.white),
        ];
        let mut entries: Vec<wgpu::BindGroupEntry<'_>> = views
            .iter()
            .enumerate()
            .map(|(i, v)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: wgpu::BindingResource::TextureView(v),
            })
            .collect();
        entries.push(wgpu::BindGroupEntry {
            binding: 5,
            resource: wgpu::BindingResource::Sampler(&self.samplers.material),
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("material bind group"),
            layout: &self.pipelines.material_layout,
            entries: &entries,
        });
        self.material_groups.insert(key, group);
    }

    fn encode_frame(
        &mut self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        frame: &FrameDesc<'_>,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) {
        let device = &ctx.device;
        let shadow_settings = &frame.settings.shadows;
        self.ensure_targets(device, width, height);
        self.ensure_shadow_map(
            device,
            shadow_settings.clamped_resolution(),
            shadow_settings.cascade_count(),
        );
        self.ensure_lighting_groups(device);

        let mut scratch = std::mem::take(&mut self.scratch);
        let plan = self.prepare_frame(ctx, frame, format, width, height, &mut scratch);
        self.encode_passes(encoder, &plan, &scratch, target);
        self.scratch = scratch;
    }

    /// CPU side of a frame: culling, batching, cascade fitting and all buffer uploads.
    fn prepare_frame(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        scratch: &mut Scratch,
    ) -> FramePlan {
        let device = &ctx.device;
        let settings = frame.settings;
        let shadow_settings = &settings.shadows;
        let output = self.pipelines.output(device, format);
        // FXAA reads an sRGB-encoded intermediate written by the LDR tonemap variant.
        let ldr_output = settings
            .fxaa
            .then(|| self.pipelines.output(device, LDR_FORMAT));

        let view = FrameCamera::new(&frame.camera, width, height);
        let sun = frame
            .sun
            .filter(|s| s.direction.is_finite() && s.direction.length_squared() > 1e-12);
        let sun_dir = sun.map(|s| s.direction.normalize());
        let shadows_active = sun.is_some_and(|s| s.cast_shadows) && shadow_settings.enabled;

        let (main_batches, transparent_batches) =
            self.collect_draws(device, frame, &view, shadows_active, scratch);
        let mut cascades = Vec::new();
        let mut cascade_batches = Vec::new();
        if let (true, Some(dir)) = (shadows_active, sun_dir) {
            let caster_min_depth = scratch
                .casters
                .iter()
                .flat_map(|(_, aabb)| aabb.corners())
                .map(|c| c.dot(dir))
                .reduce(f32::min);
            cascades = compute_cascades(&CascadeParams {
                view: view.view,
                fov_y: view.fov,
                aspect: view.aspect,
                near: view.near,
                shadow_far: view
                    .far
                    .min(shadow_settings.max_distance.max(view.near * 2.0)),
                light_dir: dir,
                count: shadow_settings.cascade_count(),
                resolution: self.shadow_map.resolution,
                split_lambda: shadow_settings.split_lambda,
                caster_min_depth,
            });
            for cascade in &cascades {
                let cf = Frustum::from_view_proj(&cascade.view_proj);
                scratch.cascade_items.clear();
                scratch.cascade_items.extend(
                    scratch
                        .casters
                        .iter()
                        .filter(|(_, aabb)| cf.intersects_aabb(aabb))
                        .map(|(item, _)| *item),
                );
                cascade_batches.push(build_batches(
                    &mut scratch.cascade_items,
                    &mut scratch.instances,
                ));
            }
        }

        self.upload_draws(ctx, scratch);
        self.upload_views(ctx, &view, &cascades);
        self.upload_lights(ctx, frame, &view, sun.zip(sun_dir), &cascades);
        let bloom_active = self.upload_post_params(ctx, settings, &view);
        let (depth_line_vertices, line_vertices) = self.upload_lines(ctx, frame, scratch);

        FramePlan {
            output,
            ldr_output,
            main_batches,
            transparent_batches,
            cascade_batches,
            ssao_enabled: settings.ssao.enabled,
            bloom_active,
            show_skybox: settings.show_skybox,
            clear_color: if settings.clear_color.is_finite() {
                settings.clear_color
            } else {
                Vec3::ZERO
            },
            depth_line_vertices,
            line_vertices,
        }
    }

    /// Fills the draw data, culls against the camera and collects shadow casters.
    /// Returns the opaque/masked batches and the back-to-front sorted transparent batches.
    fn collect_draws(
        &mut self,
        device: &wgpu::Device,
        frame: &FrameDesc<'_>,
        view: &FrameCamera,
        shadows_active: bool,
        scratch: &mut Scratch,
    ) -> (Vec<Batch>, Vec<Batch>) {
        scratch.draws.clear();
        scratch.instances.clear();
        scratch.visible.clear();
        scratch.transparent.clear();
        scratch.casters.clear();
        scratch.material_keys.clear();
        scratch.material_lookup.clear();
        for item in frame.draws {
            let Some(mesh) = self.meshes.get(item.mesh.index, item.mesh.generation) else {
                continue;
            };
            let Some(aabb) = mesh.aabb else { continue };
            if mesh.index_count == 0 || !item.transform.is_finite() {
                continue;
            }
            let world = aabb.transformed(&item.transform);
            let draw_index = scratch.draws.len() as u32;
            scratch.draws.push(GpuDraw::new(item));
            let key = item.material.texture_key();
            let material = *scratch.material_lookup.entry(key).or_insert_with(|| {
                scratch.material_keys.push(key);
                scratch.material_keys.len() - 1
            });
            let blend = item.material.alpha_mode == AlphaMode::Blend;
            let masked = matches!(item.material.alpha_mode, AlphaMode::Mask(_));
            let sort = SortItem {
                double_sided: item.material.double_sided,
                mirrored: Mat3::from_mat4(item.transform).determinant() < 0.0,
                masked,
                material,
                mesh: item.mesh.index as usize,
                draw: draw_index,
            };
            if view.frustum.intersects_aabb(&world) {
                if blend {
                    let distance = (world.center() - view.position).length_squared();
                    scratch.transparent.push((distance, sort));
                } else {
                    scratch.visible.push(sort);
                }
            }
            // Blended surfaces cast no shadow; masked ones cast cut-out shadows.
            if shadows_active && item.cast_shadows && !blend {
                // Shadow batches ignore culling mode; only masked casters need the material.
                let caster = SortItem {
                    double_sided: false,
                    mirrored: false,
                    material: if masked { material } else { 0 },
                    ..sort
                };
                scratch.casters.push((caster, world));
            }
        }
        for &key in &scratch.material_keys {
            self.ensure_material_group(device, key);
        }
        let main = build_batches(&mut scratch.visible, &mut scratch.instances);
        // Back to front; ties keep submission order so the result is deterministic.
        scratch
            .transparent
            .sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.draw.cmp(&b.1.draw)));
        scratch.sorted_transparent.clear();
        scratch
            .sorted_transparent
            .extend(scratch.transparent.iter().map(|(_, item)| *item));
        let transparent = merge_batches(&scratch.sorted_transparent, &mut scratch.instances);
        (main, transparent)
    }

    fn material_group(&self, scratch: &Scratch, material: usize) -> &wgpu::BindGroup {
        self.material_groups
            .get(&scratch.material_keys[material])
            .expect("material bind groups are created before encoding")
    }

    fn upload_draws(&mut self, ctx: &GpuContext, scratch: &Scratch) {
        let (device, queue) = (&ctx.device, &ctx.queue);
        let draw_bytes: &[u8] = bytemuck::cast_slice(&scratch.draws);
        let instance_bytes: &[u8] = bytemuck::cast_slice(&scratch.instances);
        let grew_draws = self.draw_buffer.ensure(device, draw_bytes.len() as u64);
        let grew_instances = self
            .instance_buffer
            .ensure(device, instance_bytes.len() as u64);
        if grew_draws || grew_instances {
            self.view_group = Self::create_view_group(
                device,
                &self.pipelines,
                &self.view_buffer,
                &self.draw_buffer.buffer,
                &self.instance_buffer.buffer,
            );
        }
        if !draw_bytes.is_empty() {
            queue.write_buffer(&self.draw_buffer.buffer, 0, draw_bytes);
        }
        if !instance_bytes.is_empty() {
            queue.write_buffer(&self.instance_buffer.buffer, 0, instance_bytes);
        }
    }

    fn upload_views(&self, ctx: &GpuContext, view: &FrameCamera, cascades: &[Cascade]) {
        let main_view =
            ViewUniform::new(view.view, view.proj, view.position, view.width, view.height);
        ctx.queue
            .write_buffer(&self.view_buffer, 0, bytemuck::bytes_of(&main_view));
        for (i, cascade) in cascades.iter().enumerate() {
            let slot = ViewUniform::from_view_proj(cascade.view_proj);
            ctx.queue.write_buffer(
                &self.view_buffer,
                self.view_stride * (i as u64 + 1),
                bytemuck::bytes_of(&slot),
            );
        }
    }

    fn upload_lights(
        &self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        view: &FrameCamera,
        sun: Option<(crate::frame::DirectionalLightDesc, Vec3)>,
        cascades: &[Cascade],
    ) {
        let settings = frame.settings;
        let shadow_settings = &settings.shadows;
        let mut lights: LightsUniform = bytemuck::Zeroable::zeroed();
        if let Some((sun, dir)) = sun {
            let color = if sun.color.is_finite() && sun.intensity.is_finite() {
                clamp_radiance(sun.color.max(Vec3::ZERO) * sun.intensity.max(0.0))
            } else {
                Vec3::ZERO
            };
            lights.sun_direction = (-dir).extend(1.0).to_array();
            lights.sun_color = color
                .extend(if cascades.is_empty() { 0.0 } else { 1.0 })
                .to_array();
        }
        let mut splits = [f32::MAX; 4];
        let mut texels = [0.0; 4];
        let mut biases = [0.0; 4];
        for (i, c) in cascades.iter().enumerate() {
            lights.cascade_view_proj[i] = c.view_proj.to_cols_array_2d();
            splits[i] = c.split_far;
            texels[i] = c.texel_world_size;
            biases[i] = finite_or(shadow_settings.depth_bias, 1.0).max(0.0) * c.texel_world_size
                / c.depth_range.max(1e-6);
        }
        lights.cascade_splits = splits;
        lights.cascade_texel = texels;
        lights.cascade_bias = biases;
        let shadow_end = cascades.last().map_or(0.0, |c| c.split_far);
        lights.shadow_params = [
            finite_or(shadow_settings.normal_bias, 1.5).max(0.0),
            finite_or(shadow_settings.pcf_radius, 1.5).clamp(0.0, 16.0),
            cascades.len() as f32,
            1.0 / self.shadow_map.resolution as f32,
        ];
        lights.shadow_fade = [shadow_end * 0.9, shadow_end, 0.0, 0.0];
        lights.env_params = [
            finite_or(settings.ibl_intensity, 1.0).max(0.0),
            (self.environment.prefiltered_mips - 1) as f32,
            if settings.ssao.enabled { 1.0 } else { 0.0 },
            0.0,
        ];
        let points = select_point_lights(frame.point_lights, &view.frustum, view.position);
        lights.counts = [points.len() as u32, 0, 0, 0];
        lights.points[..points.len()].copy_from_slice(&points);
        ctx.queue
            .write_buffer(&self.lights_buffer, 0, bytemuck::bytes_of(&lights));
        ctx.queue.write_buffer(
            &self.sky_buffer,
            0,
            bytemuck::bytes_of(&Params4 {
                params: [lights.env_params[0], 0.0, 0.0, 0.0],
            }),
        );
    }

    /// Uploads SSAO, bloom and tonemap parameters. Returns whether bloom runs this frame.
    fn upload_post_params(
        &self,
        ctx: &GpuContext,
        settings: &crate::settings::RenderSettings,
        view: &FrameCamera,
    ) -> bool {
        let queue = &ctx.queue;
        if settings.ssao.enabled {
            let ssao = SsaoUniform {
                proj: view.proj.to_cols_array_2d(),
                inv_proj: view.proj.inverse().to_cols_array_2d(),
                kernel: ssao_kernel(),
                params: [
                    finite_or(settings.ssao.radius, 0.5).max(1e-3),
                    finite_or(settings.ssao.bias, 0.025).max(0.0),
                    finite_or(settings.ssao.intensity, 1.0).max(0.0),
                    SSAO_SAMPLES as f32,
                ],
            };
            queue.write_buffer(&self.ssao_buffer, 0, bytemuck::bytes_of(&ssao));
        }
        let exposure = finite_or(settings.exposure, 1.0).max(0.0);
        let bloom = &settings.bloom;
        let bloom_levels = self
            .targets
            .as_ref()
            .and_then(|t| t.bloom.as_ref())
            .map_or(0, |b| b.mip_views.len());
        let bloom_active = bloom.enabled && bloom_levels > 0;
        queue.write_buffer(
            &self.bloom_buffer,
            0,
            bytemuck::bytes_of(&Params4 {
                params: [
                    finite_or(bloom.threshold, 1.0).max(0.0),
                    finite_or(bloom.knee, 0.5).clamp(0.0, 1.0),
                    finite_or(bloom.radius, 1.0).clamp(0.0, 8.0),
                    exposure,
                ],
            }),
        );
        queue.write_buffer(
            &self.tonemap_buffer,
            0,
            bytemuck::bytes_of(&Params4 {
                params: [
                    exposure,
                    settings.tonemapper.shader_id() as f32,
                    finite_or(bloom.intensity, 0.0).max(0.0) / bloom_levels.max(1) as f32,
                    if bloom_active { 1.0 } else { 0.0 },
                ],
            }),
        );
        bloom_active
    }

    /// Uploads debug lines (depth-tested first, then overlay lines). Returns
    /// `(depth-tested vertex count, total vertex count)`.
    fn upload_lines(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        scratch: &mut Scratch,
    ) -> (u32, u32) {
        scratch.lines.clear();
        let mut depth_tested_vertices = 0;
        for depth_tested in [true, false] {
            for line in frame
                .debug_lines
                .iter()
                .filter(|l| l.depth_test == depth_tested)
            {
                if !(line.a.is_finite() && line.b.is_finite() && line.color.is_finite()) {
                    continue;
                }
                let color = line.color.to_array();
                scratch.lines.push(LineVertex {
                    position: line.a.to_array(),
                    color,
                });
                scratch.lines.push(LineVertex {
                    position: line.b.to_array(),
                    color,
                });
            }
            if depth_tested {
                depth_tested_vertices = scratch.lines.len() as u32;
            }
        }
        let total = scratch.lines.len() as u32;
        if total > 0 {
            let bytes: &[u8] = bytemuck::cast_slice(&scratch.lines);
            self.line_buffer.ensure(&ctx.device, bytes.len() as u64);
            ctx.queue.write_buffer(&self.line_buffer.buffer, 0, bytes);
        }
        (depth_tested_vertices, total)
    }

    /// Records every render pass of the frame.
    fn encode_passes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
        target: &wgpu::TextureView,
    ) {
        let targets = self.targets.as_ref().expect("targets created");
        self.encode_shadows(encoder, plan, scratch);
        self.encode_prepass(encoder, plan, scratch, targets);
        self.encode_ssao(encoder, plan, targets);
        self.encode_forward(encoder, plan, scratch, targets);
        self.encode_bloom(encoder, plan, targets);
        self.encode_output(encoder, plan, targets, target);
    }

    fn encode_shadows(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
    ) {
        for (i, batches) in plan.cascade_batches.iter().enumerate() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow cascade pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_map.layer_views[i],
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let offset = (self.view_stride * (i as u64 + 1)) as u32;
            pass.set_bind_group(0, &self.view_group, &[offset]);
            let mut current_masked: Option<bool> = None;
            for batch in batches {
                if current_masked != Some(batch.masked) {
                    pass.set_pipeline(if batch.masked {
                        &self.pipelines.shadow_mask
                    } else {
                        &self.pipelines.shadow
                    });
                    current_masked = Some(batch.masked);
                }
                if batch.masked {
                    pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                }
                self.draw_batch(&mut pass, batch);
            }
        }
    }

    fn encode_prepass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
        targets: &Targets,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("prepass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &targets.normal_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &targets.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.view_group, &[0]);
        let mut current: Option<(bool, usize)> = None;
        for batch in &plan.main_batches {
            let state = (batch.masked, batch.variant());
            if current != Some(state) {
                pass.set_pipeline(if batch.masked {
                    &self.pipelines.prepass_mask[batch.variant()]
                } else {
                    &self.pipelines.prepass[batch.variant()]
                });
                current = Some(state);
            }
            if batch.masked {
                pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
            }
            self.draw_batch(&mut pass, batch);
        }
    }

    fn encode_ssao(&self, encoder: &mut wgpu::CommandEncoder, plan: &FramePlan, targets: &Targets) {
        let clear_white = wgpu::LoadOp::Clear(wgpu::Color::WHITE);
        if plan.ssao_enabled {
            fullscreen_pass(
                encoder,
                "ssao pass",
                &targets.ao_raw_view,
                Some((&self.pipelines.ssao, &targets.ssao_group)),
                clear_white,
            );
            fullscreen_pass(
                encoder,
                "ssao blur pass",
                &targets.ao_view,
                Some((&self.pipelines.ssao_blur, &targets.blur_group)),
                clear_white,
            );
        } else {
            fullscreen_pass(encoder, "ssao clear", &targets.ao_view, None, clear_white);
        }
    }

    fn encode_forward(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
        targets: &Targets,
    ) {
        let lighting_group = self
            .lighting_group
            .as_ref()
            .expect("lighting group created");
        let sky_group = self.sky_group.as_ref().expect("sky group created");
        let clear = plan.clear_color;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("forward pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &targets.hdr_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(clear.x),
                        g: f64::from(clear.y),
                        b: f64::from(clear.z),
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &targets.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.view_group, &[0]);
        pass.set_bind_group(2, lighting_group, &[]);
        let mut current_pipeline: Option<usize> = None;
        let mut current_material: Option<usize> = None;
        for batch in &plan.main_batches {
            if current_pipeline != Some(batch.variant()) {
                pass.set_pipeline(&self.pipelines.main[batch.variant()]);
                current_pipeline = Some(batch.variant());
            }
            if current_material != Some(batch.material) {
                pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                current_material = Some(batch.material);
            }
            self.draw_batch(&mut pass, batch);
        }
        if plan.show_skybox {
            pass.set_pipeline(&self.pipelines.sky);
            pass.set_bind_group(0, &self.view_group, &[0]);
            pass.set_bind_group(1, sky_group, &[]);
            pass.draw(0..3, 0..1);
        }
        // Alpha-blended surfaces last, back to front over the opaque scene and the sky.
        let mut current_pipeline: Option<usize> = None;
        let mut current_material: Option<usize> = None;
        for batch in &plan.transparent_batches {
            if current_pipeline != Some(batch.variant()) {
                pass.set_pipeline(&self.pipelines.blend[batch.variant()]);
                current_pipeline = Some(batch.variant());
            }
            if current_material != Some(batch.material) {
                pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                current_material = Some(batch.material);
            }
            self.draw_batch(&mut pass, batch);
        }
    }

    fn encode_bloom(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        targets: &Targets,
    ) {
        if let (true, Some(chain)) = (plan.bloom_active, targets.bloom.as_ref()) {
            let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
            fullscreen_pass(
                encoder,
                "bloom prefilter",
                &chain.mip_views[0],
                Some((&self.pipelines.bloom_prefilter, &chain.prefilter_group)),
                clear,
            );
            for mip in 1..chain.mip_views.len() {
                fullscreen_pass(
                    encoder,
                    "bloom downsample",
                    &chain.mip_views[mip],
                    Some((&self.pipelines.bloom_downsample, &chain.mip_groups[mip - 1])),
                    clear,
                );
            }
            for mip in (0..chain.mip_views.len().saturating_sub(1)).rev() {
                fullscreen_pass(
                    encoder,
                    "bloom upsample",
                    &chain.mip_views[mip],
                    Some((&self.pipelines.bloom_upsample, &chain.mip_groups[mip + 1])),
                    wgpu::LoadOp::Load,
                );
            }
        }
    }

    /// Tonemapping (+ FXAA) into the output target, then debug lines on top.
    fn encode_output(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        targets: &Targets,
        target: &wgpu::TextureView,
    ) {
        let output = &plan.output;
        let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        if let Some(ldr) = &plan.ldr_output {
            fullscreen_pass(
                encoder,
                "tonemap pass",
                &targets.ldr_view,
                Some((&ldr.tonemap, &targets.tonemap_group)),
                clear,
            );
            fullscreen_pass(
                encoder,
                "fxaa pass",
                target,
                Some((&output.fxaa, &targets.fxaa_group)),
                clear,
            );
        } else {
            fullscreen_pass(
                encoder,
                "tonemap pass",
                target,
                Some((&output.tonemap, &targets.tonemap_group)),
                clear,
            );
        }

        if plan.line_vertices == 0 {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("debug lines"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &targets.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.view_group, &[0]);
        pass.set_vertex_buffer(0, self.line_buffer.buffer.slice(..));
        if plan.depth_line_vertices > 0 {
            pass.set_pipeline(&output.lines_depth);
            pass.draw(0..plan.depth_line_vertices, 0..1);
        }
        if plan.line_vertices > plan.depth_line_vertices {
            pass.set_pipeline(&output.lines_overlay);
            pass.draw(plan.depth_line_vertices..plan.line_vertices, 0..1);
        }
    }

    fn draw_batch(&self, pass: &mut wgpu::RenderPass<'_>, batch: &Batch) {
        let Some(mesh) = self.meshes.get_index(batch.mesh as u32) else {
            return;
        };
        let (Some(vertex), Some(index)) = (&mesh.vertex, &mesh.index) else {
            return;
        };
        pass.set_vertex_buffer(0, vertex.slice(..));
        pass.set_index_buffer(index.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(
            0..mesh.index_count,
            0,
            batch.first..batch.first + batch.count,
        );
    }
}

/// Everything the pass encoders need, produced by [`Renderer::prepare_frame`].
struct FramePlan {
    output: OutputPipelines,
    ldr_output: Option<OutputPipelines>,
    main_batches: Vec<Batch>,
    /// Alpha-blended draws, back to front.
    transparent_batches: Vec<Batch>,
    cascade_batches: Vec<Vec<Batch>>,
    ssao_enabled: bool,
    bloom_active: bool,
    show_skybox: bool,
    clear_color: Vec3,
    depth_line_vertices: u32,
    line_vertices: u32,
}

/// Sanitized camera matrices for one frame.
struct FrameCamera {
    view: Mat4,
    proj: Mat4,
    position: Vec3,
    frustum: Frustum,
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
    width: u32,
    height: u32,
}

impl FrameCamera {
    fn new(camera: &crate::frame::CameraDesc, width: u32, height: u32) -> Self {
        let aspect = width as f32 / height as f32;
        let proj = camera.projection(aspect);
        let view = if camera.view.is_finite() {
            camera.view
        } else {
            Mat4::IDENTITY
        };
        let position = if camera.position.is_finite() {
            camera.position
        } else {
            view.inverse().w_axis.truncate()
        };
        let (near, far, fov) = camera.sanitized();
        Self {
            view,
            proj,
            position,
            frustum: Frustum::from_view_proj(&(proj * view)),
            near,
            far,
            fov,
            aspect,
            width,
            height,
        }
    }
}

/// Records a render pass with one color attachment, optionally drawing a fullscreen triangle.
fn fullscreen_pass(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    draw: Option<(&wgpu::RenderPipeline, &wgpu::BindGroup)>,
    load: wgpu::LoadOp<wgpu::Color>,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    if let Some((pipeline, group)) = draw {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..3, 0..1);
    }
}

fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

/// Converts a linear color to the `Vec4` expected by [`MaterialParams::base_color`] from an
/// sRGB-encoded 8-bit color (convenience for UI color pickers).
#[must_use]
pub fn srgb_to_linear(rgba: [u8; 4]) -> Vec4 {
    let f = |c: u8| {
        let c = f32::from(c) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Vec4::new(
        f(rgba[0]),
        f(rgba[1]),
        f(rgba[2]),
        f32::from(rgba[3]) / 255.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_transforms_follow_parents() {
        let node = |parent, t: Vec3| ImportedNode {
            name: String::new(),
            parent,
            translation: t,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            primitives: vec![],
        };
        // Child listed before its parent.
        let model = ImportedModel {
            nodes: vec![
                node(Some(1), Vec3::X),
                node(None, Vec3::Y),
                node(Some(0), Vec3::Z),
            ],
            ..ImportedModel::default()
        };
        let world = model.world_transforms();
        assert_eq!(world[1].w_axis.truncate(), Vec3::Y);
        assert_eq!(world[0].w_axis.truncate(), Vec3::new(1.0, 1.0, 0.0));
        assert_eq!(world[2].w_axis.truncate(), Vec3::new(1.0, 1.0, 1.0));
        assert_eq!(model.roots(), vec![1]);
    }

    #[test]
    fn public_types_are_thread_safe_and_hashable() {
        fn send_sync<T: Send + Sync>() {}
        fn handle<T: Copy + Eq + std::hash::Hash + std::fmt::Debug>() {}
        send_sync::<Renderer>();
        send_sync::<GpuContext>();
        send_sync::<crate::WindowSurface>();
        send_sync::<ImportedModel>();
        handle::<MeshHandle>();
        handle::<TextureHandle>();
    }

    fn chain(count: usize) -> ImportedModel {
        ImportedModel {
            nodes: (0..count)
                .map(|i| ImportedNode {
                    name: String::new(),
                    parent: i.checked_sub(1),
                    translation: Vec3::X,
                    rotation: Quat::IDENTITY,
                    scale: Vec3::ONE,
                    primitives: vec![],
                })
                .collect(),
            ..ImportedModel::default()
        }
    }

    #[test]
    fn world_transforms_handle_deep_reversed_and_cyclic_hierarchies() {
        // 200k-node chain: no recursion, linear time.
        let model = chain(200_000);
        let world = model.world_transforms();
        assert_eq!(world[199_999].w_axis.x, 200_000.0);
        // Reversed order: every node's parent comes after it.
        let mut reversed = chain(1000);
        reversed.nodes.reverse();
        for (i, node) in reversed.nodes.iter_mut().enumerate() {
            node.parent = (i + 1 < 1000).then_some(i + 1);
        }
        let world = reversed.world_transforms();
        assert_eq!(world[0].w_axis.x, 1000.0);
        assert_eq!(world[999].w_axis.x, 1.0);
        // A parent cycle (only possible through the public fields) falls back to local
        // transforms for the cycle; nodes hanging off the cycle stay relative to it.
        let mut cyclic = chain(4);
        cyclic.nodes[0].parent = Some(2);
        let world = cyclic.world_transforms();
        for w in &world[..3] {
            assert_eq!(w.w_axis.x, 1.0);
        }
        assert_eq!(world[3].w_axis.x, 2.0);
        // Out-of-range and self parents are treated as roots.
        let mut odd = chain(2);
        odd.nodes[0].parent = Some(99);
        odd.nodes[1].parent = Some(1);
        assert!(odd.world_transforms().iter().all(|w| w.w_axis.x == 1.0));
    }

    #[test]
    fn srgb_conversion() {
        assert_eq!(
            srgb_to_linear([0, 0, 0, 255]),
            Vec4::new(0.0, 0.0, 0.0, 1.0)
        );
        assert_eq!(
            srgb_to_linear([255, 255, 255, 0]),
            Vec4::new(1.0, 1.0, 1.0, 0.0)
        );
        let mid = srgb_to_linear([188, 188, 188, 255]);
        assert!((mid.x - 0.5).abs() < 0.01);
    }
}
