//! Reflection probes: capture into prefiltered cubemaps and per-frame selection.
//!
//! A capture renders the scene six times (one 90° view per cube face) with the regular
//! frame graph into the layers of a small HDR texture array, with the tonemap pass switched
//! to a raw-radiance pass-through. A compute pass remaps the faces into a cubemap, which
//! goes through the sky's filtering (environment mips, irradiance convolution, GGX
//! prefiltering), so the shader treats probes and sky alike. Everything stays on the GPU:
//! nothing is read back and nothing is waited for, so a capture costs the CPU about six
//! frame encodings and the GPU six small frames plus the filtering. Only the filtered maps
//! are kept; the faces and the source cube are freed once the GPU is done with them.
//!
//! The capture runs on the renderer's own pipelines; the size-dependent targets of the
//! regular view are set aside during the capture and restored afterwards, so capturing does
//! not disturb the next frame. Probes are captured without other probes (one bounce) and
//! without particles, debug lines, bloom, eye adaptation or depth of field.
//!
//! The six faces of a capture are one *capture session* ([`Renderer::begin_capture`]):
//! they prepare the frame's draws once, share omnidirectional sun cascades and the local
//! lights chosen around the capture point (`shadow.rs`), so the shadow maps are rendered
//! by the first face and kept by the other five.
//!
//! Captures render with storage of their own (`ViewStorage`: prepared draws, their GPU
//! buffers, shadow maps and shadow caches, swapped in by `begin_capture`), at most
//! 1024² cascades and a 2048² local-light atlas. So a capture leaves the main view's
//! prepared draws and shadows alone, and the next capture (another face of a refresh in a
//! later frame, another probe) prepares only the draws the frame's [`crate::DrawChanges`]
//! report changed and keeps the shadow depth whose light and casters did not change.
//!
//! A probe can also be refreshed a few faces at a time
//! ([`Renderer::refresh_reflection_probe`]): the faces of a cycle render into a texture kept
//! per probe, possibly over several frames, and when the sixth face is done the cubemaps are
//! refiltered and replace the probe's, which keeps showing its previous capture until then.
//! That is how probes that follow their surroundings spread a capture over frames (one face
//! per frame costs about a sixth of a capture), the scheduling is the caller's.
//!
//! Every probe keeps its own cubemaps, but the shader samples the probes of a frame (up to
//! [`RenderSettings::max_reflection_probes`], four by default) from two cube arrays, the
//! probe atlas: separate cubemaps would need more sampled textures than the WebGPU
//! per-stage limit leaves. A probe is copied into its atlas slot when it becomes bound, so
//! a steady view copies nothing. The atlas is allocated the first time a probe is drawn,
//! with one slot per probe the budget allows; scenes without probes only hold a
//! placeholder.

use bytemuck::Zeroable;
use glam::Vec3;

use super::Renderer;
use super::passes::finite_or;
use crate::context::GpuContext;
use crate::effects::{
    MAX_FRAME_PROBES, PROBE_RESOLUTION_RANGE, ProbeHandle, cube_face_basis, select_probes,
};
use crate::error::RenderError;
use crate::frame::{CameraDesc, DebugView, FrameDesc};
use crate::gpu_util::HDR_FORMAT;
use crate::ibl::{
    IRRADIANCE_SIZE, PROBE_PREFILTER_MIPS, PROBE_PREFILTER_SIZE, ProbeMaps, cube_bytes,
};
use crate::math::Frustum;
use crate::settings::RenderSettings;
use crate::uniforms::{GpuProbe, MAX_HALF, ProbesUniform};

/// Near plane of the capture cameras.
const CAPTURE_NEAR: f32 = 0.05;

/// Largest edge of a capture's sun shadow cascades (probe faces are at most 512² and cover
/// 90°, so the main view's 2048² cascades would only cost memory).
pub(super) const CAPTURE_SHADOW_RESOLUTION: u32 = 1024;
/// Largest edge of a capture's local-light shadow atlas.
pub(super) const CAPTURE_ATLAS_RESOLUTION: u32 = 2048;
/// Largest edge of a tile of a capture's local-light shadow atlas.
pub(super) const CAPTURE_TILE_RESOLUTION: u32 = 256;

