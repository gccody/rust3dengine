//! Irradiance volumes on the GPU: uploaded volumes, the per-frame selection, and the bake.
//!
//! Every uploaded volume keeps its probes in a storage buffer of its own. The (up to four)
//! volumes of a frame are copied into one frame buffer that the forward shader reads,
//! only when the selection changes, like the reflection probe atlas; scenes without
//! volumes hold a 256-byte placeholder and write nothing per frame.
//!
//! **Baking** renders, for every probe, the six cube faces around it with the regular
//! frame graph (the reflection probe capture, at a small resolution; the faces share one
//! set of omnidirectional shadow maps and one draw preparation), then a compute pass
//! projects the faces onto L1 spherical harmonics straight into a GPU buffer. Bounces
//! ping-pong between two buffers: the first bounce is captured with the volume bound but
//! black (no sky light leaks into closed rooms), every later one with the previous
//! bounce's result, so light travels one surface further per bounce. Captures render
//! without back-face culling and flag back faces of one-sided surfaces, which the
//! projection turns into each probe's validity. Nothing is waited for: the bake advances a
//! few probes per [`Renderer::step_irradiance_bake`] call (the editor calls it once per
//! frame), and the result is mapped asynchronously at the end.

use std::sync::{Arc, OnceLock};

use bytemuck::Zeroable;
use glam::{Mat4, Vec3};

use super::probes::{capture_faces_texture, capture_settings};
use super::{GrowBuffer, Renderer};
use crate::context::GpuContext;
use crate::effects::cube_face_basis;
use crate::error::RenderError;
use crate::frame::FrameDesc;
use crate::gpu_util::{self, src, texture_entry, uniform_entry};
use crate::lighting::{
    BAKE_RESOLUTION_RANGE, BakeProgress, BakeStatus, IrradianceBakeSettings, IrradianceVolumeData,
    IrradianceVolumeDesc, IrradianceVolumeHandle, MAX_BAKE_BOUNCES, MAX_FRAME_VOLUMES, ProbeSh,
    box_half_extents, select_volumes,
};
use crate::lighting_uniforms::{GiUniform, GpuGiVolume, ShProjectUniform};
use crate::math::Frustum;
use crate::pipelines::storage_rw_entry;
use crate::pool::Pool;
use crate::uniforms::MAX_HALF;

/// Bytes per probe on the GPU: four `vec4<f32>`.
pub(super) const PROBE_BYTES: u64 = 64;

/// One uploaded volume.
#[derive(Debug)]
pub(super) struct GpuVolume {
    pub(super) buffer: wgpu::Buffer,
    pub(super) counts: [u32; 3],
    /// Probes the uploaded data marks as inside geometry (validity 0), one bit each: a
    /// dynamic relight can leave them out (see `IrradianceRelightRequest::skip_buried`).
    pub(super) buried: Vec<u64>,
}

impl GpuVolume {
    pub(super) fn probe_count(&self) -> u32 {
        self.counts.iter().product()
    }

    /// Whether probe `i` was inside geometry in the uploaded data.
    pub(super) fn is_buried(&self, i: u32) -> bool {
        self.buried
            .get(i as usize / 64)
            .is_some_and(|w| w & (1 << (i % 64)) != 0)
    }
}

