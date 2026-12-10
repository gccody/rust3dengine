//! Dynamic irradiance volumes: the probes of an uploaded volume lit again while the game
//! runs ([`Renderer::relight_irradiance_volumes`]).
//!
//! A bake renders six views of the scene per probe and bounce: a few milliseconds of CPU
//! each on a large level (culling and recording the draws of six views), far too much to
//! redo for thousands of probes when a light changes. But what a probe sees changes only
//! when geometry moves; when lights change, only how it is lit does. So a dynamic volume
//! captures each probe's six faces once as a *surface cache* (`fs_surface`: per texel the
//! distance to the surface, its normal, base colour, roughness, metallic, occlusion and
//! emissive light, five words; zero where the sky shows; back faces of one-sided surfaces
//! flagged as the bake flags them), and a relight only shades that cache again: one compute
//! dispatch per call (`gi_reshade.wgsl`, a workgroup per probe) evaluates every texel the
//! way the forward shader shades a capture's pixel and projects the result onto L1
//! spherical harmonics, as the bake does. The lights and shadow maps come from one frame
//! planned per call around the volume's centre (its sun cascades are spheres around the
//! centre, grown by the box's radius; its local lights those reaching the box), whose
//! shadow passes alone are recorded: lights do not move during a relight (the host
//! restarts it when they do), and the shadow caches keep the depth of unchanged lights and
//! casters between calls. A probe then costs microseconds instead of milliseconds.
//!
//! Capturing the surfaces costs what a probe of the bake costs (six renders of the scene,
//! without lights or shadows), so it is budgeted on its own (`captures` per call): a volume
//! captures its probes once in relight order before its first relight, and with `refresh`
//! keeps capturing them again in turn so that geometry that moved shows up. Until every
//! probe is captured nothing is relit and the volume shows its upload.
//!
//! Relights run the bake's bounces: the first pass sees a black volume, each later one the
//! light of the pass before (two buffers in turn, like the bake's). So a relit volume
//! matches a bake of the same scene up to what the cache leaves out (see
//! `docs/renderer.md`, *Dynamic volumes*), and a light switched off leaves nothing behind
//! once the passes are done.
//!
//! When the last pass ends, its light becomes the volume's *result*, and what frames show
//! (the volume's own buffer) moves towards it by a compute pass every call: an exponential
//! blend with the caller's time constant, snapped exactly once six time constants passed,
//! so new light fades in instead of popping. The order in which probes are lit is fixed
//! per volume (a stride through the grid, coprime with the probe count), which makes runs
//! deterministic. Probes a bake found inside geometry can be left out (`skip_buried`): they
//! are never captured or shaded, and on a level like the TPS demo's they are a large share
//! of the grid.
//!
//! Nothing here runs for static volumes. A dynamic volume keeps three probe buffers (64
//! bytes per probe each) and its surface cache (`6 × size² × 20` bytes per probe: 7.5 KiB
//! at 8², 30 KiB at 16²), plus a few small buffers and textures.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};

use super::Renderer;
use super::gi::{PROBE_BYTES, bake_normal_bias, gpu_volume, probes_from_words};
use super::passes::{finite_or, sanitized_color};
use super::probes::capture_settings;
use crate::context::GpuContext;
use crate::effects::cube_face_basis;
use crate::error::RenderError;
use crate::frame::{CameraDesc, FrameDesc};
use crate::gpu_util::{self, HDR_FORMAT, src, texture_entry, uniform_entry};
use crate::lighting::{
    BAKE_RESOLUTION_RANGE, IrradianceRelightRequest, IrradianceRelightStep, IrradianceVolumeData,
    IrradianceVolumeHandle, MAX_BAKE_BOUNCES, MAX_RELIGHT_PROBES, MAX_SURFACE_CAPTURES,
    MAX_SURFACE_RESOLUTION,
};
use crate::lighting_uniforms::{GpuGiVolume, RelightJob, ReshadeUniform};
use crate::pipelines::storage_rw_entry;
use crate::settings::RenderSettings;
use crate::uniforms::{MAX_HALF, clamp_radiance};

/// Formats of a surface capture's two targets (`fs_surface`): four words, then the fifth.
pub(crate) const SURFACE_FORMATS: [wgpu::TextureFormat; 2] = [
    wgpu::TextureFormat::Rgba32Uint,
    wgpu::TextureFormat::R32Uint,
];
/// Words per texel of a surface cache (`GI_SURFACE_WORDS` in gi.wgsl).
const SURFACE_WORDS: u64 = 5;
/// Smallest face size a surface cache shrinks to when the largest would not fit the
/// device's storage buffer binding limit.
const MIN_SURFACE_RESOLUTION: u32 = 4;
/// Workgroup size of `cs_store` (one texel per invocation).
const STORE_THREADS: u32 = 64;
/// Near plane of the relight's lighting view (a probe capture's).
const LIGHTING_NEAR: f32 = 0.05;

/// Time constants after a result at which the shown probes are snapped to it (what is
/// left of the difference then: e⁻⁶ ≈ 0.25 %).
const SETTLE_TIME_CONSTANTS: f32 = 6.0;
/// Workgroup size of `cs_blend`.
const BLEND_THREADS: u32 = 64;

/// Parameters of one blend dispatch (`gi_blend.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct BlendUniform {
    /// x: vec4 words to blend.
    count: [u32; 4],
    /// x: blend factor (0..1).
    factor: [f32; 4],
}

/// The blend pipeline (created by the first relight).
#[derive(Debug)]
pub(super) struct Blender {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
}