/// The settings of capture frames: radiance only, so no eye adaptation, bloom, FXAA, depth
/// of field or MSAA, and none of the view-dependent screen effects (reflections and
/// volumetric fog read the regular view's previous frames). Captures keep shadow maps of
/// their own (see `ViewStorage`), sized for their small faces: cascades of at most
/// [`CAPTURE_SHADOW_RESOLUTION`]² and a local-light atlas of at most
/// [`CAPTURE_ATLAS_RESOLUTION`]² with tiles of at most [`CAPTURE_TILE_RESOLUTION`]².
pub(super) fn capture_settings(base: &RenderSettings) -> RenderSettings {
    let mut settings = base.clone();
    let shadows = &mut settings.shadows;
    shadows.resolution = shadows.resolution.min(CAPTURE_SHADOW_RESOLUTION);
    shadows.local_atlas_resolution = shadows.local_atlas_resolution.min(CAPTURE_ATLAS_RESOLUTION);
    shadows.local_tile_resolution = shadows.local_tile_resolution.min(CAPTURE_TILE_RESOLUTION);
    settings.auto_exposure.enabled = false;
    settings.bloom.enabled = false;
    settings.fxaa = false;
    settings.msaa_samples = 1;
    settings.depth_of_field.enabled = false;
    settings.ssr.enabled = false;
    settings.volumetric_fog.enabled = false;
    settings
}

/// A six-layer HDR texture the capture faces render into.
pub(super) fn capture_faces_texture(
    device: &wgpu::Device,
    label: &str,
    size: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            // Six faces, sampled as a 2D array (see `gpu_util::array_layers`).
            depth_or_array_layers: crate::gpu_util::array_layers(6, true),
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HDR_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

/// A time-sliced recapture of a probe (see [`Renderer::refresh_reflection_probe`]).
#[derive(Debug)]
pub(crate) struct ProbeRefresh {
    /// The cycle's faces (kept between cycles, so a probe refreshed all the time allocates
    /// it once).
    faces: wgpu::Texture,
    /// Where the cycle captures from.
    position: Vec3,
    /// Faces of the cycle rendered so far (0..6).
    done: u32,
}

/// What one [`Renderer::refresh_reflection_probe`] call did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProbeRefreshStep {
    /// Cube faces rendered by the call.
    pub faces: u32,
    /// Whether the call rendered the last face of a cycle and replaced the probe's
    /// cubemaps.
    pub completed: bool,
}

/// One probe's part of a [`Renderer::refresh_reflection_probes`] call: what one
/// [`Renderer::refresh_reflection_probe`] call would take.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProbeRefreshRequest {
    /// The probe to refresh.
    pub probe: ProbeHandle,
    /// Where its faces are rendered from.
    pub position: Vec3,
    /// Its capture resolution.
    pub resolution: u32,
    /// Faces to render (1–6, at most to the end of the cycle).
    pub faces: u32,
}

/// The cube face size of a capture asked for at `resolution`.
fn capture_size(resolution: u32) -> u32 {
    resolution
        .clamp(PROBE_RESOLUTION_RANGE.0, PROBE_RESOLUTION_RANGE.1)
        .next_power_of_two()
        .min(PROBE_RESOLUTION_RANGE.1)
}

/// The cube arrays the shader reads probes from: slot `i` is layers `6i..6i + 6`.
#[derive(Debug)]
pub(super) struct ProbeAtlas {
    specular: wgpu::Texture,
    irradiance: wgpu::Texture,
    pub(super) specular_view: wgpu::TextureView,
    pub(super) irradiance_view: wgpu::TextureView,
    /// The probe copied into each slot (one slot per probe a frame may shade, see
    /// [`RenderSettings::max_reflection_probes`]; none for the placeholder).
    slots: Vec<Option<ProbeHandle>>,
}

impl ProbeAtlas {
    /// A minimal atlas to bind while no probe is drawn (never sampled: the probe count is 0).
    pub(super) fn placeholder(device: &wgpu::Device) -> Self {
        Self::create(device, (1, 1), (1, 1), 0)
    }

    /// An atlas of `slots` probes (at least one).
    fn allocate(device: &wgpu::Device, slots: usize) -> Self {
        Self::create(
            device,
            (PROBE_PREFILTER_SIZE, PROBE_PREFILTER_MIPS),
            (IRRADIANCE_SIZE, 1),
            slots.max(1),
        )
    }