/// Irradiance volume state of the renderer.
#[derive(Debug)]
pub(super) struct GiState {
    /// The frame's [`GiUniform`].
    pub(super) uniform: wgpu::Buffer,
    /// The probes of the frame's volumes, back to back.
    pub(super) probes: GrowBuffer,
    pub(super) volumes: Pool<GpuVolume>,
    /// The volume copied into each slot of the frame buffer, and its first probe.
    pub(super) slots: [Option<(IrradianceVolumeHandle, u32)>; MAX_FRAME_VOLUMES],
    /// Volumes written by the last frame's uniform (0: nothing to clear).
    last_count: u32,
    bake: Option<BakeJob>,
    pub(super) projector: Option<ShProjector>,
    /// While a bake or a relight captures: the buffer bound as the probes, and the
    /// volume's uniform.
    pub(super) capture: Option<(wgpu::Buffer, GpuGiVolume)>,
    /// Dynamic volumes: what their relights keep between calls (see `gi_relight`).
    pub(super) relights:
        std::collections::BTreeMap<IrradianceVolumeHandle, super::gi_relight::Relight>,
    /// The blend pipeline of dynamic volumes (created by the first relight).
    pub(super) blender: Option<super::gi_relight::Blender>,
    /// The relight and surface-store pipelines of dynamic volumes (created by the first
    /// relight).
    pub(super) reshader: Option<super::gi_relight::Reshader>,
    /// While a dynamic volume captures a probe face's surfaces: the face's two targets
    /// (frames encoded meanwhile render only `fs_surface`, see `passes.rs`).
    pub(super) surface_targets: Option<[wgpu::TextureView; 2]>,
}

impl GiState {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        Self {
            uniform: super::uniform_buffer(
                device,
                "irradiance volumes",
                size_of::<GiUniform>() as u64,
            ),
            probes: GrowBuffer::new(
                device,
                "irradiance volume probes",
                wgpu::BufferUsages::STORAGE,
                PROBE_BYTES,
            ),
            volumes: Pool::default(),
            slots: [None; MAX_FRAME_VOLUMES],
            last_count: 0,
            bake: None,
            projector: None,
            capture: None,
            relights: std::collections::BTreeMap::new(),
            blender: None,
            reshader: None,
            surface_targets: None,
        }
    }

    /// The buffer the lighting group binds as the probes.
    pub(super) fn probe_binding(&self) -> &wgpu::Buffer {
        self.capture
            .as_ref()
            .map_or(&self.probes.buffer, |(buffer, _)| buffer)
    }

    /// Whether a bake capture is being encoded (no culling, back faces flagged).
    pub(super) fn is_capturing(&self) -> bool {
        self.capture.is_some()
    }
}

/// The spherical-harmonics projection pipeline (created by the first bake).
#[derive(Debug)]
pub(super) struct ShProjector {
    pub(super) layout: wgpu::BindGroupLayout,
    pub(super) pipeline: wgpu::ComputePipeline,
}

impl ShProjector {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sh projection layout"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::COMPUTE, false),
                texture_entry(
                    1,
                    wgpu::ShaderStages::COMPUTE,
                    wgpu::TextureSampleType::Float { filterable: false },
                    wgpu::TextureViewDimension::D2Array,
                ),
                storage_rw_entry(2, wgpu::ShaderStages::COMPUTE),
            ],
        });
        let module = gpu_util::shader(device, "sh projection", &[src::SH_PROJECT]);
        let pipeline = gpu_util::compute_pipeline(
            device,
            "sh projection pipeline",
            &gpu_util::layout(device, "sh projection pl", &[&layout]),
            &module,
            "cs_project",
        );
        Self { layout, pipeline }
    }
}

/// A running bake.
#[derive(Debug)]
struct BakeJob {
    /// World positions of the probes (x fastest, then y, then z).
    positions: Vec<Vec3>,
    counts: [u32; 3],
    bounces: u32,
    bounce: u32,
    /// Next probe of the current bounce.
    next: u32,
    /// Faces of probe `next` already captured (into `faces`): steps end between faces,
    /// so one step can stay within a frame's budget even when a whole probe cannot.
    face: u32,
    /// Ping-pong probe buffers: bounce `b` reads `buffers[b % 2]` and writes the other.
    buffers: [wgpu::Buffer; 2],
    faces: wgpu::Texture,
    params: wgpu::Buffer,
    /// Projection into `buffers[i]`.
    groups: [wgpu::BindGroup; 2],
    volume: GpuGiVolume,
    settings: crate::settings::RenderSettings,
    readback: Option<PendingReadback>,
}

