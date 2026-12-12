//! Screen-space reflections, volumetric fog and area lights: per-frame preparation and the
//! passes they add to the frame graph.
//!
//! Both screen effects need the linear view depth of the frame (a small fullscreen pass
//! after the depth prepass). Reflections are traced inside the forward shader and read the
//! previous frame's HDR image, which is blitted into a mip chain after the particles
//! (glossy surfaces read blurrier mips). With volumetric fog the forward pass is split after
//! the sky and the history is taken there, before the fog: the reflecting surface already
//! fogs what it reflects, so a fogged history would fog reflections twice. Volumetric fog is two compute passes before the
//! forward pass, light injection into a froxel grid and integration along the view rays,
//! then a fullscreen composite over the opaque scene and the sky inside the forward pass
//! (transparents and particles apply it themselves).
//!
//! Screen-space GI (`ssgi.rs`) shares the linear depth and the history: its passes run
//! after the linear depth pass and read the previous frame's image like the reflections.
//!
//! Everything is created the first time a frame uses it: a renderer that never enables
//! these effects compiles no extra pipeline and holds a few hundred bytes of uniforms.
//! Captures (reflection probes, irradiance bakes) and the data debug views skip both
//! effects; the previous-frame state belongs to the regular view only.

use std::collections::HashMap;

use bytemuck::Zeroable;
use glam::{Mat4, Vec3};

use super::Renderer;
use super::passes::finite_or;
use crate::context::GpuContext;
use crate::frame::FrameDesc;
use crate::gpu_util::{
    self, DEPTH_FORMAT, FullscreenPipeline, HDR_FORMAT, layout, mip_count, sampler_entry, src,
    storage_entry, storage_texture_entry, texture_entry, uniform_entry,
};
use crate::lighting::{AreaLightDesc, MAX_AREA_LIGHTS};
use crate::lighting_uniforms::{AreaUniform, GpuAreaLight, ScreenFxUniform, VfogUniform};
use crate::lights::AreaShadowRequest;
use crate::pipelines::storage_rw_entry;
use crate::targets::{FxTargets, HistoryChain, Targets};
use crate::uniforms::MAX_HALF;

/// Largest radiance of an area light (f32-safe through the shading products).
const MAX_AREA_RADIANCE: f32 = 1e12;

/// Most mip levels of the reflection history.
const HISTORY_MIPS: u32 = 5;
/// Weight of the reprojected previous frames in the fog's temporal accumulation.
const FOG_HISTORY_WEIGHT: f32 = 0.9;

const FS: wgpu::ShaderStages = wgpu::ShaderStages::FRAGMENT;
const CS: wgpu::ShaderStages = wgpu::ShaderStages::COMPUTE;

/// What the screen effects add to a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FxPlan {
    /// The linear depth pass runs.
    pub linear_depth: bool,
    /// Reflections are traced.
    pub ssr: bool,
    /// The HDR image is kept for the next frame (reflections or screen-space GI read it).
    pub history: bool,
    /// Volumetric fog: froxel grid size (columns, rows, slices).
    pub vfog: Option<[u32; 3]>,
    /// Screen-space GI's passes (it replaces SSAO).
    pub ssgi: Option<super::ssgi::SsgiPlan>,
}

/// The regular view's camera of a frame (what the effects reproject from).
#[derive(Clone, Copy, Debug)]
pub(super) struct FxCamera {
    pub view: Mat4,
    pub proj: Mat4,
    pub width: u32,
    pub height: u32,
}

/// Pipelines shared by both effects.
#[derive(Debug)]
struct FxPipelines {
    linear_layout: wgpu::BindGroupLayout,
    /// Writes the linear depth buffer (compute: the result is a storage buffer).
    linear_depth: wgpu::ComputePipeline,
    composite_layout: wgpu::BindGroupLayout,
    composite_pl: wgpu::PipelineLayout,
    composite_module: wgpu::ShaderModule,
    /// Fog composite per MSAA sample count.
    composite: HashMap<u32, wgpu::RenderPipeline>,
    /// Filtered blit into the reflection history.
    blit: wgpu::RenderPipeline,
}

/// The fog's compute pipelines (the injection compiles the whole forward shader).
#[derive(Debug)]
struct VfogPipelines {
    inject_layout: wgpu::BindGroupLayout,
    integrate_layout: wgpu::BindGroupLayout,
    empty_group: wgpu::BindGroup,
    inject: wgpu::ComputePipeline,
    integrate: wgpu::ComputePipeline,
}

/// The froxel textures of one grid size.
#[derive(Debug)]
struct FogVolume {
    grid: [u32; 3],
    tile: u32,
    integrated: wgpu::TextureView,
    /// Injection into `injected[i]` reading the history `injected[1 - i]`.
    inject_groups: [wgpu::BindGroup; 2],
    /// Integration of `injected[i]`.
    integrate_groups: [wgpu::BindGroup; 2],
    current: usize,
    /// Main frame that last injected (the history is valid for the next one).
    last_frame: Option<u64>,
    serial: u64,
}