    fn allocated(&self) -> bool {
        !self.slots.is_empty()
    }

    fn create(
        device: &wgpu::Device,
        specular: (u32, u32),
        irradiance: (u32, u32),
        slots: usize,
    ) -> Self {
        // At least two cubes, not one: wgpu's OpenGL backend makes a texture of exactly
        // six square layers a cube map, which a cube-array binding cannot read (and
        // sampling it that way also broke the sky lighting there).
        let layers = 6 * slots.max(2) as u32;
        let texture = |label: &str, (size, mips): (u32, u32)| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size,
                    height: size,
                    depth_or_array_layers: layers,
                },
                mip_level_count: mips,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let view = |texture: &wgpu::Texture| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("probe atlas view"),
                dimension: Some(wgpu::TextureViewDimension::CubeArray),
                array_layer_count: Some(layers),
                ..Default::default()
            })
        };
        let specular = texture("probe atlas (prefiltered)", specular);
        let irradiance = texture("probe atlas (irradiance)", irradiance);
        Self {
            specular_view: view(&specular),
            irradiance_view: view(&irradiance),
            specular,
            irradiance,
            slots: vec![None; slots],
        }
    }

    /// GPU memory of the atlas in bytes (0 for the placeholder).
    fn gpu_bytes(&self) -> u64 {
        if !self.allocated() {
            return 0;
        }
        let layers = u64::from(self.specular.depth_or_array_layers() / 6);
        (cube_bytes(PROBE_PREFILTER_SIZE, PROBE_PREFILTER_MIPS) + cube_bytes(IRRADIANCE_SIZE, 1))
            * layers
    }

    /// Records copies of `env`'s cubemaps into `slot`.
    fn copy_into(&mut self, encoder: &mut wgpu::CommandEncoder, slot: usize, env: &ProbeMaps) {
        let layer = 6 * slot as u32;
        let copy = |encoder: &mut wgpu::CommandEncoder,
                    source: &wgpu::Texture,
                    target: &wgpu::Texture,
                    mips: u32| {
            for mip in 0..mips.min(source.mip_level_count()) {
                let size = (target.width() >> mip).max(1);
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: source,
                        mip_level: mip,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: target,
                        mip_level: mip,
                        origin: wgpu::Origin3d {
                            x: 0,
                            y: 0,
                            z: layer,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::Extent3d {
                        width: size,
                        height: size,
                        depth_or_array_layers: 6,
                    },
                );
            }
        };
        copy(
            encoder,
            &env.prefiltered_texture,
            &self.specular,
            PROBE_PREFILTER_MIPS,
        );
        copy(encoder, &env.irradiance_texture, &self.irradiance, 1);
    }
}

impl Renderer {
    /// Captures a reflection probe at `position`: renders `frame`'s draws and lights in all
    /// six directions into `resolution`² cube faces (clamped to
    /// [`PROBE_RESOLUTION_RANGE`], rounded to a power of two) and prefilters them like the
    /// sky. The frame's camera, debug view, particles, lines and probes are ignored; its
    /// draws are used as given (the caller's culling and level-of-detail choices apply).
    ///
    /// The work is submitted to the GPU and not waited for, but it is still about six
    /// frames of rendering: capture on load and on change, not every frame.
    pub fn capture_reflection_probe(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        position: Vec3,
        resolution: u32,
    ) -> Result<ProbeHandle, RenderError> {
        self.before_queue_writes();
        let environment = self.capture_environment(ctx, frame, position, resolution)?;
        let (index, generation) = self.probe_envs.insert(environment);
        Ok(ProbeHandle { index, generation })
    }