#[derive(Debug)]
struct PendingReadback {
    staging: wgpu::Buffer,
    /// Set by the map callback (shared with it: the renderer must stay `Sync`).
    done: Arc<OnceLock<Result<(), wgpu::BufferAsyncError>>>,
}

impl BakeJob {
    fn total(&self) -> u32 {
        self.positions.len() as u32 * self.bounces
    }

    /// Cube faces captured so far (six per probe and bounce).
    fn faces_done(&self) -> u64 {
        let per_bounce = self.positions.len() as u64;
        (u64::from(self.bounce) * per_bounce + u64::from(self.next)) * 6 + u64::from(self.face)
    }

    fn progress(&self) -> BakeProgress {
        let per_bounce = self.positions.len() as u32;
        BakeProgress {
            done: (self.bounce * per_bounce + self.next).min(self.total()),
            total: self.total(),
        }
    }
}

/// Bake settings with every value made usable: counts validated, bounces and resolution
/// clamped, the transform finite and invertible.
fn sanitize_bake(settings: &IrradianceBakeSettings) -> Result<(u32, u32), RenderError> {
    IrradianceVolumeData::new(settings.counts)?;
    let t = settings.transform;
    if !t.is_finite() || t.determinant().abs() < 1e-12 || !t.determinant().is_finite() {
        return Err(RenderError::InvalidInput(
            "irradiance bake box transform must be finite and invertible".into(),
        ));
    }
    let bounces = settings.bounces.clamp(1, MAX_BAKE_BOUNCES);
    let resolution = settings
        .resolution
        .clamp(BAKE_RESOLUTION_RANGE.0, BAKE_RESOLUTION_RANGE.1);
    Ok((bounces, resolution))
}

/// The GPU description of a volume in `transform` with `counts` probes, its probes at
/// `offset` of the bound probe buffer.
pub(super) fn gpu_volume(
    transform: Mat4,
    counts: [u32; 3],
    offset: u32,
    intensity: f32,
    blend: f32,
    normal_bias: f32,
) -> GpuGiVolume {
    GpuGiVolume {
        world_to_box: transform.inverse().to_cols_array_2d(),
        box_to_world: transform.to_cols_array_2d(),
        counts_offset: [counts[0], counts[1], counts[2], offset],
        params: [intensity, blend, normal_bias, 0.0],
        extents: box_half_extents(&transform).extend(0.0).to_array(),
    }
}

/// Normal bias of a bake: a quarter of the smallest probe spacing.
pub(super) fn bake_normal_bias(transform: &Mat4, counts: [u32; 3]) -> f32 {
    let h = box_half_extents(transform);
    let spacing = [
        2.0 * h.x / counts[0] as f32,
        2.0 * h.y / counts[1] as f32,
        2.0 * h.z / counts[2] as f32,
    ];
    0.25 * spacing.into_iter().fold(f32::INFINITY, f32::min)
}

/// Converts probe words read back from the GPU (four `vec4` per probe) into probes,
/// replacing values outside the half-float range or not finite by zero.
pub(super) fn probes_from_words(words: &[f32], count: usize) -> Vec<ProbeSh> {
    let clean = |v: f32| {
        if v.is_finite() {
            v.clamp(-MAX_HALF, MAX_HALF)
        } else {
            0.0
        }
    };
    (0..count)
        .map(|i| {
            let w = |k: usize| words.get(i * 16 + k).copied().map_or(0.0, clean);
            let rgb = |row: usize| Vec3::new(w(row * 4), w(row * 4 + 1), w(row * 4 + 2));
            ProbeSh {
                coefficients: [rgb(0), rgb(1), rgb(2), rgb(3)],
                validity: w(3).clamp(0.0, 1.0),
            }
        })
        .collect()
}