impl Blender {
    fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gi blend layout"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::COMPUTE, false),
                gpu_util::storage_entry(1, wgpu::ShaderStages::COMPUTE),
                storage_rw_entry(2, wgpu::ShaderStages::COMPUTE),
            ],
        });
        let module = gpu_util::shader(device, "gi blend", &[src::GI_BLEND]);
        let pipeline = gpu_util::compute_pipeline(
            device,
            "gi blend pipeline",
            &gpu_util::layout(device, "gi blend pl", &[&layout]),
            &module,
            "cs_blend",
        );
        Self { layout, pipeline }
    }
}

/// The relight and surface-store pipelines (created by the first relight).
#[derive(Debug)]
pub(super) struct Reshader {
    store_layout: wgpu::BindGroupLayout,
    store: wgpu::ComputePipeline,
    reshade_layout: wgpu::BindGroupLayout,
    reshade: wgpu::ComputePipeline,
    /// Group 0 of `cs_reshade` (the mesh module's view group, unused).
    empty_group: wgpu::BindGroup,
}

impl Reshader {
    fn new(device: &wgpu::Device, lighting_layout: &wgpu::BindGroupLayout) -> Self {
        const CS: wgpu::ShaderStages = wgpu::ShaderStages::COMPUTE;
        let uint_array = |binding| {
            texture_entry(
                binding,
                CS,
                wgpu::TextureSampleType::Uint,
                wgpu::TextureViewDimension::D2Array,
            )
        };
        let store_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("surface store layout"),
            entries: &[
                uniform_entry(0, CS, false),
                uint_array(1),
                uint_array(2),
                storage_rw_entry(3, CS),
            ],
        });
        let store_module = gpu_util::shader(device, "surface store", &[src::GI_STORE]);
        let store = gpu_util::compute_pipeline(
            device,
            "surface store pipeline",
            &gpu_util::layout(device, "surface store pl", &[&store_layout]),
            &store_module,
            "cs_store",
        );
        let reshade_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("relight layout"),
            entries: &[
                uniform_entry(20, CS, false),
                gpu_util::storage_entry(21, CS),
                gpu_util::storage_entry(22, CS),
                storage_rw_entry(23, CS),
                texture_entry(
                    24,
                    CS,
                    wgpu::TextureSampleType::Float { filterable: true },
                    wgpu::TextureViewDimension::Cube,
                ),
            ],
        });
        let empty_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("relight empty layout"),
            entries: &[],
        });
        let empty_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("relight empty group"),
            layout: &empty_layout,
            entries: &[],
        });
        let mesh = crate::custom_shader::builtin_mesh_source();
        let module = gpu_util::shader(device, "irradiance relight", &[&mesh, src::GI_RESHADE]);
        let reshade = gpu_util::compute_pipeline(
            device,
            "irradiance relight pipeline",
            &gpu_util::layout(
                device,
                "irradiance relight pl",
                &[&empty_layout, &reshade_layout, lighting_layout],
            ),
            &module,
            "cs_reshade",
        );
        Self {
            store_layout,
            store,
            reshade_layout,
            reshade,
            empty_group,
        }
    }
}

/// A dynamic volume's surface cache: what each probe of a pass sees, captured once (see the
/// module docs).
#[derive(Debug)]
struct SurfaceCache {
    /// Five words per texel, `6 × size²` texels per slot; slot `k` holds the probe at
    /// entry `k` of the relight order.
    buffer: wgpu::Buffer,
    /// Cube face size.
    size: u32,
    /// The two targets of a probe's six faces (`SURFACE_FORMATS`), six layers each.
    targets: [wgpu::Texture; 2],
    store_params: wgpu::Buffer,
    store_group: wgpu::BindGroup,
    /// Slots captured so far, in order: the cache is complete when it reaches the pass.
    captured: usize,
    /// Next slot to capture (wraps around once complete, for refreshes).
    cursor: usize,
}

impl SurfaceCache {
    fn new(device: &wgpu::Device, reshader: &Reshader, slots: usize, size: u32) -> Self {
        let bytes = slots.max(1) as u64 * surface_slot_bytes(size);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("irradiance surface cache"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let targets = SURFACE_FORMATS.map(|format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("irradiance surface faces"),
                size: wgpu::Extent3d {
                    width: size,
                    height: size,
                    // Six faces, read as a 2D array (see `gpu_util::array_layers`).
                    depth_or_array_layers: gpu_util::array_layers(6, true),
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        });
        let store_params = super::uniform_buffer(device, "surface store params", 16);
        let array_view = |t: &wgpu::Texture| {
            t.create_view(&wgpu::TextureViewDescriptor {
                label: Some("irradiance surface faces"),
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            })
        };
        let (words, extra) = (array_view(&targets[0]), array_view(&targets[1]));
        let store_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("surface store group"),
            layout: &reshader.store_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: store_params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&words),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&extra),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: buffer.as_entire_binding(),
                },
            ],
        });
        Self {
            buffer,
            size,
            targets,
            store_params,
            store_group,
            captured: 0,
            cursor: 0,
        }
    }

    /// GPU memory in bytes.
    fn gpu_bytes(&self) -> u64 {
        let size = u64::from(self.size);
        // Six faces of 16 + 4 bytes a texel.
        self.buffer.size() + size * size * 6 * 20
    }

    /// Views of face `face` of the two targets, for `fs_surface` to render into.
    fn face_views(&self, face: u32) -> [wgpu::TextureView; 2] {
        [0, 1].map(|i| {
            self.targets[i].create_view(&wgpu::TextureViewDescriptor {
                label: Some("irradiance surface face"),
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: face,
                array_layer_count: Some(1),
                ..Default::default()
            })
        })
    }
}

