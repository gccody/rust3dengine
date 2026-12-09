//! Dynamic irradiance volumes: the probes of an uploaded volume lit again while the game
//! runs ([`Renderer::relight_irradiance_volumes`]).
//!
//! A bake is too slow to redo in one frame when a light changes (every probe renders six
//! views of the scene, once per bounce), but its unit of work is small: one probe. A
//! relight is a bake spread over frames: a few probes per call, captured exactly the way
//! the bake captures them (`capture_face` with the volume bound and back faces flagged, so
//! the projection also recomputes each probe's validity; the six faces of a probe share one
//! set of shadow maps and the probes of a call one draw preparation, in irradiance capture
//! storage of their own), over the same bounces: the first pass sees a black volume, each
//! later one the light of the pass before (two buffers in turn, like the bake's). So a
//! relit volume matches a bake of the same scene, and a light switched off leaves nothing
//! behind once the passes are done.
//!
//! When the last pass ends, its light becomes the volume's *result*, and what frames show
//! (the volume's own buffer) moves towards it by a compute pass every call: an exponential
//! blend with the caller's time constant, snapped exactly once six time constants passed,
//! so new light fades in instead of popping. The order in which probes are lit is fixed
//! per volume (a stride through the grid, coprime with the probe count), which makes runs
//! deterministic. Probes a bake found inside geometry can be left out (`skip_buried`): they
//! are never shaded, and on a level like the TPS demo's they are a large share of the grid.
//!
//! Nothing here runs for static volumes; a dynamic volume costs three probe buffers and a
//! capture face array (about 200 bytes per probe plus a few hundred kilobytes), plus the
//! captures it is asked for.

use bytemuck::{Pod, Zeroable};

use super::Renderer;
use super::gi::{PROBE_BYTES, ShProjector, bake_normal_bias, gpu_volume, probes_from_words};
use super::probes::{capture_faces_texture, capture_settings};
use crate::context::GpuContext;
use crate::effects::cube_face_basis;
use crate::error::RenderError;
use crate::frame::FrameDesc;
use crate::gpu_util::{self, src, uniform_entry};
use crate::lighting::{
    BAKE_RESOLUTION_RANGE, IrradianceRelightRequest, IrradianceRelightStep, IrradianceVolumeData,
    IrradianceVolumeHandle, MAX_BAKE_BOUNCES, MAX_RELIGHT_PROBES,
};
use crate::lighting_uniforms::ShProjectUniform;
use crate::pipelines::storage_rw_entry;
use crate::settings::RenderSettings;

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