/// Screen effect and area light state of the renderer.
#[derive(Debug)]
pub(super) struct ScreenFxState {
    pub(super) uniform: wgpu::Buffer,
    pub(super) area: wgpu::Buffer,
    vfog_uniform: wgpu::Buffer,
    /// Bound as the fog volume while there is none.
    pub(super) placeholder_volume: wgpu::TextureView,
    /// Bound as the linear depth while there is none (reflections are off then).
    pub(super) placeholder_depth: wgpu::Buffer,
    pipelines: Option<FxPipelines>,
    vfog_pipelines: Option<VfogPipelines>,
    /// Screen-space GI's pipelines and parameters (from its first frame on).
    pub(super) ssgi_pipelines: Option<super::ssgi::SsgiPipelines>,
    volume: Option<FogVolume>,
    next_serial: u64,
    /// The previous main frame's view and projection, and its number.
    prev: Option<(Mat4, Mat4, u64)>,
    /// Main (non-capture) frames encoded so far.
    main_frames: u64,
    /// Main frame that last wrote the reflection history.
    history_frame: Option<u64>,
    /// Whether the uniform holds an enabled effect (else nothing is written per frame).
    uniform_active: bool,
    area_count: u32,
}

impl ScreenFxState {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let placeholder = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fog volume placeholder"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: HDR_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        Self {
            uniform: super::uniform_buffer(
                device,
                "screen effects",
                size_of::<ScreenFxUniform>() as u64,
            ),
            area: super::uniform_buffer(device, "area lights", size_of::<AreaUniform>() as u64),
            vfog_uniform: super::uniform_buffer(
                device,
                "volumetric fog",
                size_of::<VfogUniform>() as u64,
            ),
            placeholder_volume: placeholder.create_view(&wgpu::TextureViewDescriptor::default()),
            placeholder_depth: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("linear depth placeholder"),
                size: 16,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            }),
            pipelines: None,
            vfog_pipelines: None,
            ssgi_pipelines: None,
            volume: None,
            next_serial: 0,
            prev: None,
            main_frames: 0,
            history_frame: None,
            uniform_active: false,
            area_count: 0,
        }
    }

    /// The integrated fog volume the lighting group binds (the placeholder without fog).
    pub(super) fn volume_view(&self) -> &wgpu::TextureView {
        self.volume
            .as_ref()
            .map_or(&self.placeholder_volume, |v| &v.integrated)
    }

    /// GPU memory of the fog volume in bytes.
    fn volume_bytes(&self) -> u64 {
        self.volume.as_ref().map_or(0, |v| {
            // Two injection textures and the integrated one, 8 bytes per froxel.
            u64::from(v.grid[0]) * u64::from(v.grid[1]) * u64::from(v.grid[2]) * 8 * 3
        })
    }
}

impl FxPipelines {
    fn new(device: &wgpu::Device, blit: wgpu::RenderPipeline) -> Self {
        let linear_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("linear depth layout"),
            entries: &[
                uniform_entry(0, CS, false),
                texture_entry(
                    1,
                    CS,
                    crate::pipelines::DEPTH_AS_FLOAT,
                    wgpu::TextureViewDimension::D2,
                ),
                storage_rw_entry(5, CS),
            ],
        });
        let composite_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fog composite layout"),
            entries: &[
                uniform_entry(0, FS, false),
                texture_entry(
                    2,
                    FS,
                    wgpu::TextureSampleType::Float { filterable: true },
                    wgpu::TextureViewDimension::D3,
                ),
                storage_entry(3, FS),
                sampler_entry(4, FS, wgpu::SamplerBindingType::Filtering),
            ],
        });
        let module = gpu_util::shader(
            device,
            "screen effect passes",
            &[src::FULLSCREEN, src::FX_COMMON, src::SCREEN_PASSES],
        );
        let linear_depth = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("linear depth pipeline"),
            layout: Some(&layout(device, "linear depth pl", &[&linear_layout])),
            module: &module,
            entry_point: Some("cs_linear_depth"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        Self {
            composite_pl: layout(device, "fog composite pl", &[&composite_layout]),
            linear_layout,
            linear_depth,
            composite_layout,
            composite_module: module,
            composite: HashMap::new(),
            blit,
        }
    }

    fn composite(&mut self, device: &wgpu::Device, samples: u32) -> &wgpu::RenderPipeline {
        self.composite.entry(samples).or_insert_with(|| {
            gpu_util::fullscreen_pipeline(
                device,
                &FullscreenPipeline {
                    label: "fog composite pipeline",
                    layout: &self.composite_pl,
                    module: &self.composite_module,
                    fragment: "fs_fog_composite",
                    format: HDR_FORMAT,
                    // dst * src.a + src.rgb; the alpha channel is kept.
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::SrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::Zero,
                            dst_factor: wgpu::BlendFactor::One,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    // Inside the forward pass: the depth attachment is there, untouched.
                    depth: Some(wgpu::DepthStencilState {
                        format: DEPTH_FORMAT,
                        depth_write_enabled: Some(false),
                        depth_compare: Some(wgpu::CompareFunction::Always),
                        stencil: wgpu::StencilState::default(),
                        bias: wgpu::DepthBiasState::default(),
                    }),
                    constants: &[],
                    samples,
                },
            )
        })
    }
}