/// Bytes of one probe's surfaces at face size `size`.
fn surface_slot_bytes(size: u32) -> u64 {
    6 * u64::from(size) * u64::from(size) * SURFACE_WORDS * 4
}

/// The face size of a surface cache of `slots` probes asked for at `resolution`: clamped
/// to the bake's range and to [`MAX_SURFACE_RESOLUTION`], then halved until the cache fits
/// in one storage buffer binding of at most `limit` bytes (down to
/// [`MIN_SURFACE_RESOLUTION`]).
fn surface_size(resolution: u32, slots: usize, limit: u64) -> u32 {
    let mut size = resolution
        .clamp(BAKE_RESOLUTION_RANGE.0, BAKE_RESOLUTION_RANGE.1)
        .min(MAX_SURFACE_RESOLUTION);
    while size / 2 >= MIN_SURFACE_RESOLUTION
        && slots.max(1) as u64 * surface_slot_bytes(size) > limit
    {
        size /= 2;
    }
    size
}

/// What a dynamic volume keeps between relights.
#[derive(Debug)]
pub(super) struct Relight {
    /// The light of the pass before (read by the relight) and of this pass (written by
    /// it), in turn: pass `b` reads `bounce_buffers[b % 2]`.
    bounce_buffers: [wgpu::Buffer; 2],
    /// The light of the last finished passes: what the shown probes blend towards.
    result: wgpu::Buffer,
    surfaces: SurfaceCache,
    /// The probes of a relight dispatch (grown as needed).
    jobs: wgpu::Buffer,
    params: wgpu::Buffer,
    blend_params: wgpu::Buffer,
    /// Blend of `result` into the volume's buffer.
    blend_group: wgpu::BindGroup,
    /// The probes of a pass, in relight order (also the surface cache's slot order).
    order: Vec<u32>,
    /// The box the surfaces were captured in (moving it captures them again).
    transform: Mat4,
    /// Whether `order` leaves out the buried probes.
    skip_buried: bool,
    /// Next entry of `order`.
    cursor: usize,
    /// The current pass (bounce) and how many there are.
    bounce: u32,
    bounces: u32,
    /// Seconds of blending left before the shown probes snap to the result (`None`: they
    /// show it).
    settling: Option<f32>,
}

impl Relight {
    /// GPU memory the relight keeps, in bytes.
    pub(super) fn gpu_bytes(&self) -> u64 {
        // Three probe buffers, the surfaces and the job list.
        self.result.size() * 3 + self.surfaces.gpu_bytes() + self.jobs.size()
    }

    /// Drops the passes done so far: the next probe starts the first pass (black volume).
    fn restart(&mut self, encoder: &mut wgpu::CommandEncoder) {
        self.cursor = 0;
        self.bounce = 0;
        for b in &self.bounce_buffers {
            encoder.clear_buffer(b, 0, None);
        }
    }

    /// Whether every probe of a pass has its surfaces captured.
    fn ready(&self) -> bool {
        self.surfaces.captured >= self.order.len()
    }
}

/// The probes `0..count` in relight order: a stride through the grid, coprime with the
/// count so every probe comes once per pass, about 0.618 of the count so consecutive
/// probes are far apart. `skip` leaves probes out.
pub(super) fn relight_order(count: u32, skip: impl Fn(u32) -> bool) -> Vec<u32> {
    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    if count == 0 {
        return Vec::new();
    }
    let mut stride = ((f64::from(count) * 0.618_034).round() as u32).max(1);
    while gcd(stride, count) != 1 {
        stride += 1;
    }
    (0..count)
        .map(|k| ((u64::from(k) * u64::from(stride)) % u64::from(count)) as u32)
        .filter(|i| !skip(*i))
        .collect()
}

/// The blend factor of a call `dt` seconds after the last one, with time constant
/// `blend_time` and `left` seconds of settling left before it (1 snaps).
fn blend_factor(dt: f32, blend_time: f32, left: f32) -> f32 {
    if blend_time <= 0.0 || left <= dt {
        1.0
    } else {
        1.0 - (-dt / blend_time).exp()
    }
}