/// GPU words of probes: `[c0, validity], [cx, 0], [cy, 0], [cz, 0]`.
fn probe_words(probes: &[ProbeSh]) -> Vec<f32> {
    let mut words = Vec::with_capacity(probes.len() * 16);
    for p in probes {
        let [c0, cx, cy, cz] = p.coefficients;
        words.extend_from_slice(&[c0.x, c0.y, c0.z, p.validity]);
        for c in [cx, cy, cz] {
            words.extend_from_slice(&[c.x, c.y, c.z, 0.0]);
        }
    }
    words
}

impl Renderer {
    /// Uploads an irradiance volume (validated first) for frames to reference through
    /// [`IrradianceVolumeDesc`].
    pub fn create_irradiance_volume(
        &mut self,
        ctx: &GpuContext,
        data: &IrradianceVolumeData,
    ) -> Result<IrradianceVolumeHandle, RenderError> {
        use wgpu::util::DeviceExt;
        data.validate()?;
        let buffer = ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("irradiance volume"),
                contents: bytemuck::cast_slice(&probe_words(&data.probes)),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            });
        let mut buried = vec![0u64; data.probes.len().div_ceil(64)];
        for (i, p) in data.probes.iter().enumerate() {
            if p.validity <= 0.0 {
                buried[i / 64] |= 1 << (i % 64);
            }
        }
        let (index, generation) = self.gi.volumes.insert(GpuVolume {
            buffer,
            counts: data.counts,
            buried,
        });
        Ok(IrradianceVolumeHandle { index, generation })
    }

    /// Frees an irradiance volume. Returns `false` if the handle was already invalid.
    pub fn destroy_irradiance_volume(&mut self, volume: IrradianceVolumeHandle) -> bool {
        let removed = self
            .gi
            .volumes
            .remove(volume.index, volume.generation)
            .is_some();
        self.gi.relights.remove(&volume);
        for slot in &mut self.gi.slots {
            if slot.is_some_and(|(h, _)| h == volume) {
                *slot = None;
            }
        }
        removed
    }

    /// Whether `volume` refers to a live irradiance volume.
    #[must_use]
    pub fn is_irradiance_volume(&self, volume: IrradianceVolumeHandle) -> bool {
        self.gi
            .volumes
            .get(volume.index, volume.generation)
            .is_some()
    }

    /// Probe counts of a live irradiance volume (`None` for an invalid handle).
    #[must_use]
    pub fn irradiance_volume_counts(&self, volume: IrradianceVolumeHandle) -> Option<[u32; 3]> {
        self.gi
            .volumes
            .get(volume.index, volume.generation)
            .map(|v| v.counts)
    }

    /// Number of live irradiance volumes.
    #[must_use]
    pub fn irradiance_volume_count(&self) -> usize {
        self.gi.volumes.len()
    }

    /// GPU memory held for irradiance volumes in bytes: every volume's probes, the frame
    /// buffer the shader reads, and what dynamic volumes keep for their relights.
    #[must_use]
    pub fn irradiance_volume_memory(&self) -> u64 {
        self.gi.volumes.iter().map(|v| v.buffer.size()).sum::<u64>()
            + self.gi.probes.buffer.size()
            + self
                .gi
                .relights
                .values()
                .map(super::gi_relight::Relight::gpu_bytes)
                .sum::<u64>()
    }

    /// Starts baking an irradiance volume (replacing a bake in progress). The scene comes
    /// from the frames passed to [`Self::step_irradiance_bake`].
    pub fn start_irradiance_bake(
        &mut self,
        ctx: &GpuContext,
        settings: &IrradianceBakeSettings,
        frame_settings: &crate::settings::RenderSettings,
    ) -> Result<BakeProgress, RenderError> {
        self.before_queue_writes();
        let (bounces, resolution) = sanitize_bake(settings)?;
        let device = &ctx.device;
        let counts = settings.counts;
        let mut positions = Vec::new();
        for z in 0..counts[2] {
            for y in 0..counts[1] {
                for x in 0..counts[0] {
                    let local = IrradianceVolumeData::probe_position(counts, x, y, z);
                    positions.push(settings.transform.transform_point3(local));
                }
            }
        }
        let probe_count = positions.len() as u64;
        let buffer = |label: &str| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: probe_count * PROBE_BYTES,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        // wgpu zero-initializes buffers: the first bounce sees a black volume.
        let buffers = [buffer("irradiance bake a"), buffer("irradiance bake b")];
        let faces = capture_faces_texture(device, "irradiance bake faces", resolution);
        let faces_view = faces.create_view(&wgpu::TextureViewDescriptor {
            label: Some("irradiance bake faces"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let params = super::uniform_buffer(
            device,
            "sh projection params",
            size_of::<ShProjectUniform>() as u64,
        );
        let projector = self
            .gi
            .projector
            .get_or_insert_with(|| ShProjector::new(device));
        let group = |target: &wgpu::Buffer| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sh projection group"),
                layout: &projector.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: params.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&faces_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: target.as_entire_binding(),
                    },
                ],
            })
        };
        let groups = [group(&buffers[0]), group(&buffers[1])];
        let mut capture = capture_settings(frame_settings);
        // At a few dozen pixels per face screen-space occlusion is noise.
        capture.ssao.enabled = false;
        let volume = gpu_volume(
            settings.transform,
            counts,
            0,
            1.0,
            0.0,
            bake_normal_bias(&settings.transform, counts),
        );
        let job = BakeJob {
            positions,
            counts,
            bounces,
            bounce: 0,
            next: 0,
            face: 0,
            buffers,
            faces,
            params,
            groups,
            volume,
            settings: capture,
            readback: None,
        };
        let progress = job.progress();
        self.gi.bake = Some(job);
        Ok(progress)
    }

    /// Whether an irradiance bake is running.
    #[must_use]
    pub fn is_baking_irradiance(&self) -> bool {
        self.gi.bake.is_some()
    }

    /// Progress of the running bake.
    #[must_use]
    pub fn irradiance_bake_progress(&self) -> Option<BakeProgress> {
        self.gi.bake.as_ref().map(BakeJob::progress)
    }

    /// Cube faces the running bake has captured (six per probe capture): the unit of
    /// [`Self::step_irradiance_bake_faces`], for hosts that size steps by measured time.
    #[must_use]
    pub fn irradiance_bake_faces_done(&self) -> Option<u64> {
        self.gi.bake.as_ref().map(BakeJob::faces_done)
    }

    /// Abandons the running bake. Returns `false` if none was running.
    pub fn cancel_irradiance_bake(&mut self) -> bool {
        self.gi.bake.take().is_some()
    }

    /// Advances the running bake by up to `max_probes` probe captures (six small frames
    /// and a compute dispatch each) of the scene in `frame` (its camera is ignored; its
    /// draws, lights and environment are what the probes see). Nothing is waited for: once
    /// every bounce is captured the result is read back asynchronously and a later call
    /// returns [`BakeStatus::Finished`].
    pub fn step_irradiance_bake(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        max_probes: u32,
    ) -> Result<BakeStatus, RenderError> {
        self.before_queue_writes();
        self.advance_bake(ctx, frame, max_probes.max(1).saturating_mul(6), false)
    }

    /// [`Self::step_irradiance_bake`] by up to `max_faces` cube faces (at least one): a
    /// probe capture spans steps, so a host can keep each step within a frame budget in
    /// scenes where a whole probe (six renders) costs more than the budget. The faces of a
    /// probe captured in one step share its shadow maps and prepared draws; a probe split
    /// over two steps prepares them again in the second.
    pub fn step_irradiance_bake_faces(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        max_faces: u32,
    ) -> Result<BakeStatus, RenderError> {
        self.before_queue_writes();
        self.advance_bake(ctx, frame, max_faces.max(1), false)
    }

    /// Runs the bake to the end and waits for the result (for tools, tests and headless
    /// exports: this blocks for the whole bake, never call it from a frame loop).
    pub fn finish_irradiance_bake(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
    ) -> Result<IrradianceVolumeData, RenderError> {
        self.before_queue_writes();
        loop {
            match self.advance_bake(ctx, frame, u32::MAX, true)? {
                BakeStatus::Finished(data) => return Ok(data),
                BakeStatus::Idle => {
                    return Err(RenderError::InvalidInput(
                        "no irradiance bake is running".into(),
                    ));
                }
                BakeStatus::Running(_) => {}
            }
        }
    }

    fn advance_bake(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        max_faces: u32,
        wait: bool,
    ) -> Result<BakeStatus, RenderError> {
        let Some(job) = self.gi.bake.take() else {
            return Ok(BakeStatus::Idle);
        };
        if job.readback.is_some() {
            return self.poll_bake(ctx, job, wait);
        }
        let mut job = job;
        let mut budget = max_faces.max(1);
        let saved = self.begin_capture(ctx, super::CaptureKind::Irradiance);
        while budget > 0 && job.bounce < job.bounces {
            let source = &job.buffers[(job.bounce % 2) as usize];
            self.gi.capture = Some((source.clone(), job.volume));
            self.lighting_group = None;
            let position = job.positions[job.next as usize];
            while budget > 0 && job.face < 6 {
                let face = job.face as usize;
                self.capture_face(ctx, frame, &job.settings, position, face, &job.faces);
                job.face += 1;
                budget -= 1;
            }
            self.gi.capture = None;
            if job.face < 6 {
                // The budget ran out mid-probe: the next step captures the rest.
                break;
            }
            self.project_probe(ctx, &job);
            job.face = 0;
            job.next += 1;
            if job.next as usize == job.positions.len() {
                job.next = 0;
                job.bounce += 1;
            }
        }
        self.end_capture(saved);
        if job.bounce < job.bounces {
            let progress = job.progress();
            self.gi.bake = Some(job);
            return Ok(BakeStatus::Running(progress));
        }
        // Every bounce is captured: read the last one back.
        let result = &job.buffers[(job.bounces % 2) as usize];
        let staging = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("irradiance bake readback"),
            size: result.size(),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("irradiance bake readback"),
            });
        encoder.copy_buffer_to_buffer(result, 0, &staging, 0, result.size());
        ctx.queue.submit([encoder.finish()]);
        let done = Arc::new(OnceLock::new());
        let signal = Arc::clone(&done);
        staging.map_async(wgpu::MapMode::Read, .., move |r| {
            // Called once per mapping: the cell is always empty here.
            let _ = signal.set(r);
        });
        job.readback = Some(PendingReadback { staging, done });
        self.poll_bake(ctx, job, wait)
    }

    /// Checks (or with `wait`, waits for) the bake's readback.
    fn poll_bake(
        &mut self,
        ctx: &GpuContext,
        job: BakeJob,
        wait: bool,
    ) -> Result<BakeStatus, RenderError> {
        let poll = if wait {
            wgpu::PollType::wait_indefinitely()
        } else {
            wgpu::PollType::Poll
        };
        if let Err(e) = ctx.device.poll(poll) {
            log::warn!("irradiance bake: polling the device failed: {e}");
        }
        let Some(readback) = &job.readback else {
            self.gi.bake = Some(job);
            return Ok(BakeStatus::Running(BakeProgress::default()));
        };
        match readback.done.get() {
            Some(Ok(())) => {
                let words: Vec<f32> = {
                    let view = readback
                        .staging
                        .get_mapped_range(..)
                        .map_err(|e| RenderError::Readback(e.to_string()))?;
                    // The mapped range is not guaranteed to be 4-byte aligned in memory.
                    let (chunks, _) = view.as_chunks::<4>();
                    chunks.iter().map(|b| f32::from_le_bytes(*b)).collect()
                };
                readback.staging.unmap();
                let probes = probes_from_words(&words, job.positions.len());
                Ok(BakeStatus::Finished(IrradianceVolumeData {
                    counts: job.counts,
                    probes,
                }))
            }
            Some(Err(e)) => Err(RenderError::Readback(format!(
                "reading the irradiance bake back failed: {e}"
            ))),
            None => {
                let progress = job.progress();
                self.gi.bake = Some(job);
                Ok(BakeStatus::Running(progress))
            }
        }
    }

    /// Projects the captured faces of probe `job.next` onto spherical harmonics, into the
    /// bounce's target buffer.
    fn project_probe(&self, ctx: &GpuContext, job: &BakeJob) {
        let Some(projector) = &self.gi.projector else {
            return;
        };
        let mut params = ShProjectUniform::zeroed();
        params.probe = [job.next, job.faces.width(), 0, 0];
        for face in 0..6 {
            let (forward, up) = cube_face_basis(face);
            params.forward[face] = forward.extend(0.0).to_array();
            params.up[face] = up.extend(0.0).to_array();
        }
        ctx.queue
            .write_buffer(&job.params, 0, bytemuck::bytes_of(&params));
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sh projection"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("sh projection"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&projector.pipeline);
            pass.set_bind_group(0, &job.groups[((job.bounce + 1) % 2) as usize], &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        // Submitted now: the next probe rewrites the parameters and the faces.
        ctx.queue.submit([encoder.finish()]);
    }

    /// Picks this frame's volumes, uploads their parameters and copies newly bound volumes
    /// into the frame buffer (growing it, and rebinding the lighting group, as needed).
    /// While a bake captures, binds the volume being baked instead.
    pub(super) fn prepare_gi(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        eye: Vec3,
        frustum: &Frustum,
    ) {
        if let Some((_, volume)) = &self.gi.capture {
            let mut uniform = GiUniform::zeroed();
            uniform.count = [1, 1, 0, 0];
            uniform.volumes[0] = *volume;
            ctx.queue
                .write_buffer(&self.gi.uniform, 0, bytemuck::bytes_of(&uniform));
            self.gi.last_count = 1;
            return;
        }
        if frame.irradiance_volumes.is_empty() {
            if self.gi.last_count != 0 {
                ctx.queue.write_buffer(
                    &self.gi.uniform,
                    0,
                    bytemuck::bytes_of(&GiUniform::zeroed()),
                );
                self.gi.last_count = 0;
            }
            return;
        }
        let live: Vec<IrradianceVolumeDesc> = frame
            .irradiance_volumes
            .iter()
            .filter(|v| self.is_irradiance_volume(v.volume) && v.transform.is_finite())
            .filter(|v| v.transform.determinant().abs() > 1e-12)
            .copied()
            .collect();
        let selected = select_volumes(&live, eye, &|b| frustum.intersects_aabb(b));
        let mut uniform = GiUniform::zeroed();
        let mut offset = 0u32;
        let mut wanted = [None; MAX_FRAME_VOLUMES];
        for (slot, index) in selected.into_iter().enumerate() {
            let desc = &live[index];
            let Some(volume) = self
                .gi
                .volumes
                .get(desc.volume.index, desc.volume.generation)
            else {
                continue;
            };
            let clean = |v: f32, fallback: f32, max: f32| {
                if v.is_finite() {
                    v.clamp(0.0, max)
                } else {
                    fallback
                }
            };
            uniform.volumes[slot] = gpu_volume(
                desc.transform,
                volume.counts,
                offset,
                clean(desc.intensity, 1.0, MAX_HALF),
                clean(desc.blend_distance, 0.0, 1e4),
                clean(desc.normal_bias, 0.0, 1e3),
            );
            wanted[slot] = Some((desc.volume, offset));
            offset += volume.probe_count();
            uniform.count[0] = slot as u32 + 1;
        }
        ctx.queue
            .write_buffer(&self.gi.uniform, 0, bytemuck::bytes_of(&uniform));
        self.gi.last_count = uniform.count[0];
        if uniform.count[0] == 0 {
            return;
        }
        if self
            .gi
            .probes
            .ensure(&ctx.device, u64::from(offset) * PROBE_BYTES)
        {
            self.gi.slots = [None; MAX_FRAME_VOLUMES];
            self.lighting_group = None;
        }
        let mut encoder = None;
        for (slot, want) in wanted.iter().enumerate() {
            let Some((handle, first)) = *want else {
                continue;
            };
            if self.gi.slots[slot] == Some((handle, first)) {
                continue;
            }
            let Some(volume) = self.gi.volumes.get(handle.index, handle.generation) else {
                continue;
            };
            let encoder = encoder.get_or_insert_with(|| {
                ctx.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("irradiance volume update"),
                    })
            });
            encoder.copy_buffer_to_buffer(
                &volume.buffer,
                0,
                &self.gi.probes.buffer,
                u64::from(first) * PROBE_BYTES,
                volume.buffer.size(),
            );
            self.gi.slots[slot] = Some((handle, first));
        }
        // Submitted now: queue order puts the copies before the frame that reads them.
        if let Some(encoder) = encoder {
            ctx.queue.submit([encoder.finish()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_words_round_trip() {
        let probes = vec![
            ProbeSh {
                coefficients: [
                    Vec3::new(1.0, 2.0, 3.0),
                    Vec3::new(0.1, 0.2, 0.3),
                    Vec3::new(-0.1, -0.2, -0.3),
                    Vec3::new(0.5, 0.5, 0.5),
                ],
                validity: 0.25,
            },
            ProbeSh::uniform(Vec3::splat(4.0)),
        ];
        let words = probe_words(&probes);
        assert_eq!(words.len(), 32);
        assert_eq!(probes_from_words(&words, 2), probes);
    }

    #[test]
    fn readback_is_sanitized() {
        let mut words = vec![0.0f32; 16];
        words[0] = f32::NAN;
        words[1] = f32::INFINITY;
        words[2] = 1e9;
        words[3] = 7.0;
        let probes = probes_from_words(&words, 1);
        assert_eq!(probes[0].coefficients[0], Vec3::new(0.0, 0.0, MAX_HALF));
        assert_eq!(probes[0].validity, 1.0);
        // Missing words read as zero instead of panicking.
        assert_eq!(probes_from_words(&words, 3).len(), 3);
    }

    #[test]
    fn bake_settings_are_checked_and_clamped() {
        let ok = IrradianceBakeSettings {
            bounces: 99,
            resolution: 1,
            ..IrradianceBakeSettings::default()
        };
        assert_eq!(
            sanitize_bake(&ok).unwrap(),
            (MAX_BAKE_BOUNCES, BAKE_RESOLUTION_RANGE.0)
        );
        let flat = IrradianceBakeSettings {
            transform: Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0)),
            ..IrradianceBakeSettings::default()
        };
        assert!(sanitize_bake(&flat).is_err());
        let nan = IrradianceBakeSettings {
            transform: Mat4::from_translation(Vec3::NAN),
            ..IrradianceBakeSettings::default()
        };
        assert!(sanitize_bake(&nan).is_err());
        let empty = IrradianceBakeSettings {
            counts: [0, 1, 1],
            ..IrradianceBakeSettings::default()
        };
        assert!(sanitize_bake(&empty).is_err());
    }

    #[test]
    fn normal_bias_follows_the_probe_spacing() {
        let t = Mat4::from_scale(Vec3::new(4.0, 2.0, 8.0));
        // Spacings 2, 2, 4 (half extents 4, 2, 8 over 4, 2, 4 probes).
        assert!((bake_normal_bias(&t, [4, 2, 4]) - 0.5).abs() < 1e-6);
    }
}