impl VfogPipelines {
    fn new(device: &wgpu::Device, lighting_layout: &wgpu::BindGroupLayout) -> Self {
        let volume_texture = |binding, filterable| {
            texture_entry(
                binding,
                CS,
                wgpu::TextureSampleType::Float { filterable },
                wgpu::TextureViewDimension::D3,
            )
        };
        let inject_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fog injection layout"),
            entries: &[
                uniform_entry(9, CS, false),
                storage_texture_entry(10, wgpu::TextureViewDimension::D3),
                volume_texture(11, true),
            ],
        });
        let integrate_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fog integration layout"),
            entries: &[
                uniform_entry(0, CS, false),
                volume_texture(1, false),
                storage_texture_entry(2, wgpu::TextureViewDimension::D3),
            ],
        });
        let empty_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("empty layout"),
            entries: &[],
        });
        let empty_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("empty group"),
            layout: &empty_layout,
            entries: &[],
        });
        let mesh = crate::custom_shader::builtin_mesh_source();
        let inject_module = gpu_util::shader(
            device,
            "fog injection",
            &[&mesh, src::VFOG_COMMON, src::VFOG_INJECT],
        );
        let inject = gpu_util::compute_pipeline(
            device,
            "fog injection pipeline",
            &layout(
                device,
                "fog injection pl",
                &[&empty_layout, &inject_layout, lighting_layout],
            ),
            &inject_module,
            "cs_inject",
        );
        let integrate_module = gpu_util::shader(
            device,
            "fog integration",
            &[src::VFOG_COMMON, src::VFOG_INTEGRATE],
        );
        let integrate = gpu_util::compute_pipeline(
            device,
            "fog integration pipeline",
            &layout(device, "fog integration pl", &[&integrate_layout]),
            &integrate_module,
            "cs_integrate",
        );
        Self {
            inject_layout,
            integrate_layout,
            empty_group,
            inject,
            integrate,
        }
    }
}

impl FogVolume {
    fn new(
        device: &wgpu::Device,
        pipelines: &VfogPipelines,
        uniform: &wgpu::Buffer,
        grid: [u32; 3],
        tile: u32,
        serial: u64,
    ) -> Self {
        let texture = |label: &str| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: grid[0],
                        height: grid[1],
                        depth_or_array_layers: grid[2],
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D3,
                    format: HDR_FORMAT,
                    usage: wgpu::TextureUsages::STORAGE_BINDING
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let injected = [texture("fog injection a"), texture("fog injection b")];
        let integrated = texture("fog integrated");
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let inject_group = |i: usize| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fog injection group"),
                layout: &pipelines.inject_layout,
                entries: &[
                    entry(9, uniform.as_entire_binding()),
                    entry(10, wgpu::BindingResource::TextureView(&injected[i])),
                    entry(11, wgpu::BindingResource::TextureView(&injected[1 - i])),
                ],
            })
        };
        let integrate_group = |i: usize| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fog integration group"),
                layout: &pipelines.integrate_layout,
                entries: &[
                    entry(0, uniform.as_entire_binding()),
                    entry(1, wgpu::BindingResource::TextureView(&injected[i])),
                    entry(2, wgpu::BindingResource::TextureView(&integrated)),
                ],
            })
        };
        Self {
            grid,
            tile,
            inject_groups: [inject_group(0), inject_group(1)],
            integrate_groups: [integrate_group(0), integrate_group(1)],
            integrated,
            current: 0,
            last_frame: None,
            serial,
        }
    }
}

/// Froxel grid of a `width × height` view: `(columns, rows, slices)` and the tile size,
/// within the device's 3D texture limit and [`crate::lighting::MAX_FOG_TILES`].
pub(super) fn fog_grid(
    width: u32,
    height: u32,
    quality: crate::lighting::LightingQuality,
    max_3d: u32,
) -> ([u32; 3], u32) {
    let (tile, slices) = quality.froxels();
    let max = max_3d.max(1);
    // Larger tiles if the view is wider than the limit allows at this tile size.
    let mut tile = tile
        .max(width.div_ceil(max))
        .max(height.div_ceil(max))
        .max(1);
    // And if it has more tiles than the cap: memory and cost stop growing with the
    // resolution (a 4K view gets the grid of a smaller one, with larger tiles).
    let tiles = |t: u32| u64::from(width.div_ceil(t)) * u64::from(height.div_ceil(t));
    while tiles(tile) > u64::from(crate::lighting::MAX_FOG_TILES) {
        tile += 1;
    }
    (
        [
            width.div_ceil(tile).clamp(1, max),
            height.div_ceil(tile).clamp(1, max),
            slices.min(max),
        ],
        tile,
    )
}

/// The GPU form of the frame's area lights: invalid ones dropped, the rest ordered by how
/// close their influence comes to the eye (ties by index: deterministic), at most
/// [`MAX_AREA_LIGHTS`] kept. Every light starts unshadowed; also returns the index in
/// `lights` of each slot's light.
pub(super) fn area_uniform(
    lights: &[AreaLightDesc],
    eye: Vec3,
    visible: &dyn Fn(Vec3, f32) -> bool,
) -> (AreaUniform, Vec<usize>) {
    let mut ranked: Vec<(f32, usize, GpuAreaLight)> = lights
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let gpu = gpu_area_light(l)?;
            // The range is measured from the nearest point of the shape: the light
            // reaches its range plus its half diagonal from its centre.
            let reach = l.range + 0.5 * l.width.hypot(l.height);
            visible(l.position, reach).then(|| {
                let d = (l.position - eye).length() - reach;
                (d, i, gpu)
            })
        })
        .collect();
    ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut uniform = AreaUniform::zeroed();
    let mut sources = Vec::with_capacity(ranked.len().min(MAX_AREA_LIGHTS));
    for (slot, (_, i, gpu)) in ranked.into_iter().take(MAX_AREA_LIGHTS).enumerate() {
        uniform.lights[slot] = gpu;
        uniform.count[0] = slot as u32 + 1;
        sources.push(i);
    }
    (uniform, sources)
}