    /// Re-renders up to `faces` (1–6) cube faces of `probe` from `position`, continuing the
    /// cycle where the last call stopped. When a call renders the sixth face of a cycle,
    /// the faces are prefiltered and replace the probe's cubemaps (the probe keeps showing
    /// its previous capture until then) and the next call starts a new cycle. A different
    /// `position` or capture size restarts the cycle. `frame` is used like in
    /// [`Self::capture_reflection_probe`]; faces of one cycle rendered by different calls
    /// see the scene at different times.
    ///
    /// A face costs about a sixth of a capture (the shadow maps it needs are rendered once
    /// per call), the filtering when a cycle completes about as much as a face at 128².
    /// Several probes refreshed from one frame should go through
    /// [`Self::refresh_reflection_probes`], which prepares the frame once for all of them.
    pub fn refresh_reflection_probe(
        &mut self,
        ctx: &GpuContext,
        probe: ProbeHandle,
        frame: &FrameDesc<'_>,
        position: Vec3,
        resolution: u32,
        faces: u32,
    ) -> Result<ProbeRefreshStep, RenderError> {
        let request = ProbeRefreshRequest {
            probe,
            position,
            resolution,
            faces,
        };
        self.refresh_reflection_probes(ctx, frame, &[request])
            .pop()
            .unwrap_or(Err(RenderError::InvalidInput("no refresh".into())))
    }

    /// Refreshes several probes from one frame, in order, as one capture: the frame's
    /// draws are prepared and its shadow casters checked once for every face of every
    /// probe (a face then only culls, records and submits its view), where separate
    /// [`Self::refresh_reflection_probe`] calls would prepare the frame's volatile
    /// (skinned, custom-shaded) draws and check its shadow tiles again per call. Each
    /// request does what one such call would, and a probe may appear more than once (its
    /// cycle continues). Returns one result per request.
    pub fn refresh_reflection_probes(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        requests: &[ProbeRefreshRequest],
    ) -> Vec<Result<ProbeRefreshStep, RenderError>> {
        let check = |r: &ProbeRefreshRequest| {
            if !self.is_reflection_probe(r.probe) {
                Err(RenderError::InvalidInput(
                    "refresh of a reflection probe that does not exist".into(),
                ))
            } else if !r.position.is_finite() {
                Err(RenderError::InvalidInput(
                    "reflection probe position is not finite".into(),
                ))
            } else {
                Ok(())
            }
        };
        let checked: Vec<Result<(), RenderError>> = requests.iter().map(check).collect();
        if checked.iter().all(Result::is_err) {
            return checked
                .into_iter()
                .map(|c| c.map(|()| ProbeRefreshStep::default()))
                .collect();
        }
        self.before_queue_writes();
        let settings = capture_settings(frame.settings);
        let saved = self.begin_capture(ctx, super::CaptureKind::Probes);
        let mut results = Vec::with_capacity(requests.len());
        for (request, checked) in requests.iter().zip(checked) {
            if let Err(e) = checked {
                results.push(Err(e));
                continue;
            }
            results.push(Ok(self.refresh_probe_faces(ctx, frame, &settings, request)));
        }
        self.end_capture(saved);
        results
    }

    /// The faces a refresh of `probe` from `position` at `resolution` would continue after
    /// (0 when it would start a new cycle; see [`Self::refresh_reflection_probe`]), so a
    /// host can plan [`Self::refresh_reflection_probes`] within a face budget.
    #[must_use]
    pub fn reflection_probe_faces_done(
        &self,
        probe: ProbeHandle,
        position: Vec3,
        resolution: u32,
    ) -> u32 {
        self.probe_refresh.get(&probe).map_or(0, |r| {
            let same = r.faces.width() == capture_size(resolution)
                && r.position.distance_squared(position) <= 0.0;
            if same { r.done } else { 0 }
        })
    }

    /// One request of [`Self::refresh_reflection_probes`] (inside its capture).
    fn refresh_probe_faces(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        settings: &RenderSettings,
        request: &ProbeRefreshRequest,
    ) -> ProbeRefreshStep {
        let (probe, position) = (request.probe, request.position);
        let size = capture_size(request.resolution);
        // Taken out of the map while its faces render (they borrow the renderer).
        let mut refresh = match self.probe_refresh.remove(&probe) {
            Some(r) if r.faces.width() == size => r,
            _ => ProbeRefresh {
                faces: capture_faces_texture(&ctx.device, "probe refresh faces", size),
                position,
                done: 0,
            },
        };
        if refresh.position.distance_squared(position) > 0.0 {
            refresh.position = position;
            refresh.done = 0;
        }
        let count = request.faces.clamp(1, 6).min(6 - refresh.done);
        for _ in 0..count {
            let face = refresh.done as usize;
            self.capture_face(ctx, frame, settings, position, face, &refresh.faces);
            refresh.done += 1;
        }
        self.probe_faces_rendered += u64::from(count);
        let completed = refresh.done == 6;
        if completed {
            // Submitted before any later face of this probe is rendered into `faces`.
            let maps = self
                .ibl
                .generate_probe(&ctx.device, &ctx.queue, &refresh.faces, size);
            if let Some(env) = self.probe_envs.get_index_mut(probe.index) {
                *env = maps;
            }
            // Copied into the atlas again when next drawn.
            for slot in &mut self.probe_atlas.slots {
                if *slot == Some(probe) {
                    *slot = None;
                }
            }
            refresh.done = 0;
        }
        self.probe_refresh.insert(probe, refresh);
        ProbeRefreshStep {
            faces: count,
            completed,
        }
    }