/// A storage buffer of `jobs` relight jobs.
fn jobs_buffer(device: &wgpu::Device, jobs: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("irradiance relight jobs"),
        size: (jobs.max(1) * size_of::<RelightJob>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// Distance from the centre of the unit box under `transform` to its farthest corner.
fn box_radius(transform: Mat4) -> f32 {
    let center = transform.transform_point3(Vec3::ZERO);
    (0..8)
        .map(|i| {
            let corner = Vec3::new(
                if i & 1 == 0 { -1.0 } else { 1.0 },
                if i & 2 == 0 { -1.0 } else { 1.0 },
                if i & 4 == 0 { -1.0 } else { 1.0 },
            );
            transform.transform_point3(corner).distance(center)
        })
        .fold(0.0, f32::max)
}

/// The sky part of a relight's parameters: what the sky pass draws with `settings`
/// (`upload_lights` writes the same into the sky's uniform).
fn sky_uniform(settings: &RenderSettings) -> ReshadeUniform {
    let ibl = finite_or(settings.ibl_intensity, 1.0).clamp(0.0, MAX_HALF);
    let sky = finite_or(settings.sky_intensity, 1.0).clamp(0.0, MAX_HALF);
    let clear = if settings.clear_color.is_finite() {
        clamp_radiance(settings.clear_color)
    } else {
        Vec3::ZERO
    };
    ReshadeUniform {
        sky: [
            (ibl * sky).min(MAX_HALF),
            if settings.show_skybox { 1.0 } else { 0.0 },
            0.0,
            0.0,
        ],
        sky_tint: sanitized_color(settings.sky_tint, Vec3::ONE, 64.0)
            .extend(0.0)
            .to_array(),
        clear: clear.extend(0.0).to_array(),
        ..ReshadeUniform::default()
    }
}

impl Renderer {
    /// Lights probes of uploaded irradiance volumes again (dynamic GI, see the module docs
    /// of `renderer/gi_relight.rs`). Each request first captures the surfaces of up to
    /// `captures` probes of its volume (what the probe's six faces show, at `resolution`²,
    /// up to [`MAX_SURFACE_RESOLUTION`]²: six renders of `frame`'s draws each, the cost of
    /// a bake's probe), then, once every probe's are captured, relights up to `probes`
    /// probes from those surfaces with `frame`'s lights, sky and shadows (one compute
    /// dispatch for all of them), over `bounces` passes over the volume, the first seeing
    /// it black, continuing where the last call stopped (see [`IrradianceRelightStep`]).
    /// When a volume's last pass ends its light becomes the volume's result, and every
    /// dynamic volume, requested or not, moves the probes frames show towards its result:
    /// by `1 − e^(−delta_time / blend_time)` per call, snapping exactly once
    /// `6 × blend_time` passed (a `blend_time` of 0 shows new light at once). Call it once
    /// per frame while dynamic volumes exist (with no requests to only blend); frames
    /// rendered afterwards see the result. Returns one result per request; a failing
    /// request fails alone.
    ///
    /// A relight costs one frame's preparation and shadow passes per request plus a few
    /// microseconds of GPU time per probe; a surface capture about six renders of the
    /// scene. Nothing is waited for.
    pub fn relight_irradiance_volumes(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        requests: &[IrradianceRelightRequest],
        delta_time: f32,
        blend_time: f32,
    ) -> Vec<Result<IrradianceRelightStep, RenderError>> {
        self.before_queue_writes();
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("irradiance relight start"),
            });
        let checked: Vec<Result<(), RenderError>> = requests
            .iter()
            .map(|r| self.prepare_relight(ctx, r, &mut encoder))
            .collect();
        // Initial copies and restarts go before any capture.
        ctx.queue.submit([encoder.finish()]);
        let blend_time = if blend_time.is_finite() {
            blend_time.clamp(0.0, 3600.0)
        } else {
            0.0
        };
        let busy = requests
            .iter()
            .zip(&checked)
            .any(|(r, c)| c.is_ok() && (r.probes > 0 || r.captures > 0) && self.relight_work(r));
        let saved = busy.then(|| self.begin_capture(ctx, super::CaptureKind::Irradiance));
        let mut settings = capture_settings(frame.settings);
        // At a few dozen pixels per face screen-space occlusion is noise (as in bakes).
        settings.ssao.enabled = false;
        let mut results = Vec::with_capacity(requests.len());
        for (request, checked) in requests.iter().zip(checked) {
            results.push(checked.map(|()| {
                if busy {
                    self.relight_volume(ctx, frame, &settings, request, blend_time)
                } else {
                    self.relight_status(request)
                }
            }));
        }
        if let Some(saved) = saved {
            self.end_capture(saved);
        }
        let dt = if delta_time.is_finite() {
            delta_time.clamp(0.0, 3600.0)
        } else {
            0.0
        };
        self.blend_relit_volumes(ctx, dt, blend_time);
        results
    }

    /// Whether a (checked) request has anything to capture or relight.
    fn relight_work(&self, request: &IrradianceRelightRequest) -> bool {
        self.gi.relights.get(&request.volume).is_some_and(|r| {
            let pass = !r.order.is_empty();
            let capture = request.captures > 0 && (!r.ready() || request.refresh);
            pass && (capture || (request.probes > 0 && r.ready()))
        })
    }

    /// What a request did when nothing ran: its volume's pass and captured surfaces.
    fn relight_status(&self, request: &IrradianceRelightRequest) -> IrradianceRelightStep {
        self.gi
            .relights
            .get(&request.volume)
            .map(|r| IrradianceRelightStep {
                pass: r.order.len() as u32,
                captured: r.surfaces.captured.min(r.order.len()) as u32,
                ..IrradianceRelightStep::default()
            })
            .unwrap_or_default()
    }

    /// Checks a relight request and makes sure its volume's relight state matches it
    /// (created, surface size, order, bounces; restarted when asked).
    fn prepare_relight(
        &mut self,
        ctx: &GpuContext,
        request: &IrradianceRelightRequest,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<(), RenderError> {
        let handle = request.volume;
        let Some(volume) = self.gi.volumes.get(handle.index, handle.generation) else {
            return Err(RenderError::InvalidInput(
                "relight of an irradiance volume that does not exist".into(),
            ));
        };
        let t = request.transform;
        if !t.is_finite() || !t.determinant().is_finite() || t.determinant().abs() < 1e-12 {
            return Err(RenderError::InvalidInput(
                "irradiance relight box transform must be finite and invertible".into(),
            ));
        }
        let bounces = request.bounces.clamp(1, MAX_BAKE_BOUNCES);
        let device = &ctx.device;
        let limit = device
            .limits()
            .max_storage_buffer_binding_size
            .min(device.limits().max_buffer_size);
        let lighting_layout = &self.pipelines.lighting_layout;
        let reshader = self
            .gi
            .reshader
            .get_or_insert_with(|| Reshader::new(device, lighting_layout));
        let blender = self.gi.blender.get_or_insert_with(|| Blender::new(device));
        let order = || {
            relight_order(volume.probe_count(), |i| {
                request.skip_buried && volume.is_buried(i)
            })
        };
        if let Some(relight) = self.gi.relights.get_mut(&handle) {
            let mut recapture = false;
            if relight.skip_buried != request.skip_buried {
                relight.order = order();
                relight.skip_buried = request.skip_buried;
                relight.restart(encoder);
                recapture = true;
            }
            let size = surface_size(request.resolution, relight.order.len(), limit);
            if recapture || relight.surfaces.size != size {
                // The slots follow the order: every probe is captured again.
                relight.surfaces = SurfaceCache::new(device, reshader, relight.order.len(), size);
            } else if relight.transform != request.transform {
                // The probes moved: what they saw is no longer where they are.
                relight.surfaces.captured = 0;
                relight.surfaces.cursor = 0;
                relight.restart(encoder);
            }
            relight.transform = request.transform;
            if request.restart || relight.bounces != bounces {
                relight.bounces = bounces;
                relight.restart(encoder);
            }
            return Ok(());
        }
        let buffer = |label: &str| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: volume.buffer.size(),
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        // wgpu zero-initializes buffers: the first pass sees a black volume.
        let bounce_buffers = [
            buffer("irradiance relight a"),
            buffer("irradiance relight b"),
        ];
        // The result starts as what the volume shows (its upload).
        let result = buffer("irradiance relight result");
        encoder.copy_buffer_to_buffer(&volume.buffer, 0, &result, 0, volume.buffer.size());
        let order = order();
        let size = surface_size(request.resolution, order.len(), limit);
        let surfaces = SurfaceCache::new(device, reshader, order.len(), size);
        let blend_params = super::uniform_buffer(
            device,
            "relight blend params",
            size_of::<BlendUniform>() as u64,
        );
        let blend_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("relight blend group"),
            layout: &blender.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: blend_params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: result.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: volume.buffer.as_entire_binding(),
                },
            ],
        });
        let relight = Relight {
            bounce_buffers,
            result,
            surfaces,
            jobs: jobs_buffer(device, 64),
            params: super::uniform_buffer(
                device,
                "relight params",
                size_of::<ReshadeUniform>() as u64,
            ),
            blend_params,
            blend_group,
            order,
            transform: request.transform,
            skip_buried: request.skip_buried,
            cursor: 0,
            bounce: 0,
            bounces,
            settling: None,
        };
        self.gi.relights.insert(handle, relight);
        Ok(())
    }

    /// Captures surfaces and relights probes of one (checked) request inside an
    /// irradiance capture.
    fn relight_volume(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        settings: &RenderSettings,
        request: &IrradianceRelightRequest,
        blend_time: f32,
    ) -> IrradianceRelightStep {
        let handle = request.volume;
        let Some(counts) = self
            .gi
            .volumes
            .get(handle.index, handle.generation)
            .map(|v| v.counts)
        else {
            return IrradianceRelightStep::default();
        };
        // Taken out of the map while its probes render (they borrow the renderer).
        let Some(mut relight) = self.gi.relights.remove(&handle) else {
            return IrradianceRelightStep::default();
        };
        let transform = request.transform;
        let volume = gpu_volume(
            transform,
            counts,
            0,
            1.0,
            0.0,
            bake_normal_bias(&transform, counts),
        );
        let captures = self.capture_surfaces(ctx, frame, settings, request, &mut relight, volume);
        let (probes, finished) = if relight.ready() && request.probes > 0 {
            self.reshade_probes(
                ctx,
                frame,
                settings,
                request,
                &mut relight,
                volume,
                blend_time,
            )
        } else {
            (0, false)
        };
        let step = IrradianceRelightStep {
            probes,
            pass: relight.order.len() as u32,
            finished,
            captures,
            captured: relight.surfaces.captured.min(relight.order.len()) as u32,
        };
        self.gi.capture = None;
        self.gi.surface_targets = None;
        self.lighting_group = None;
        self.gi.relights.insert(handle, relight);
        step
    }

    /// Captures the surfaces of the request's next probes (the ones not captured yet, then
    /// with `refresh` every one in turn). Returns how many.
    fn capture_surfaces(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        settings: &RenderSettings,
        request: &IrradianceRelightRequest,
        relight: &mut Relight,
        volume: GpuGiVolume,
    ) -> u32 {
        let slots = relight.order.len();
        let wanted = request.captures.min(MAX_SURFACE_CAPTURES) as usize;
        let count = if relight.ready() {
            if request.refresh {
                wanted.min(slots)
            } else {
                0
            }
        } else {
            wanted.min(slots - relight.surfaces.captured)
        };
        let Some(reshader) = &self.gi.reshader else {
            return 0;
        };
        if count == 0 {
            return 0;
        }
        let store = reshader.store.clone();
        // Surfaces only: no lights or shadows to prepare for them.
        let mut surface_settings = settings.clone();
        surface_settings.shadows.enabled = false;
        surface_settings.shadows.local_shadows = false;
        // Captured like a bake's faces (both faces drawn, back faces flagged): any buffer
        // stands for the volume (nothing is lit).
        self.gi.capture = Some((relight.bounce_buffers[0].clone(), volume));
        self.lighting_group = None;
        let [nx, ny, nz, _] = volume.counts_offset.map(|n| n.max(1));
        let counts = [nx, ny, nz];
        let size = relight.surfaces.size;
        for _ in 0..count {
            let slot = relight.surfaces.cursor;
            let i = relight.order[slot];
            let local =
                IrradianceVolumeData::probe_position(counts, i % nx, (i / nx) % ny, i / (nx * ny));
            let position = request.transform.transform_point3(local);
            for face in 0..6 {
                self.gi.surface_targets = Some(relight.surfaces.face_views(face));
                self.capture_face(
                    ctx,
                    frame,
                    &surface_settings,
                    position,
                    face as usize,
                    &relight.surfaces.targets[0],
                );
            }
            self.gi.surface_targets = None;
            ctx.queue.write_buffer(
                &relight.surfaces.store_params,
                0,
                bytemuck::cast_slice(&[slot as u32, size, 0, 0]),
            );
            let mut encoder = ctx
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("surface store"),
                });
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("surface store"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&store);
                pass.set_bind_group(0, &relight.surfaces.store_group, &[]);
                pass.dispatch_workgroups((6 * size * size).div_ceil(STORE_THREADS), 1, 1);
            }
            // Submitted now: the next probe renders into the same targets.
            ctx.queue.submit([encoder.finish()]);
            relight.surfaces.cursor = (slot + 1) % slots;
            relight.surfaces.captured = relight.surfaces.captured.max(slot + 1);
        }
        self.probe_faces_rendered += 6 * count as u64;
        count as u32
    }

    /// Relights the request's next probes from their surfaces (the cache is complete):
    /// plans the lights and shadows once, then one dispatch per pass the probes fall in.
    /// Returns how many, and whether the last pass ended.
    #[allow(clippy::too_many_arguments)]
    fn reshade_probes(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        settings: &RenderSettings,
        request: &IrradianceRelightRequest,
        relight: &mut Relight,
        volume: GpuGiVolume,
        blend_time: f32,
    ) -> (u32, bool) {
        // At most one pass per call (the order never repeats a probe within a call), ending
        // early with the last pass.
        let count = (request.probes.min(MAX_RELIGHT_PROBES) as usize).min(relight.order.len());
        if count == 0 {
            return (0, false);
        }
        let transform = request.transform;
        let center = transform.transform_point3(Vec3::ZERO);
        let radius = box_radius(transform);
        // The lights and shadows of the whole box: one frame planned from its centre, its
        // sun cascades grown by the box's radius (every probe's view is covered as far as
        // its own captures would shadow it), its shadow passes recorded alone.
        let (_, far, _) = frame.camera.sanitized();
        let mut light_settings = settings.clone();
        light_settings.shadows.max_distance =
            finite_or(settings.shadows.max_distance, 100.0).max(0.0) + radius;
        let camera = CameraDesc {
            view: glam::camera::rh::view::look_at_mat4(center, center + Vec3::NEG_Z, Vec3::Y),
            position: center,
            fov_y_radians: std::f32::consts::FRAC_PI_2,
            near: LIGHTING_NEAR,
            far: far.max(LIGHTING_NEAR * 2.0) + radius,
            ortho_half_height: None,
            exposure_compensation: 0.0,
            grading: None,
            depth_of_field: None,
        };
        let lighting_frame = FrameDesc {
            camera,
            settings: &light_settings,
            debug_lines: &[],
            debug_triangles: &[],
            debug_view: crate::frame::DebugView::Lit,
            delta_time: 0.0,
            particle_batches: &[],
            particles: &[],
            reflection_probes: &[],
            ..*frame
        };
        let source = (relight.bounce % 2) as usize;
        self.gi.capture = Some((relight.bounce_buffers[source].clone(), volume));
        self.lighting_group = None;
        // Shadow caches are checked against the casters (surface captures of this session
        // rendered none: nothing to trust).
        self.shadow_session = None;
        let size = relight.surfaces.size;
        let plan = self.plan_frame(ctx, &lighting_frame, HDR_FORMAT, size, size);
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("irradiance relight shadows"),
            });
        self.record_shadows(&mut encoder, &plan);
        ctx.queue.submit([encoder.finish()]);

        let [nx, ny, nz, _] = volume.counts_offset.map(|n| n.max(1));
        let counts = [nx, ny, nz];
        let mut uniform = ReshadeUniform {
            size: [size, 0, 0, 0],
            center: center.extend(0.0).to_array(),
            ..sky_uniform(settings)
        };
        for face in 0..6 {
            let (forward, up) = cube_face_basis(face);
            uniform.forward[face] = forward.extend(0.0).to_array();
            uniform.up[face] = up.extend(0.0).to_array();
        }
        let mut done = 0;
        let mut finished = false;
        while done < count && !finished {
            // The probes left in this pass.
            let n = (count - done).min(relight.order.len() - relight.cursor);
            let jobs: Vec<RelightJob> = (relight.cursor..relight.cursor + n)
                .map(|slot| {
                    let i = relight.order[slot];
                    let local = IrradianceVolumeData::probe_position(
                        counts,
                        i % nx,
                        (i / nx) % ny,
                        i / (nx * ny),
                    );
                    RelightJob {
                        ids: [i, slot as u32, 0, 0],
                        position: transform.transform_point3(local).extend(0.0).to_array(),
                    }
                })
                .collect();
            self.dispatch_reshade(ctx, relight, &mut uniform, &jobs);
            done += n;
            relight.cursor += n;
            if relight.cursor == relight.order.len() {
                relight.cursor = 0;
                relight.bounce += 1;
                if relight.bounce == relight.bounces {
                    // The call ends with the result: the next starts the next relight.
                    self.finish_relight(ctx, relight, blend_time);
                    finished = true;
                } else if done < count {
                    // The next pass reads the light of this one.
                    let source = (relight.bounce % 2) as usize;
                    self.gi.capture = Some((relight.bounce_buffers[source].clone(), volume));
                    self.lighting_group = None;
                }
            }
        }
        (done as u32, finished)
    }

    /// Relights `jobs` (probes of the current pass) into the pass's buffer: one dispatch,
    /// a workgroup per probe, reading the light of the pass before through the lighting
    /// group.
    fn dispatch_reshade(
        &mut self,
        ctx: &GpuContext,
        relight: &mut Relight,
        uniform: &mut ReshadeUniform,
        jobs: &[RelightJob],
    ) {
        let device = &ctx.device;
        self.ensure_lighting_groups(device);
        let (Some(reshader), Some(lighting_group)) = (&self.gi.reshader, &self.lighting_group)
        else {
            return;
        };
        let bytes = size_of_val(jobs) as u64;
        if relight.jobs.size() < bytes {
            relight.jobs = jobs_buffer(device, jobs.len().next_power_of_two());
        }
        ctx.queue
            .write_buffer(&relight.jobs, 0, bytemuck::cast_slice(jobs));
        let target = &relight.bounce_buffers[1 - (relight.bounce % 2) as usize];
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("irradiance relight group"),
            layout: &reshader.reshade_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 20,
                    resource: relight.params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 21,
                    resource: relight.jobs.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 22,
                    resource: relight.surfaces.buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 23,
                    resource: target.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 24,
                    resource: wgpu::BindingResource::TextureView(&self.environment.env_view),
                },
            ],
        });
        let max_groups = device.limits().max_compute_workgroups_per_dimension.max(1) as usize;
        let mut first = 0;
        while first < jobs.len() {
            let n = (jobs.len() - first).min(max_groups);
            uniform.size[1] = first as u32;
            ctx.queue
                .write_buffer(&relight.params, 0, bytemuck::bytes_of(uniform));
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("irradiance relight"),
            });
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("irradiance relight"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&reshader.reshade);
                pass.set_bind_group(0, &reshader.empty_group, &[]);
                pass.set_bind_group(1, &group, &[]);
                pass.set_bind_group(2, lighting_group, &[]);
                pass.dispatch_workgroups(n as u32, 1, 1);
            }
            // Submitted now: the next dispatch rewrites the parameters.
            ctx.queue.submit([encoder.finish()]);
            first += n;
        }
    }

    /// The last pass of `relight` ended: its light becomes the result and the next pass
    /// starts over.
    fn finish_relight(&self, ctx: &GpuContext, relight: &mut Relight, blend_time: f32) {
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("irradiance relight result"),
            });
        // The last pass wrote the buffer the next one would read.
        let last = &relight.bounce_buffers[(relight.bounces % 2) as usize];
        encoder.copy_buffer_to_buffer(last, 0, &relight.result, 0, last.size());
        relight.restart(&mut encoder);
        ctx.queue.submit([encoder.finish()]);
        relight.settling = Some(SETTLE_TIME_CONSTANTS * blend_time);
    }

    /// Moves the shown probes of every unsettled dynamic volume towards its result (`dt`
    /// seconds after the last call) and has the frame buffer copy them again.
    fn blend_relit_volumes(&mut self, ctx: &GpuContext, dt: f32, blend_time: f32) {
        let Some(blender) = &self.gi.blender else {
            return;
        };
        let mut encoder: Option<wgpu::CommandEncoder> = None;
        let mut blended = Vec::new();
        for (handle, relight) in &mut self.gi.relights {
            let Some(left) = relight.settling else {
                continue;
            };
            let factor = blend_factor(dt, blend_time, left);
            if factor <= 0.0 {
                continue;
            }
            relight.settling = (factor < 1.0).then_some(left - dt);
            let words = (relight.result.size() / 16) as u32;
            let uniform = BlendUniform {
                count: [words, 0, 0, 0],
                factor: [factor, 0.0, 0.0, 0.0],
            };
            ctx.queue
                .write_buffer(&relight.blend_params, 0, bytemuck::bytes_of(&uniform));
            let encoder = encoder.get_or_insert_with(|| {
                ctx.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("irradiance relight blend"),
                    })
            });
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("irradiance relight blend"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&blender.pipeline);
            pass.set_bind_group(0, &relight.blend_group, &[]);
            pass.dispatch_workgroups(words.div_ceil(BLEND_THREADS), 1, 1);
            blended.push(*handle);
        }
        // Submitted now: queue order puts the blend before the frame that reads it.
        if let Some(encoder) = encoder {
            ctx.queue.submit([encoder.finish()]);
        }
        for slot in &mut self.gi.slots {
            if slot.is_some_and(|(h, _)| blended.contains(&h)) {
                // Copied into the frame buffer again by the next frame.
                *slot = None;
            }
        }
    }

    /// Whether `volume` is dynamic and its shown probes are still blending towards its
    /// result (a host can stop calling [`Self::relight_irradiance_volumes`] once no volume
    /// is, and nothing asks for relights).
    #[must_use]
    pub fn irradiance_volume_settling(&self, volume: IrradianceVolumeHandle) -> bool {
        self.gi
            .relights
            .get(&volume)
            .is_some_and(|r| r.settling.is_some())
    }

    /// Reads the probes `volume` shows back from the GPU, waiting for it (for tools and
    /// tests: this stalls, never call it from a frame loop).
    pub fn read_irradiance_volume(
        &self,
        ctx: &GpuContext,
        volume: IrradianceVolumeHandle,
    ) -> Result<IrradianceVolumeData, RenderError> {
        let Some(v) = self.gi.volumes.get(volume.index, volume.generation) else {
            return Err(RenderError::InvalidInput(
                "read of an irradiance volume that does not exist".into(),
            ));
        };
        let size = v.buffer.size();
        let staging = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("irradiance volume readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("irradiance volume readback"),
            });
        encoder.copy_buffer_to_buffer(&v.buffer, 0, &staging, 0, size);
        ctx.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        staging.map_async(wgpu::MapMode::Read, .., move |r| {
            // The receiver waits below; a send error only means it gave up.
            let _ = tx.send(r);
        });
        ctx.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| RenderError::Readback(e.to_string()))?;
        rx.recv()
            .map_err(|e| RenderError::Readback(e.to_string()))?
            .map_err(|e| RenderError::Readback(e.to_string()))?;
        let words: Vec<f32> = {
            let view = staging
                .get_mapped_range(..)
                .map_err(|e| RenderError::Readback(e.to_string()))?;
            // The mapped range is not guaranteed to be 4-byte aligned in memory.
            let (chunks, _) = view.as_chunks::<4>();
            chunks.iter().map(|b| f32::from_le_bytes(*b)).collect()
        };
        staging.unmap();
        let count = (size / PROBE_BYTES) as usize;
        Ok(IrradianceVolumeData {
            counts: v.counts,
            probes: probes_from_words(&words, count),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_relight_order_visits_every_probe_once_per_pass_spread_out() {
        for count in [1, 2, 3, 4, 6, 12, 27, 64, 100, 5760] {
            let order = relight_order(count, |_| false);
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, (0..count).collect::<Vec<_>>(), "count {count}");
        }
        // Consecutive probes are far apart in the grid's index order.
        let order = relight_order(5760, |_| false);
        assert!(order.windows(2).all(|w| w[0].abs_diff(w[1]) > 1000));
        // Skipped probes are left out, the rest keep their order.
        let even = relight_order(10, |i| i % 2 == 1);
        assert!(even.iter().all(|i| i % 2 == 0));
        assert_eq!(even.len(), 5);
        assert!(relight_order(0, |_| false).is_empty());
        // Deterministic.
        assert_eq!(relight_order(5760, |_| false), order);
    }

    #[test]
    fn surface_caches_shrink_to_fit_one_binding() {
        let slot = |size| surface_slot_bytes(size);
        assert_eq!(slot(16), 6 * 16 * 16 * 20);
        // The request's size, within the bake's range and the cache's cap.
        assert_eq!(surface_size(16, 100, u64::MAX), 16);
        assert_eq!(surface_size(64, 100, u64::MAX), MAX_SURFACE_RESOLUTION);
        assert_eq!(surface_size(1, 100, u64::MAX), BAKE_RESOLUTION_RANGE.0);
        // Halved until it fits (the TPS demo's 3527 probes at 16² need 108 MB).
        assert_eq!(surface_size(16, 3527, 3527 * slot(16)), 16);
        assert_eq!(surface_size(16, 3527, 3527 * slot(16) - 1), 8);
        assert_eq!(surface_size(16, 3527, 3527 * slot(8) - 1), 4);
        // Never below the smallest, even when that does not fit.
        assert_eq!(surface_size(16, 65_536, 1 << 20), MIN_SURFACE_RESOLUTION);
        // An empty pass still has a slot.
        assert_eq!(surface_size(16, 0, slot(16)), 16);
    }

    #[test]
    fn the_lighting_view_covers_the_whole_box() {
        let t = Mat4::from_scale_rotation_translation(
            Vec3::new(3.0, 4.0, 12.0),
            glam::Quat::from_rotation_y(0.7),
            Vec3::new(5.0, -2.0, 1.0),
        );
        assert!((box_radius(t) - 13.0).abs() < 1e-4, "{}", box_radius(t));
        assert_eq!(box_radius(Mat4::IDENTITY), 3f32.sqrt());
    }

    #[test]
    fn relights_see_the_sky_the_sky_pass_draws() {
        let mut settings = RenderSettings {
            ibl_intensity: 2.0,
            sky_intensity: 0.5,
            sky_tint: Vec3::new(1.0, f32::NAN, 0.5),
            clear_color: Vec3::splat(1e9),
            show_skybox: false,
            ..RenderSettings::default()
        };
        let u = sky_uniform(&settings);
        assert_eq!(u.sky, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(u.sky_tint, [1.0, 1.0, 0.5, 0.0], "a bad channel is white");
        assert!(
            u.clear[0] <= MAX_HALF && u.clear[0] > 1000.0,
            "{:?}",
            u.clear
        );
        settings.show_skybox = true;
        settings.ibl_intensity = f32::INFINITY;
        assert_eq!(sky_uniform(&settings).sky[..2], [0.5, 1.0]);
    }

    #[test]
    fn blending_is_exponential_and_snaps_when_settled() {
        // One time constant moves 63 %, two frames of half one compound to the same.
        let one = blend_factor(1.0, 1.0, 6.0);
        assert!((one - (1.0 - (-1.0f32).exp())).abs() < 1e-6);
        let half = blend_factor(0.5, 1.0, 6.0);
        assert!(((1.0 - half) * (1.0 - half) - (1.0 - one)).abs() < 1e-6);
        // No time, no change; no blend time or no settling left, a snap.
        assert_eq!(blend_factor(0.0, 1.0, 6.0), 0.0);
        assert_eq!(blend_factor(0.1, 0.0, 6.0), 1.0);
        assert_eq!(blend_factor(0.1, 1.0, 0.05), 1.0);
    }
}