/// The shadow requests of the area lights in `uniform` that cast shadows (`sources`: see
/// [`area_uniform`]).
pub(super) fn area_shadow_requests(
    lights: &[AreaLightDesc],
    uniform: &AreaUniform,
    sources: &[usize],
) -> Vec<AreaShadowRequest> {
    sources
        .iter()
        .enumerate()
        .filter(|&(_, &i)| lights.get(i).is_some_and(|l| l.cast_shadows))
        .map(|(slot, &i)| {
            let l = &lights[i];
            let gpu = &uniform.lights[slot];
            let right = Vec3::from_slice(&gpu.right[..3]);
            let up = Vec3::from_slice(&gpu.up[..3]);
            AreaShadowRequest {
                slot,
                position: l.position,
                // The shader's emitting side.
                normal: right.cross(up).normalize_or_zero(),
                right,
                up,
                disc: gpu.right[3] > 0.5,
                two_sided: l.two_sided,
                reach: gpu.position_range[3] + right.length().hypot(up.length()),
                color: l.color.max(Vec3::ZERO) * l.intensity,
            }
        })
        .collect()
}

/// One area light for the shader, or `None` when any value is unusable (not finite, a
/// degenerate shape, no light).
fn gpu_area_light(l: &AreaLightDesc) -> Option<GpuAreaLight> {
    let finite = l.position.is_finite()
        && l.right.is_finite()
        && l.up.is_finite()
        && l.color.is_finite()
        && l.width.is_finite()
        && l.height.is_finite()
        && l.intensity.is_finite()
        && l.range.is_finite();
    if !finite || l.width <= 0.0 || l.height <= 0.0 || l.intensity <= 0.0 || l.range <= 0.0 {
        return None;
    }
    let right = l.right.try_normalize()?;
    let up = (l.up - right * l.up.dot(right)).try_normalize()?;
    let area = l.area();
    if area <= 1e-8 || l.color.max_element() <= 0.0 {
        return None;
    }
    // Radiance is intensity over area: a small light's is far beyond the half-float range
    // of the HDR targets, but only its product with the light's (equally small) solid
    // angle reaches a target, and the shader clamps that. Clamping the radiance itself to
    // the half-float range would dim every light smaller than a few centimetres.
    let radiance =
        (l.color.max(Vec3::ZERO) * (l.intensity / area)).min(Vec3::splat(MAX_AREA_RADIANCE));
    Some(GpuAreaLight {
        position_range: l.position.extend(l.range.min(1e5)).to_array(),
        right: (right * (l.width * 0.5))
            .extend(l.shape.shader_id())
            .to_array(),
        up: (up * (l.height * 0.5))
            .extend(if l.two_sided { 1.0 } else { 0.0 })
            .to_array(),
        radiance: radiance.extend(-1.0).to_array(),
    })
}

impl Renderer {
    /// GPU memory held by the screen effects in bytes: the fog volume, the linear depth,
    /// the reflection history and screen-space GI's buffers (0 while no effect was ever
    /// used).
    #[must_use]
    pub fn screen_effects_memory(&self) -> u64 {
        let targets = self
            .targets
            .as_ref()
            .and_then(|t| t.fx.as_ref().map(|f| (t.width, t.height, f)))
            .map_or(0, |(w, h, f)| {
                let pixels = u64::from(w) * u64::from(h);
                // Linear depth (4 bytes), history (8 bytes, plus a third for the mips).
                pixels * 4
                    + f.history.as_ref().map_or(0, |_| pixels * 8 * 4 / 3)
                    + f.ssgi.as_ref().map_or(0, |g| g.bytes)
            });
        targets + self.fx.volume_bytes()
    }

    /// Uploads the frame's area lights (`uniform`, from [`area_uniform`] with the shadow
    /// tiles filled in; nothing per frame while there are none).
    pub(super) fn prepare_area_lights(&mut self, ctx: &GpuContext, uniform: &AreaUniform) {
        if uniform.count[0] == 0 && self.fx.area_count == 0 {
            return;
        }
        ctx.queue
            .write_buffer(&self.fx.area, 0, bytemuck::bytes_of(uniform));
        self.fx.area_count = uniform.count[0];
    }