    /// Cube faces rendered by [`Self::refresh_reflection_probe`] since the renderer was
    /// created.
    #[must_use]
    pub fn probe_faces_rendered(&self) -> u64 {
        self.probe_faces_rendered
    }

    /// Draws prepared (packed, bounded and given sort keys; see [`crate::DrawChanges`])
    /// since the renderer was created, by regular frames, probe captures and bakes alike.
    /// Draws reused from an earlier frame of the same view are not counted: this shows
    /// what the reuse saves.
    #[must_use]
    pub fn draws_prepared(&self) -> u64 {
        self.draws_prepared
    }

    /// Draws culled against a view (and sorted into its lists and shadow casters) since
    /// the renderer was created, by regular frames, probe captures and bakes alike. A
    /// still view over unchanged draws culls none; over a few changed draws it culls only
    /// those (see [`crate::DrawChanges`]): this shows what keeping the lists saves.
    #[must_use]
    pub fn draws_culled(&self) -> u64 {
        self.draws_culled
    }

    /// Frees a captured probe. Returns `false` if the handle was already invalid.
    pub fn destroy_reflection_probe(&mut self, probe: ProbeHandle) -> bool {
        self.probe_refresh.remove(&probe);
        let removed = self
            .probe_envs
            .remove(probe.index, probe.generation)
            .is_some();
        // A new probe may reuse the slot of the pool: forget the copy.
        for slot in &mut self.probe_atlas.slots {
            if *slot == Some(probe) {
                *slot = None;
            }
        }
        removed
    }

    /// Number of live reflection probes.
    #[must_use]
    pub fn reflection_probe_count(&self) -> usize {
        self.probe_envs.len()
    }

    /// GPU memory held for reflection probes in bytes: every capture's filtered cubemaps
    /// (the same for every capture resolution) plus the probe atlas while it is allocated.
    #[must_use]
    pub fn reflection_probe_memory(&self) -> u64 {
        self.probe_envs
            .iter()
            .map(ProbeMaps::gpu_bytes)
            .sum::<u64>()
            + self.probe_atlas.gpu_bytes()
    }

    /// Whether `probe` refers to a live capture.
    #[must_use]
    pub fn is_reflection_probe(&self, probe: ProbeHandle) -> bool {
        self.probe_envs.get(probe.index, probe.generation).is_some()
    }

    fn capture_environment(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        position: Vec3,
        resolution: u32,
    ) -> Result<ProbeMaps, RenderError> {
        if !position.is_finite() {
            return Err(RenderError::InvalidInput(
                "reflection probe position is not finite".into(),
            ));
        }
        let size = capture_size(resolution);
        let settings = capture_settings(frame.settings);
        let faces = capture_faces_texture(&ctx.device, "probe capture faces", size);
        // Set the regular view's targets aside; capture-sized ones are created on demand.
        let saved = self.begin_capture(ctx, super::CaptureKind::Probes);
        for face in 0..6 {
            self.capture_face(ctx, frame, &settings, position, face, &faces);
        }
        self.end_capture(saved);
        Ok(self
            .ibl
            .generate_probe(&ctx.device, &ctx.queue, &faces, size))
    }