/// What a dynamic volume keeps between relights.
#[derive(Debug)]
pub(super) struct Relight {
    /// The light of the pass before (read by captures) and of this pass (written by the
    /// projection), in turn: pass `b` reads `bounce_buffers[b % 2]`.
    bounce_buffers: [wgpu::Buffer; 2],
    /// The light of the last finished passes: what the shown probes blend towards.
    result: wgpu::Buffer,
    /// The six faces of the probe being captured.
    faces: wgpu::Texture,
    params: wgpu::Buffer,
    /// Projection of `faces` into `bounce_buffers[1 - b % 2]`, by `b % 2`.
    project_groups: [wgpu::BindGroup; 2],
    blend_params: wgpu::Buffer,
    /// Blend of `result` into the volume's buffer.
    blend_group: wgpu::BindGroup,
    /// The probes of a pass, in relight order.
    order: Vec<u32>,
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
        let size = u64::from(self.faces.width());
        // Three probe buffers and six Rgba16Float faces.
        self.result.size() * 3 + size * size * 6 * 8
    }

    /// Drops the passes done so far: the next probe starts the first pass (black volume).
    fn restart(&mut self, encoder: &mut wgpu::CommandEncoder) {
        self.cursor = 0;
        self.bounce = 0;
        for b in &self.bounce_buffers {
            encoder.clear_buffer(b, 0, None);
        }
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

impl Renderer {
    /// Lights probes of uploaded irradiance volumes again (dynamic GI): each request
    /// captures up to `probes` probes of its volume from the scene of `frame` the way a
    /// bake does (six faces each at `resolution`², `bounces` passes over the volume, the
    /// first seeing it black), continuing where the last call stopped (see
    /// [`IrradianceRelightStep`]). When a volume's last pass ends its light becomes the
    /// volume's result, and every dynamic volume, requested or not, moves the probes frames
    /// show towards its result: by `1 − e^(−delta_time / blend_time)` per call, snapping
    /// exactly once `6 × blend_time` passed (a `blend_time` of 0 shows new light at once).
    /// Call it once per frame while dynamic volumes exist (with no requests to only blend);
    /// frames rendered afterwards see the result. Returns one result per request; a failing
    /// request fails alone.
    ///
    /// A probe costs about six renders of the scene at the capture size (the CPU work of
    /// culling and recording six views, like a bake's probe). Nothing is waited for.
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
        let checked: Vec<Result<u32, RenderError>> = requests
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
        let wanted = |r: &IrradianceRelightRequest| r.probes.min(MAX_RELIGHT_PROBES);
        let capturing = requests
            .iter()
            .zip(&checked)
            .any(|(r, c)| c.as_ref().is_ok_and(|pass| *pass > 0) && wanted(r) > 0);
        let saved = capturing.then(|| self.begin_capture(ctx, super::CaptureKind::Irradiance));
        let mut settings = capture_settings(frame.settings);
        // At a few dozen pixels per face screen-space occlusion is noise (as in bakes).
        settings.ssao.enabled = false;
        let mut results = Vec::with_capacity(requests.len());
        for (request, checked) in requests.iter().zip(checked) {
            results.push(checked.map(|pass| {
                let (probes, finished) = if pass > 0 && wanted(request) > 0 {
                    self.relight_probes(ctx, frame, &settings, request, blend_time)
                } else {
                    (0, false)
                };
                IrradianceRelightStep {
                    probes,
                    pass,
                    finished,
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

    /// Checks a relight request and makes sure its volume's relight state matches it
    /// (created, capture size, order, bounces; restarted when asked). Returns the probes
    /// of a pass.
    fn prepare_relight(
        &mut self,
        ctx: &GpuContext,
        request: &IrradianceRelightRequest,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<u32, RenderError> {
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
        let size = request
            .resolution
            .clamp(BAKE_RESOLUTION_RANGE.0, BAKE_RESOLUTION_RANGE.1);
        let bounces = request.bounces.clamp(1, MAX_BAKE_BOUNCES);
        let device = &ctx.device;
        let projector = self
            .gi
            .projector
            .get_or_insert_with(|| ShProjector::new(device));
        let blender = self.gi.blender.get_or_insert_with(|| Blender::new(device));
        let project_groups =
            |faces: &wgpu::Texture, params: &wgpu::Buffer, targets: &[wgpu::Buffer; 2]| {
                let view = faces.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("relight faces"),
                    dimension: Some(wgpu::TextureViewDimension::D2Array),
                    ..Default::default()
                });
                // Pass `b` reads `targets[b % 2]` and writes the other one.
                [1, 0].map(|target: usize| {
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("relight projection group"),
                        layout: &projector.layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: params.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: targets[target].as_entire_binding(),
                            },
                        ],
                    })
                })
            };
        let order = || {
            relight_order(volume.probe_count(), |i| {
                request.skip_buried && volume.is_buried(i)
            })
        };
        if let Some(relight) = self.gi.relights.get_mut(&handle) {
            if relight.faces.width() != size {
                relight.faces = capture_faces_texture(device, "relight faces", size);
                relight.project_groups =
                    project_groups(&relight.faces, &relight.params, &relight.bounce_buffers);
            }
            if relight.skip_buried != request.skip_buried {
                relight.order = order();
                relight.skip_buried = request.skip_buried;
                relight.restart(encoder);
            }
            if request.restart || relight.bounces != bounces {
                relight.bounces = bounces;
                relight.restart(encoder);
            }
            return Ok(relight.order.len() as u32);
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
        let faces = capture_faces_texture(device, "relight faces", size);
        let params = super::uniform_buffer(
            device,
            "relight projection params",
            size_of::<ShProjectUniform>() as u64,
        );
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
            project_groups: project_groups(&faces, &params, &bounce_buffers),
            bounce_buffers,
            result,
            faces,
            params,
            blend_params,
            blend_group,
            order: order(),
            skip_buried: request.skip_buried,
            cursor: 0,
            bounce: 0,
            bounces,
            settling: None,
        };
        let pass = relight.order.len() as u32;
        self.gi.relights.insert(handle, relight);
        Ok(pass)
    }

    /// Captures and projects the next probes of one (checked) request, inside an
    /// irradiance capture. Returns how many, and whether the last pass ended.
    fn relight_probes(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        settings: &RenderSettings,
        request: &IrradianceRelightRequest,
        blend_time: f32,
    ) -> (u32, bool) {
        let handle = request.volume;
        let Some(counts) = self
            .gi
            .volumes
            .get(handle.index, handle.generation)
            .map(|v| v.counts)
        else {
            return (0, false);
        };
        // Taken out of the map while its probes render (they borrow the renderer).
        let Some(mut relight) = self.gi.relights.remove(&handle) else {
            return (0, false);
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
        // At most one pass per call (the order never repeats a probe within a call), ending
        // early with the last pass.
        let count = (request.probes.min(MAX_RELIGHT_PROBES) as usize).min(relight.order.len());
        let [nx, ny, _] = counts.map(|n| n.max(1));
        let mut finished = false;
        let mut bound = None;
        let mut done = 0;
        while done < count && !finished {
            let source = (relight.bounce % 2) as usize;
            if bound != Some(source) {
                // Captures see the light of the pass before (black in the first).
                self.gi.capture = Some((relight.bounce_buffers[source].clone(), volume));
                self.lighting_group = None;
                bound = Some(source);
            }
            let i = relight.order[relight.cursor];
            let local =
                IrradianceVolumeData::probe_position(counts, i % nx, (i / nx) % ny, i / (nx * ny));
            let position = transform.transform_point3(local);
            for face in 0..6 {
                self.capture_face(ctx, frame, settings, position, face, &relight.faces);
            }
            self.project_relit(ctx, &relight, i);
            done += 1;
            relight.cursor += 1;
            if relight.cursor == relight.order.len() {
                relight.cursor = 0;
                relight.bounce += 1;
                if relight.bounce == relight.bounces {
                    // The call ends with the result: the next starts the next relight.
                    self.finish_relight(ctx, &mut relight, blend_time);
                    finished = true;
                }
            }
        }
        self.gi.capture = None;
        self.lighting_group = None;
        self.gi.relights.insert(handle, relight);
        (done as u32, finished)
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

    /// Projects the captured faces of probe `probe` into the buffer of the current pass.
    fn project_relit(&self, ctx: &GpuContext, relight: &Relight, probe: u32) {
        let Some(projector) = &self.gi.projector else {
            return;
        };
        let mut params = ShProjectUniform::zeroed();
        params.probe = [probe, relight.faces.width(), 0, 0];
        for face in 0..6 {
            let (forward, up) = cube_face_basis(face);
            params.forward[face] = forward.extend(0.0).to_array();
            params.up[face] = up.extend(0.0).to_array();
        }
        ctx.queue
            .write_buffer(&relight.params, 0, bytemuck::bytes_of(&params));
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("relight projection"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("relight projection"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&projector.pipeline);
            pass.set_bind_group(
                0,
                &relight.project_groups[(relight.bounce % 2) as usize],
                &[],
            );
            pass.dispatch_workgroups(1, 1, 1);
        }
        // Submitted now: the next probe rewrites the parameters and the faces.
        ctx.queue.submit([encoder.finish()]);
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