    /// Decides which screen effects the frame runs, creates what they need (pipelines,
    /// targets, the fog volume) and uploads their parameters.
    pub(super) fn prepare_screen_fx(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        camera: &FxCamera,
        samples: u32,
    ) -> FxPlan {
        let device = &ctx.device;
        let settings = frame.settings;
        let allowed = !self.capturing && !frame.debug_view.is_data_view();
        let ssr_settings = &settings.ssr;
        let ssr = allowed
            && ssr_settings.enabled
            && finite_or(ssr_settings.intensity, 0.0) > 0.0
            && finite_or(ssr_settings.max_roughness, 0.0) > 0.0;
        let fog_settings = &settings.volumetric_fog;
        let vfog = allowed && fog_settings.is_active();
        let ssgi = super::ssgi::wanted(&settings.ssgi, allowed);
        if !ssgi
            && let Some(fx_targets) = self.targets.as_mut().and_then(|t| t.fx.as_mut())
            && fx_targets.ssgi.take().is_some()
        {
            // Binding 7 goes back to the SSAO target.
            self.lighting_group = None;
        }
        let history = ssr || ssgi;
        if !self.capturing {
            let temporal = (ssgi && settings.ssgi.temporal) || (vfog && fog_settings.temporal);
            let view = (camera.view, camera.proj, camera.width, camera.height);
            self.settle.frame(view, settings, temporal);
        }
        if !history && !vfog {
            if self.fx.uniform_active {
                ctx.queue.write_buffer(
                    &self.fx.uniform,
                    0,
                    bytemuck::bytes_of(&ScreenFxUniform::zeroed()),
                );
                self.fx.uniform_active = false;
            }
            if !self.capturing {
                self.fx.prev = None;
                self.fx.main_frames += 1;
            }
            return FxPlan::default();
        }

        if self.fx.pipelines.is_none() {
            let blit = self.mipgen.blit_pipeline(device, HDR_FORMAT);
            self.fx.pipelines = Some(FxPipelines::new(device, blit));
        }
        if vfog && self.fx.vfog_pipelines.is_none() {
            self.fx.vfog_pipelines =
                Some(VfogPipelines::new(device, &self.pipelines.lighting_layout));
        }
        let Some(pipelines) = self.fx.pipelines.as_mut() else {
            return FxPlan::default();
        };
        if vfog {
            pipelines.composite(device, samples);
        }
        let Some(targets) = self.targets.as_mut() else {
            return FxPlan::default();
        };
        if targets.fx.is_none() {
            // The lighting bind group references the fx targets: rebuild it.
            self.lighting_group = None;
        }
        let size = (targets.width, targets.height);
        let fx_targets = targets.fx.get_or_insert_with(|| {
            new_fx_targets(
                device,
                pipelines,
                &self.fx.uniform,
                &targets.depth_view,
                size,
            )
        });
        if history && fx_targets.history.is_none() {
            fx_targets.history = Some(new_history(
                device,
                &self.mipgen,
                &targets.hdr_view,
                (targets.width, targets.height),
            ));
            // A new history holds nothing yet, and the GI buffers read the old one.
            fx_targets.ssgi = None;
            self.fx.history_frame = None;
            self.lighting_group = None;
        }
        if ssgi {
            let pipelines = self
                .fx
                .ssgi_pipelines
                .get_or_insert_with(|| super::ssgi::SsgiPipelines::new(device, &ctx.queue));
            if fx_targets.ssgi.is_none()
                && let Some(buffers) = super::ssgi::SsgiTargets::new(
                    device,
                    pipelines,
                    targets,
                    &self.samplers.linear_clamp,
                )
                && let Some(f) = targets.fx.as_mut()
            {
                // Binding 7 of the lighting group is the GI image now.
                f.ssgi = Some(buffers);
                self.lighting_group = None;
            }
        }

        // The fog volume follows the view size and quality.
        let mut fog_grid_size = None;
        if vfog {
            let max_3d = device.limits().max_texture_dimension_3d;
            let (grid, tile) = fog_grid(camera.width, camera.height, fog_settings.quality, max_3d);
            let stale = self
                .fx
                .volume
                .as_ref()
                .is_none_or(|v| v.grid != grid || v.tile != tile);
            if stale && let Some(vp) = &self.fx.vfog_pipelines {
                let serial = self.fx.next_serial;
                self.fx.next_serial += 1;
                self.fx.volume = Some(FogVolume::new(
                    device,
                    vp,
                    &self.fx.vfog_uniform,
                    grid,
                    tile,
                    serial,
                ));
                self.lighting_group = None;
            }
            fog_grid_size = self.fx.volume.as_ref().map(|v| v.grid);
        }
        // The composite reads the volume: rebind when it changed.
        if let (Some(volume), Some(targets), Some(pipelines)) = (
            &self.fx.volume,
            self.targets.as_mut(),
            self.fx.pipelines.as_ref(),
        ) && let Some(fx_targets) = targets.fx.as_mut()
            && fx_targets
                .composite
                .as_ref()
                .is_none_or(|(serial, _)| *serial != volume.serial)
        {
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fog composite group"),
                layout: &pipelines.composite_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.fx.uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&volume.integrated),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: fx_targets.linear_depth.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::Sampler(&self.samplers.linear_clamp),
                    },
                ],
            });
            fx_targets.composite = Some((volume.serial, group));
        }

        let frame_number = self.fx.main_frames;
        let prev = self
            .fx
            .prev
            .filter(|(_, _, n)| n + 1 == frame_number)
            .map(|(v, p, _)| (v, p));
        let history_mips = self
            .targets
            .as_ref()
            .and_then(|t| t.fx.as_ref())
            .and_then(|f| f.history.as_ref())
            .map_or(1, |h| h.mips);
        let history_ready = history
            && self.fx.history_frame.is_some_and(|f| f + 1 == frame_number)
            && prev.is_some();
        let ssr_ready = ssr && history_ready;
        let inv_view = camera.view.inverse();
        let mut uniform = ScreenFxUniform {
            reproject: prev
                .map_or(Mat4::IDENTITY, |(v, p)| p * v * inv_view)
                .to_cols_array_2d(),
            inv_proj: camera.proj.inverse().to_cols_array_2d(),
            // The row length of the linear depth buffer.
            vfog_grid: [0.0, 0.0, camera.width as f32, 0.0],
            ..ScreenFxUniform::zeroed()
        };
        if ssr_ready {
            uniform.ssr = [
                1.0,
                finite_or(ssr_settings.max_roughness, 0.5).clamp(0.0, 1.0),
                finite_or(ssr_settings.thickness, 0.5).clamp(1e-3, 1e3),
                finite_or(ssr_settings.max_distance, 50.0).clamp(0.1, 1e4),
            ];
            uniform.ssr2 = [
                ssr_settings.quality.reflection_steps() as f32,
                finite_or(ssr_settings.intensity, 1.0).clamp(0.0, 1.0),
                (history_mips.saturating_sub(1)) as f32,
                // A fixed per-pixel noise: the reflections are not accumulated over
                // frames, so a noise that moved every frame would make them flicker.
                0.0,
            ];
        }
        let mut plan = FxPlan {
            linear_depth: true,
            ssr,
            history,
            vfog: None,
            ssgi: None,
        };
        if ssgi {
            plan.ssgi = self.prepare_ssgi(
                ctx,
                &settings.ssgi,
                camera,
                prev,
                history_ready,
                history_mips,
                frame_number,
            );
            if plan.ssgi.is_some() {
                uniform.ssgi = [
                    1.0,
                    finite_or(settings.ssgi.intensity, 1.0).clamp(0.0, 1.0),
                    0.0,
                    0.0,
                ];
            }
        }
        if let (Some(grid), Some(volume)) = (fog_grid_size, self.fx.volume.as_mut()) {
            let distance = finite_or(fog_settings.distance, 64.0).clamp(1.0, 1e4);
            uniform.vfog = [1.0, distance, grid[2] as f32, 0.0];
            uniform.vfog_grid = [
                1.0 / (grid[0] * volume.tile) as f32,
                1.0 / (grid[1] * volume.tile) as f32,
                camera.width as f32,
                0.0,
            ];
            let temporal = fog_settings.temporal
                && prev.is_some()
                && volume.last_frame.is_some_and(|f| f + 1 == frame_number);
            volume.current ^= 1;
            volume.last_frame = Some(frame_number);
            let (prev_view, prev_proj) = prev.unwrap_or((camera.view, camera.proj));
            let clean =
                |v: f32, fallback: f32, lo: f32, hi: f32| finite_or(v, fallback).clamp(lo, hi);
            let albedo = Vec3::new(
                clean(fog_settings.albedo.x, 1.0, 0.0, 1.0),
                clean(fog_settings.albedo.y, 1.0, 0.0, 1.0),
                clean(fog_settings.albedo.z, 1.0, 0.0, 1.0),
            );
            let fog_uniform = VfogUniform {
                inv_proj: camera.proj.inverse().to_cols_array_2d(),
                inv_view: inv_view.to_cols_array_2d(),
                prev_view: prev_view.to_cols_array_2d(),
                prev_proj: prev_proj.to_cols_array_2d(),
                grid: [grid[0], grid[1], grid[2], (frame_number % 4096) as u32],
                medium: [
                    distance,
                    clean(fog_settings.density, 0.02, 0.0, 10.0),
                    clean(fog_settings.height_falloff, 0.0, 0.0, 10.0),
                    clean(fog_settings.base_height, 0.0, -1e5, 1e5),
                ],
                albedo: albedo
                    .extend(clean(fog_settings.anisotropy, 0.6, -0.95, 0.95))
                    .to_array(),
                intensity: [
                    clean(fog_settings.sun_intensity, 1.0, 0.0, MAX_HALF),
                    clean(fog_settings.local_light_intensity, 1.0, 0.0, MAX_HALF),
                    clean(fog_settings.ambient_intensity, 1.0, 0.0, MAX_HALF),
                    if temporal { FOG_HISTORY_WEIGHT } else { 0.0 },
                ],
                screen: [
                    camera.width as f32,
                    camera.height as f32,
                    volume.tile as f32,
                    if fog_settings.temporal {
                        // Golden-ratio sequence: even coverage of the slice over frames.
                        ((frame_number as f64 * 0.618_033_988_75).fract()) as f32
                    } else {
                        0.5
                    },
                ],
            };
            ctx.queue
                .write_buffer(&self.fx.vfog_uniform, 0, bytemuck::bytes_of(&fog_uniform));
            plan.vfog = Some(grid);
        }
        ctx.queue
            .write_buffer(&self.fx.uniform, 0, bytemuck::bytes_of(&uniform));
        self.fx.uniform_active = true;
        if history {
            self.fx.history_frame = Some(frame_number);
        }
        self.fx.prev = Some((camera.view, camera.proj, frame_number));
        self.fx.main_frames += 1;
        plan
    }

    /// Whether rendering `frame` would trace reflections or screen-space GI without a
    /// previous frame to read (the first frame after enabling them, or after a resize or an
    /// MSAA change, which recreate the targets and the history with them).
    pub(super) fn ssr_needs_history(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        width: u32,
        height: u32,
    ) -> bool {
        let traced = frame.settings.ssr.enabled || frame.settings.ssgi.is_active();
        if !traced || frame.debug_view.is_data_view() {
            return false;
        }
        let samples = self.supported_samples(ctx, frame.settings.msaa_sample_count());
        let same_targets = self
            .targets
            .as_ref()
            .is_some_and(|t| t.width == width && t.height == height && t.samples == samples);
        !(same_targets
            && self
                .fx
                .history_frame
                .is_some_and(|f| f + 1 == self.fx.main_frames))
    }

    /// The linear depth pass (after the prepass; screen-space GI, the fog and the forward
    /// pass read it).
    pub(super) fn encode_linear_depth(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FxPlan,
        targets: &Targets,
    ) {
        let (true, Some(pipelines), Some(fx_targets)) =
            (plan.linear_depth, &self.fx.pipelines, &targets.fx)
        else {
            return;
        };
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("linear depth"),
            timestamp_writes: self.compute_timestamps(),
        });
        pass.set_pipeline(&pipelines.linear_depth);
        pass.set_bind_group(0, &fx_targets.linear_group, &[]);
        pass.dispatch_workgroups(targets.width.div_ceil(8), targets.height.div_ceil(8), 1);
    }

    /// The fog's compute passes (before the forward pass).
    pub(super) fn encode_fx_pre(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FxPlan,
        lighting_group: &wgpu::BindGroup,
    ) {
        if let (Some(grid), Some(vp), Some(volume)) =
            (plan.vfog, &self.fx.vfog_pipelines, &self.fx.volume)
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("volumetric fog"),
                timestamp_writes: self.compute_timestamps(),
            });
            pass.set_pipeline(&vp.inject);
            pass.set_bind_group(0, &vp.empty_group, &[]);
            pass.set_bind_group(1, &volume.inject_groups[volume.current], &[]);
            pass.set_bind_group(2, lighting_group, &[]);
            pass.dispatch_workgroups(
                grid[0].div_ceil(4),
                grid[1].div_ceil(4),
                grid[2].div_ceil(4),
            );
            pass.set_pipeline(&vp.integrate);
            pass.set_bind_group(0, &volume.integrate_groups[volume.current], &[]);
            pass.dispatch_workgroups(grid[0].div_ceil(8), grid[1].div_ceil(8), 1);
        }
    }

    /// The fog composite's pipeline and bind group when the frame draws it (inside the
    /// forward pass, after the sky, with the group at index 0).
    pub(super) fn fog_composite<'a>(
        &'a self,
        plan: &FxPlan,
        targets: &'a Targets,
        samples: u32,
    ) -> Option<(&'a wgpu::RenderPipeline, &'a wgpu::BindGroup)> {
        plan.vfog?;
        let pipelines = self.fx.pipelines.as_ref()?;
        let (_, group) = targets.fx.as_ref()?.composite.as_ref()?;
        Some((pipelines.composite.get(&samples)?, group))
    }

    /// Keeps this frame's HDR image as the next frame's reflection source, with its mip
    /// chain: after the particles, or, with volumetric fog, after the sky (before the fog,
    /// the transparents and the particles; see `encode_forward`).
    pub(super) fn encode_ssr_history(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FxPlan,
        targets: &Targets,
    ) {
        if !plan.history {
            return;
        }
        let (Some(pipelines), Some(history)) = (
            &self.fx.pipelines,
            targets.fx.as_ref().and_then(|f| f.history.as_ref()),
        ) else {
            return;
        };
        for (i, view) in history.mip_views.iter().enumerate() {
            let source = if i == 0 {
                &history.source_group
            } else {
                &history.mip_groups[i - 1]
            };
            let mut pass = color_pass(
                encoder,
                "reflection history",
                view,
                None,
                self.pass_timestamps(),
            );
            pass.set_pipeline(&pipelines.blit);
            pass.set_bind_group(0, source, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

/// Begins a pass with one cleared color attachment.
fn color_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    clear: Option<wgpu::Color>,
    timing: Option<wgpu::RenderPassTimestampWrites<'_>>,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear.unwrap_or(wgpu::Color::BLACK)),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: timing,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn new_fx_targets(
    device: &wgpu::Device,
    pipelines: &FxPipelines,
    uniform: &wgpu::Buffer,
    depth: &wgpu::TextureView,
    size: (u32, u32),
) -> FxTargets {
    let linear_depth = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("linear depth"),
        size: u64::from(size.0.max(1)) * u64::from(size.1.max(1)) * 4,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    });
    let linear_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("linear depth group"),
        layout: &pipelines.linear_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(depth),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: linear_depth.as_entire_binding(),
            },
        ],
    });
    FxTargets {
        linear_depth,
        linear_group,
        history: None,
        composite: None,
        ssgi: None,
    }
}