    /// Enters capture mode: the regular view's size-dependent targets are set aside (and
    /// returned, to hand to [`Self::end_capture`]), the capture storage of `kind` is
    /// swapped in (see `ViewStorage`) and every frame encoded until then outputs raw
    /// radiance.
    pub(super) fn begin_capture(
        &mut self,
        ctx: &GpuContext,
        kind: super::CaptureKind,
    ) -> Option<crate::targets::Targets> {
        if self.unrecorded_plan {
            // The main view's last prepared frame will not be recorded (the capture
            // rewrites the shared uniforms, so `record` refuses it): the shadow depth it
            // planned was never drawn.
            self.shadow_cache.clear();
            self.cascade_cache = [None; crate::shadow::MAX_CASCADES];
        }
        if kind == super::CaptureKind::Irradiance && self.gi_storage.is_none() {
            self.gi_storage = Some(Box::new(super::ViewStorage::new(
                &ctx.device,
                &self.pipelines,
                &self.view_buffer,
            )));
        }
        self.swap_view_storage(kind);
        self.capture_kind = Some(kind);
        let saved = self.targets.take();
        self.capture_session = self.capture_session.wrapping_add(1);
        self.lighting_group = None;
        self.tonemap_group = None;
        self.tonemap_dof_group = None;
        self.capturing = true;
        saved
    }

    /// Leaves capture mode and restores the regular view's targets and storage.
    pub(super) fn end_capture(&mut self, saved: Option<crate::targets::Targets>) {
        self.capturing = false;
        if let Some(kind) = self.capture_kind.take() {
            self.swap_view_storage(kind);
        }
        self.targets = saved;
        self.lighting_group = None;
        self.tonemap_group = None;
        self.tonemap_dof_group = None;
    }

    /// Exchanges the main view's draws and shadows with the capture storage of `kind` (see
    /// `ViewStorage`): called on entering and leaving capture mode.
    fn swap_view_storage(&mut self, kind: super::CaptureKind) {
        let slot = match kind {
            super::CaptureKind::Probes => &mut self.capture_storage,
            super::CaptureKind::Irradiance => &mut self.gi_storage,
        };
        // Always there: created with the renderer or by `begin_capture`.
        let Some(mut other) = slot.take() else {
            return;
        };
        std::mem::swap(&mut self.scratch, &mut other.scratch);
        std::mem::swap(&mut self.draw_buffer, &mut other.draw_buffer);
        std::mem::swap(&mut self.instance_buffer, &mut other.instance_buffer);
        std::mem::swap(&mut self.joint_buffer, &mut other.joint_buffer);
        std::mem::swap(
            &mut self.morph_weight_buffer,
            &mut other.morph_weight_buffer,
        );
        std::mem::swap(&mut self.view_group, &mut other.view_group);
        std::mem::swap(&mut self.shadow_map, &mut other.shadow_map);
        std::mem::swap(&mut self.shadow_atlas, &mut other.shadow_atlas);
        std::mem::swap(&mut self.shadow_cache, &mut other.shadow_cache);
        std::mem::swap(&mut self.cascade_cache, &mut other.cascade_cache);
        std::mem::swap(&mut self.shadow_session, &mut other.shadow_session);
        let slot = match kind {
            super::CaptureKind::Probes => &mut self.capture_storage,
            super::CaptureKind::Irradiance => &mut self.gi_storage,
        };
        *slot = Some(other);
    }