fn new_history(
    device: &wgpu::Device,
    mipgen: &gpu_util::MipGenerator,
    hdr: &wgpu::TextureView,
    size: (u32, u32),
) -> HistoryChain {
    let mips = mip_count(size.0, size.1).clamp(1, HISTORY_MIPS);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("reflection history"),
        size: wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HDR_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let mip_views: Vec<wgpu::TextureView> = (0..mips)
        .map(|mip| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("reflection history mip"),
                base_mip_level: mip,
                mip_level_count: Some(1),
                ..Default::default()
            })
        })
        .collect();
    let mip_groups = mip_views[..mip_views.len() - 1]
        .iter()
        .map(|v| mipgen.source_group(device, v))
        .collect();
    HistoryChain {
        view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
        source_group: mipgen.source_group(device, hdr),
        mip_groups,
        mip_views,
        mips,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighting::{AreaLightShape, LightingQuality};

    fn light() -> AreaLightDesc {
        AreaLightDesc {
            position: Vec3::new(0.0, 2.0, 0.0),
            right: Vec3::X,
            up: Vec3::Z,
            width: 2.0,
            height: 1.0,
            shape: AreaLightShape::Rectangle,
            color: Vec3::ONE,
            intensity: 10.0,
            two_sided: false,
            range: 10.0,
            cast_shadows: false,
        }
    }

    #[test]
    fn area_lights_are_validated_and_normalized() {
        let all = |_: Vec3, _: f32| true;
        let mut bad = vec![light(); 6];
        bad[0].width = 0.0;
        bad[1].intensity = f32::NAN;
        bad[2].right = Vec3::ZERO;
        bad[3].up = Vec3::X; // parallel to right
        bad[4].range = -1.0;
        bad[5].position = Vec3::INFINITY;
        assert_eq!(area_uniform(&bad, Vec3::ZERO, &all).0.count[0], 0);

        let mut skewed = light();
        skewed.right = Vec3::new(4.0, 0.0, 0.0);
        skewed.up = Vec3::new(1.0, 0.0, 1.0);
        let (u, sources) = area_uniform(&[skewed], Vec3::ZERO, &all);
        assert_eq!(u.count[0], 1);
        assert_eq!(sources, [0]);
        let g = u.lights[0];
        // Half extents along unit axes, the up axis made perpendicular.
        assert_eq!(g.right[..3], [1.0, 0.0, 0.0]);
        assert_eq!(g.up[..3], [0.0, 0.0, 0.5]);
        // Radiance = intensity / area; unshadowed until the shadow planner says otherwise.
        assert!((g.radiance[0] - 5.0).abs() < 1e-6);
        assert_eq!(g.radiance[3], -1.0);

        let mut disc = light();
        disc.shape = AreaLightShape::Disc;
        let g = area_uniform(&[disc], Vec3::ZERO, &all).0.lights[0];
        assert_eq!(g.right[3], 1.0);
        assert!((g.radiance[0] - 10.0 / (std::f32::consts::FRAC_PI_4 * 2.0)).abs() < 1e-5);
    }

    #[test]
    fn area_lights_keep_the_nearest_and_respect_visibility() {
        let lights: Vec<AreaLightDesc> = (0..20)
            .map(|i| AreaLightDesc {
                position: Vec3::new(i as f32 * 10.0, 0.0, 0.0),
                ..light()
            })
            .collect();
        let (u, sources) = area_uniform(&lights, Vec3::ZERO, &|_, _| true);
        assert_eq!(u.count[0] as usize, MAX_AREA_LIGHTS);
        assert_eq!(u.lights[0].position_range[0], 0.0);
        assert_eq!(u.lights[15].position_range[0], 150.0);
        assert_eq!(sources, (0..16).collect::<Vec<_>>());
        let (none, sources) = area_uniform(&lights, Vec3::ZERO, &|_, _| false);
        assert_eq!(none.count[0], 0);
        assert!(sources.is_empty());
    }

    #[test]
    fn shadow_requests_follow_the_uniform_slots() {
        // Light 0 is far, 1 and 2 near: slots are 1, 2, 0; only 0 and 2 cast shadows.
        let mut lights = vec![light(); 3];
        lights[0].position = Vec3::new(0.0, 2.0, 40.0);
        lights[0].cast_shadows = true;
        lights[2].position = Vec3::new(0.0, 2.0, 5.0);
        lights[2].cast_shadows = true;
        lights[2].two_sided = true;
        lights[2].intensity = 4.0;
        let (u, sources) = area_uniform(&lights, Vec3::ZERO, &|_, _| true);
        assert_eq!(sources, [1, 2, 0]);
        let requests = area_shadow_requests(&lights, &u, &sources);
        assert_eq!(requests.len(), 2);
        let (near, far) = (requests[0], requests[1]);
        assert_eq!((near.slot, far.slot), (1, 2));
        assert!(near.two_sided && !far.two_sided);
        assert_eq!(near.position, lights[2].position);
        // right × up: X × Z = −Y, the side the shader lights.
        assert!((near.normal - Vec3::NEG_Y).length() < 1e-6);
        // Range plus half diagonal.
        assert!((near.reach - (10.0 + 0.5 * 5f32.sqrt())).abs() < 1e-5);
        assert_eq!(near.color, Vec3::splat(4.0));
    }

    #[test]
    fn fog_grid_follows_view_and_limits() {
        let (grid, tile) = fog_grid(1280, 720, LightingQuality::Medium, 2048);
        assert_eq!((grid, tile), ([80, 45, 64], 16));
        let (grid, tile) = fog_grid(1281, 1, LightingQuality::High, 2048);
        assert_eq!((grid, tile), ([161, 1, 128], 8));
        // A view wider than the 3D limit at the preset's tile size gets larger tiles.
        let (grid, tile) = fog_grid(4096, 100, LightingQuality::High, 256);
        assert_eq!(tile, 16);
        assert!(grid[0] <= 256 && grid[2] <= 256);
    }

    #[test]
    fn the_fog_grid_is_capped_so_large_views_cost_no_more_memory() {
        // Review R6: 4K High used to allocate a 480 × 270 × 128 grid (about 400 MiB).
        let cap = u64::from(crate::lighting::MAX_FOG_TILES);
        for quality in LightingQuality::ALL {
            let (tile, slices) = quality.froxels();
            for (w, h) in [
                (1280, 720),
                (1920, 1080),
                (2560, 1440),
                (3840, 2160),
                (7680, 4320),
            ] {
                let (grid, t) = fog_grid(w, h, quality, 2048);
                assert!(t >= tile);
                assert!(
                    u64::from(grid[0]) * u64::from(grid[1]) <= cap,
                    "{quality:?} {w}x{h}"
                );
                assert_eq!(grid[2], slices);
                let bytes = u64::from(grid[0]) * u64::from(grid[1]) * u64::from(grid[2]) * 24;
                assert!(bytes <= quality.fog_memory_limit(), "{quality:?} {w}x{h}");
            }
        }
        // Up to 720p High keeps its 8 px tiles.
        assert_eq!(
            fog_grid(1280, 720, LightingQuality::High, 2048),
            ([160, 90, 128], 8)
        );
        let (grid, _) = fog_grid(3840, 2160, LightingQuality::High, 2048);
        assert_eq!(grid, [160, 90, 128]);
        assert!(LightingQuality::High.fog_memory_limit() < 43 << 20);
    }
}