    /// Renders cube face `face` of the view from `position` into layer `face` of `faces`
    /// (between [`Self::begin_capture`] and [`Self::end_capture`]) and submits it.
    pub(super) fn capture_face(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        settings: &RenderSettings,
        position: Vec3,
        face: usize,
        faces: &wgpu::Texture,
    ) {
        let size = faces.width();
        let (_, far, _) = frame.camera.sanitized();
        let (forward, up) = cube_face_basis(face);
        let camera = CameraDesc {
            view: glam::camera::rh::view::look_at_mat4(position, position + forward, up),
            position,
            fov_y_radians: std::f32::consts::FRAC_PI_2,
            near: CAPTURE_NEAR,
            far: far.max(CAPTURE_NEAR * 2.0),
            ortho_half_height: None,
            exposure_compensation: 0.0,
            grading: None,
            depth_of_field: None,
        };
        let face_frame = FrameDesc {
            camera,
            settings,
            debug_lines: &[],
            debug_triangles: &[],
            debug_view: DebugView::Lit,
            delta_time: 0.0,
            particle_batches: &[],
            particles: &[],
            reflection_probes: &[],
            // The frame's irradiance volumes stay: a probe inside a baked room must see
            // its walls lit by the bake, not by the sky (an irradiance bake binds its own
            // volume instead, see `prepare_gi`).
            ..*frame
        };
        let view = faces.create_view(&wgpu::TextureViewDescriptor {
            label: Some("probe capture face"),
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_array_layer: face as u32,
            array_layer_count: Some(1),
            ..Default::default()
        });
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("probe capture face"),
            });
        self.encode_frame(
            ctx,
            &mut encoder,
            &face_frame,
            &view,
            HDR_FORMAT,
            size,
            size,
        );
        // Submitted per face: every face rewrites the same uniform buffers.
        ctx.queue.submit([encoder.finish()]);
    }

    /// Picks this frame's probes, uploads their parameters and copies newly bound probes
    /// into the atlas (allocating it, and rebinding the lighting group, on first use).
    pub(super) fn prepare_probes(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        eye: Vec3,
        frustum: &Frustum,
    ) {
        let mut uniform = ProbesUniform::zeroed();
        let mut bound = [None; MAX_FRAME_PROBES];
        let live: Vec<_> = frame
            .reflection_probes
            .iter()
            .filter(|p| self.is_reflection_probe(p.probe))
            .copied()
            .collect();
        let budget = frame.settings.reflection_probe_budget();
        let selected = select_probes(&live, eye, &|b| frustum.intersects_aabb(b), budget);
        for (slot, index) in selected.into_iter().enumerate() {
            let p = &live[index];
            let Some(env) = self.probe_envs.get(p.probe.index, p.probe.generation) else {
                continue;
            };
            let h = p.half_extents();
            uniform.probes[slot] = GpuProbe {
                world_to_box: p.transform.inverse().to_cols_array_2d(),
                capture_mips: p
                    .capture_position
                    .extend((env.prefiltered_mips.saturating_sub(1)) as f32)
                    .to_array(),
                extents_blend: h
                    .extend(finite_or(p.blend_distance, 0.0).clamp(0.0, 1e4))
                    .to_array(),
                params: [
                    finite_or(p.intensity, 1.0).clamp(0.0, MAX_HALF),
                    if p.box_projection { 1.0 } else { 0.0 },
                    0.0,
                    0.0,
                ],
            };
            bound[slot] = Some(p.probe);
            uniform.count[0] = slot as u32 + 1;
        }
        // Capture positions outside the finite range would poison the shader math.
        for probe in &mut uniform.probes[..uniform.count[0] as usize] {
            if !probe.capture_mips.iter().all(|v| v.is_finite()) {
                probe.params[1] = 0.0;
            }
        }
        ctx.queue
            .write_buffer(&self.probes_buffer, 0, bytemuck::bytes_of(&uniform));
        if uniform.count[0] == 0 {
            // Every probe is gone: give the atlas back (a probe merely out of view keeps
            // it, so looking away and back does not reallocate).
            if self.probe_atlas.allocated() && self.probe_envs.is_empty() {
                self.probe_atlas = ProbeAtlas::placeholder(&ctx.device);
                self.lighting_group = None;
            }
            return;
        }
        // One slot per probe the budget lets a frame shade: a changed budget reallocates
        // (and every probe is copied again).
        if self.probe_atlas.slots.len() != budget {
            self.probe_atlas = ProbeAtlas::allocate(&ctx.device, budget);
            self.lighting_group = None;
        }
        let mut encoder = None;
        for (slot, probe) in bound.iter().enumerate() {
            let Some(probe) = *probe else { continue };
            if self.probe_atlas.slots[slot] == Some(probe) {
                continue;
            }
            let Some(env) = self.probe_envs.get(probe.index, probe.generation) else {
                continue;
            };
            let encoder = encoder.get_or_insert_with(|| {
                ctx.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("probe atlas update"),
                    })
            });
            self.probe_atlas.copy_into(encoder, slot, env);
            self.probe_atlas.slots[slot] = Some(probe);
        }
        // Submitted now: queue order puts the copies before the frame that samples them.
        if let Some(encoder) = encoder {
            ctx.queue.submit([encoder.finish()]);
        }
    }

    /// Whether the frame being encoded is a probe capture (raw radiance output).
    pub(super) fn is_capturing(&self) -> bool {
        self.capturing
    }
}
