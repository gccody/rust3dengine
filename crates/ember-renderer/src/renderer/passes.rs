//! The per-frame render graph: CPU preparation (culling, batching, light selection, shadow
//! budget, uniform uploads) and the encoding of every pass.
//!
//! Pass order: sun cascades and the local-light shadow atlas, depth/normal prepass (MSAA
//! resolve), SSAO with a separable bilateral blur, linear depth and volumetric fog (when
//! screen effects are on), forward PBR + outlines + sky + fog composite + transparents (or
//! the overdraw view), particles (read-only depth), the reflection history, eye
//! adaptation, bloom, depth of field, tonemap/grading (+ FXAA), wireframe overlay and debug
//! lines.
//!
//! The CPU preparation is retained across frames where the host allows it
//! ([`crate::DrawChanges`]): what each draw resolves to apart from the view is kept and
//! only changed draws are prepared and uploaded again, and a still view over unchanged
//! draws keeps its culled lists and batches. A still view over a few changed draws
//! patches them: the changed draws leave the sorted lists (found by binary search from
//! what they were prepared as), are culled again and are merged back in, and each sun
//! cascade's caster list and content hash (an order-independent sum, `CasterSet`) is
//! patched the same way. The casters do not depend on the view: they are patched whenever
//! the prepared draws are kept (a moving camera, a capture face), and each cascade's and
//! local light view's caster list with them (`Scratch::update_caster_list`). A level of
//! 20,000 resting props then costs a fraction of a millisecond to prepare instead of
//! several, even in a frame that spawns or hides one.

use std::hash::{Hash, Hasher};
use std::sync::mpsc;

use glam::{Mat3, Mat4, Vec3};

use super::screen_fx::{FxCamera, FxPlan, area_shadow_requests, area_uniform};
use super::stats;
use super::{
    CasterSet, DeformCapacity, DeformCull, Geometry, GpuDeform, GpuMesh, MAX_DRAW_JOINTS,
    MAX_MORPH_WEIGHT, PreparedDraw, Renderer, Scratch, TILE_VIEW_SLOT, ViewBuffers,
};
use crate::color::white_balance_matrix;
use crate::context::GpuContext;
use crate::frame::{AlphaMode, DebugView, DrawItem, FrameDesc, JointMatrix, MaterialParams};
use crate::gpu_util::{DOF_TILE, LDR_FORMAT};
use crate::lights::{
    LocalLightPlan, LocalShadowConfig, ScreenProjection, directional_lights, plan_local_lights,
};
use crate::math::Frustum;
use crate::mesh::Aabb;
use crate::pipelines::{CustomDebug, OutputPipelines};
use crate::shadow::{Cascade, CascadeParams, compute_cascades};
use crate::shadow_cache::FastHasher;
use crate::targets::{DofTargets, Targets};
use crate::uniforms::{
    Batch, BloomUniform, DofUniform, ExposureUniform, FogUniform, GpuDraw, LightsUniform,
    LineVertex, MAX_HALF, MAX_SSAO_SAMPLES, SkyUniform, SortItem, SsaoUniform, TonemapUniform,
    UvTransformUniform, ViewUniform, clamp_radiance, merge_batches, sort_items,
};

/// The vertex and index buffers bound in a pass: a pool page or one mesh's own, and
/// whether the vertex buffer is the slim stream ([`crate::mesh::SlimVertex`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bound {
    Page(u32, bool),
    Mesh(u32, bool),
}

/// Deformed draws from which their culling data is computed on rayon's thread pool.
const PARALLEL_CULL_MIN: usize = 256;

/// A still view patches its culled lists while at most one in this many draws was
/// prepared again; past that it culls every draw (as cheap, and simpler).
const PATCH_MAX_FRACTION: usize = 4;

/// What the view half of [`Renderer::collect_draws`] depends on besides the prepared draws.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ViewKey {
    view: Mat4,
    proj: Mat4,
    position: Vec3,
    debug_view: DebugView,
    collect_casters: bool,
    /// Number of draws: a list that lost its last draws prepares none again, yet the
    /// culled lists must lose them too.
    draws: usize,
}

impl ViewKey {
    /// Same camera and passes, whatever the number of draws: the culled lists of one can
    /// be patched into the other's.
    fn same_view(&self, other: &Self) -> bool {
        self.view == other.view
            && self.proj == other.proj
            && self.position == other.position
            && self.debug_view == other.debug_view
            && self.collect_casters == other.collect_casters
    }

    fn new(view: &FrameCamera, debug_view: DebugView, collect_casters: bool, draws: usize) -> Self {
        Self {
            view: view.view,
            proj: view.proj,
            position: view.position,
            debug_view,
            collect_casters,
            draws,
        }
    }
}

/// One draw for [`Renderer::prepare_draw`] to prepare.
#[derive(Clone, Copy)]
struct DrawRequest {
    /// Its index in [`FrameDesc::draws`].
    index: u32,
    /// Its deformed bounds and palette (deformed draws with a valid palette).
    culled: Option<DeformCull>,
    capacity: DeformCapacity,
    samples: u32,
}

/// Tonemapper id of the raw-radiance pass-through used by reflection probe captures.
const CAPTURE_TONEMAPPER: f32 = 3.0;

/// Largest number of indices read back at once to build a wireframe edge list.
const MAX_WIRE_INDICES: u32 = 1 << 26;

impl Renderer {
    /// Prepares and records one frame into `encoder`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn encode_frame(
        &mut self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        frame: &FrameDesc<'_>,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) {
        let plan = self.plan_frame(ctx, frame, format, width, height);
        self.record_plan(ctx, encoder, &plan, target);
    }

    /// The CPU half of a frame and its uploads ([`super::Renderer::prepare`]).
    pub(super) fn plan_frame(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) -> FramePlan {
        let device = &ctx.device;
        if std::mem::take(&mut self.unrecorded_plan) {
            // The last prepared frame was never recorded: the shadow tiles and cascades
            // it planned were remembered as rendered but never drawn.
            self.shadow_cache.clear();
            self.cascade_cache = [None; crate::shadow::MAX_CASCADES];
        }
        let shadow_settings = &frame.settings.shadows;
        let samples = self.supported_samples(ctx, frame.settings.msaa_sample_count());
        self.ensure_targets(device, width, height, samples);
        self.ensure_shadow_map(
            device,
            shadow_settings.clamped_resolution(),
            shadow_settings.cascade_count(),
        );
        let prepare = std::time::Instant::now();
        if !self.capturing {
            self.cpu_timings.clear();
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        let plan = self.prepare_frame(ctx, frame, format, (width, height), samples, &mut scratch);
        self.scratch = scratch;
        self.ensure_lighting_groups(device);
        if !self.capturing {
            self.cpu_timings.push(super::CpuTiming {
                name: "renderer: prepare",
                start: prepare,
                duration: prepare.elapsed(),
            });
        }
        self.unrecorded_plan = true;
        plan
    }

    /// Records a planned frame into `encoder` ([`super::Renderer::record`]).
    pub(super) fn record_plan(
        &mut self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        target: &wgpu::TextureView,
    ) {
        self.unrecorded_plan = false;
        let encode = std::time::Instant::now();
        // Statistics (probe captures are not the user's frame).
        if !self.capturing {
            self.sync_gpu_timer(ctx);
        }
        let timed = !self.capturing
            && self.gpu_timer.as_mut().is_some_and(|t| {
                t.collect(ctx);
                t.begin(encoder)
            });
        if !self.capturing {
            self.draw_counter.reset();
        }
        let scratch = std::mem::take(&mut self.scratch);
        self.encode_passes(encoder, plan, &scratch, target);
        self.scratch = scratch;
        if !self.capturing {
            self.meter.collect(ctx, false);
            // With auto exposure the adapted exposure is read back too (272 bytes a frame):
            // particles' exposure weight and the settling check follow it.
            if plan.meter && (self.exposure_metering || plan.auto_exposure) {
                self.meter.encode(
                    encoder,
                    &self.exposure_state_buffer,
                    plan.auto_exposure,
                    plan.exposure_stops,
                );
            }
        }
        if timed && let Some(t) = &mut self.gpu_timer {
            t.end(encoder);
        }
        if !self.capturing {
            self.last_counts = self.draw_counter.get();
            self.cpu_timings.push(super::CpuTiming {
                name: "renderer: encode",
                start: encode,
                duration: encode.elapsed(),
            });
        }
        self.frame_index = self.frame_index.wrapping_add(1);
    }

    /// CPU side of a frame: culling, batching, light selection, cascade and atlas fitting
    /// and all buffer uploads.
    fn prepare_frame(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        samples: u32,
        scratch: &mut Scratch,
    ) -> FramePlan {
        let device = &ctx.device;
        let settings = frame.settings;
        let shadow_settings = &settings.shadows;
        let debug = frame.debug_view;
        let output = self.pipelines.output(device, format);
        // FXAA reads an sRGB-encoded intermediate written by the LDR tonemap variant.
        let ldr_output = (settings.fxaa && !debug.is_data_view())
            .then(|| self.pipelines.output(device, LDR_FORMAT));

        let view = FrameCamera::new(&frame.camera, size.0, size.1);
        let sun = frame
            .sun
            .filter(|s| s.direction.is_finite() && s.direction.length_squared() > 1e-12);
        let sun_dir = sun.map(|s| s.direction.normalize());
        let sun_shadows = sun.is_some_and(|s| s.cast_shadows) && shadow_settings.enabled;

        let max_dimension = device.limits().max_texture_dimension_2d;
        let local_config = (shadow_settings.local_shadows
            && shadow_settings.local_shadow_budget() > 0)
            .then(|| {
                let (atlas, tile) = shadow_settings.local_atlas_layout(max_dimension);
                LocalShadowConfig {
                    budget: shadow_settings.local_shadow_budget(),
                    atlas,
                    tile,
                    pcf_radius: finite_or(shadow_settings.pcf_radius, 1.5).clamp(0.0, 16.0),
                    depth_bias: finite_or(shadow_settings.depth_bias, 1.0).clamp(0.0, 64.0),
                    normal_bias: finite_or(shadow_settings.normal_bias, 1.5).clamp(0.0, 64.0),
                    screen: ScreenProjection {
                        position: view.position,
                        height: view.height as f32,
                        scale_y: finite_or(view.proj.y_axis.y.abs(), 1.0),
                        orthographic: view.ortho_half_height.is_some(),
                    },
                }
            });
        if let Some(cfg) = &local_config {
            self.shadow_cache.set_layout((cfg.atlas, cfg.tile));
        }
        // A capture's six faces share their shadows: lights are chosen around the capture
        // point instead of in the face's frustum, so every face picks the same lights and
        // keeps the tiles the first face rendered.
        let light_frustum = if self.capturing {
            omni_frustum(view.position, view.far)
        } else {
            view.frustum
        };
        // Area lights are chosen first: the shadowed ones compete for the local shadow
        // atlas, and their uniform carries their first tile.
        let (mut area, area_sources) = area_uniform(frame.area_lights, view.position, &|c, r| {
            light_frustum.intersects_sphere(c, r)
        });
        let area_shadows = area_shadow_requests(frame.area_lights, &area, &area_sources);
        let local = plan_local_lights(
            frame.point_lights,
            frame.spot_lights,
            &area_shadows,
            &light_frustum,
            view.position,
            local_config.as_ref(),
            &self.shadow_cache.previous(),
        );
        for &(slot, first) in &local.area_tiles {
            area.lights[slot].radiance[3] = first as f32;
        }
        let collect_casters = sun_shadows || !local.views.is_empty();

        let block = self.wait_for_shaders || self.capturing;
        self.prepare_custom_shaders(device, frame, samples, block);
        // Nothing up to the uploads below may write to the queue: with a queue gate the
        // previous frame may still be waiting for submission (`Renderer::set_queue_gate`).
        let collect = std::time::Instant::now();
        let (main_batches, transparent_batches, outline_batches) =
            self.collect_draws(device, frame, &view, collect_casters, samples, scratch);
        let (flood_batches, flood_step) = if frame.debug_view.is_data_view()
            || frame.debug_view == DebugView::Overdraw
            || self.capturing
        {
            (Vec::new(), 0)
        } else {
            self.flood_outline_batches(&main_batches, &transparent_batches, scratch)
        };
        if !flood_batches.is_empty() {
            self.outline_flood
                .get_or_insert_with(|| super::outline_flood::FloodOutlines::new(device))
                .ensure(device, size, samples);
        }
        self.cpu_phase("prepare: collect draws", collect);
        let shadow_start = std::time::Instant::now();
        self.pipelines.ensure_mesh(device, false, samples);
        if scratch.any_deformed {
            self.pipelines.ensure_mesh(device, true, samples);
        }
        if self.gi.surface_cull.is_some() {
            for batch in &main_batches {
                self.pipelines
                    .ensure_surface(device, batch.shader, batch.deformed);
            }
        }
        match debug {
            DebugView::Overdraw => {
                self.pipelines.ensure_overdraw(device, false, samples);
                if scratch.any_deformed {
                    self.pipelines.ensure_overdraw(device, true, samples);
                }
                self.prepare_custom_debug(
                    device,
                    CustomDebug::Overdraw { samples },
                    main_batches.iter().chain(&transparent_batches),
                );
            }
            DebugView::Wireframe => {
                self.pipelines.ensure_wire(device, format, false);
                if scratch.any_deformed {
                    self.pipelines.ensure_wire(device, format, true);
                }
                self.prepare_custom_debug(
                    device,
                    CustomDebug::Wire { format },
                    main_batches.iter().chain(&transparent_batches),
                );
                self.before_queue_writes();
                self.prepare_wireframes(ctx, &scratch.drawn_meshes);
            }
            _ => {}
        }

        // Shadow work of a capture is checked once per capture session: its faces share
        // one prepared draw list, the omnidirectional cascades and the light selection.
        let trusted = self.capturing && self.shadow_session == Some(self.capture_session);
        let mut cascades = Vec::new();
        let mut cascade_batches = Vec::new();
        if let (true, Some(dir)) = (sun_shadows, sun_dir) {
            // The least deep corner of each box along the light: per axis, the minimum
            // where the direction is positive, else the maximum.
            let positive = dir.cmpge(Vec3::ZERO);
            let caster_min_depth = scratch
                .casters
                .iter()
                .map(|(_, aabb, _)| Vec3::select(positive, aabb.min, aabb.max).dot(dir))
                .reduce(f32::min);
            cascades = compute_cascades(&CascadeParams {
                view: view.view,
                fov_y: view.fov,
                aspect: view.aspect,
                near: view.near,
                shadow_far: view
                    .far
                    .min(finite_or(shadow_settings.max_distance, 100.0).max(view.near * 2.0)),
                light_dir: dir,
                count: shadow_settings.cascade_count(),
                resolution: self.shadow_map.resolution,
                split_lambda: shadow_settings.split_lambda,
                caster_min_depth,
                ortho_half_height: view.ortho_half_height,
                omni: self.capturing,
                omni_reach: self.gi.shadow_reach,
            });
            // Each cascade's casters in batch order and their content hash: kept while the
            // casters and the cascade do not change, patched with the casters that changed
            // when only those did (`Scratch::update_caster_list`).
            let mut lists = std::mem::take(&mut scratch.cascade_lists);
            let mut hashes = std::mem::take(&mut scratch.cascade_hashes);
            let mut gens = std::mem::take(&mut scratch.cascade_gens);
            let mut keys = std::mem::take(&mut scratch.cascade_keys);
            lists.resize_with(cascades.len(), Vec::new);
            hashes.resize(cascades.len(), CasterSet::default());
            gens.resize(cascades.len(), None);
            keys.resize(cascades.len(), Mat4::NAN);
            for (i, cascade) in cascades.iter().enumerate() {
                // An earlier face of this capture checked the casters of this projection
                // (the faces share one prepared draw list): its depth stands.
                if trusted && self.cascade_cache[i].is_some_and(|(vp, _)| vp == cascade.view_proj) {
                    cascade_batches.push(None);
                    continue;
                }
                if keys[i] != cascade.view_proj {
                    keys[i] = cascade.view_proj;
                    gens[i] = None;
                }
                let cf = Frustum::from_view_proj(&cascade.view_proj);
                scratch.update_caster_list(gens[i], &mut lists[i], &mut hashes[i], |aabb| {
                    cf.intersects_aabb(aabb)
                });
                gens[i] = Some(scratch.caster_gen);
                // A cascade rendered from the same projection and casters keeps its depth.
                let key = hashes[i].hash().map(|h| (cascade.view_proj, h));
                let keep = key.is_some() && self.cascade_cache[i] == key;
                self.cascade_cache[i] = key;
                cascade_batches
                    .push((!keep).then(|| merge_batches(&lists[i], &mut scratch.instances)));
            }
            scratch.cascade_lists = lists;
            scratch.cascade_hashes = hashes;
            scratch.cascade_gens = gens;
            scratch.cascade_keys = keys;
        }
        let cascades_rendered = cascade_batches.iter().filter(|b| b.is_some()).count();
        self.shadow_renders.cascades += cascades_rendered as u64;
        if !self.capturing {
            self.last_cascades_rendered = cascades_rendered as u32;
        }
        // The atlas is allocated the first time a tile is needed and then kept (lights that
        // flicker in and out of view must not reallocate it every frame); it is resized when
        // the atlas setting changes, and released when local shadows are switched off.
        let atlas_size = match (&local_config, local.views.is_empty()) {
            (Some(cfg), false) => cfg.atlas,
            (Some(_), true) => self.shadow_atlas.size,
            // Surface captures render no shadows but keep the relight's atlas and its
            // tiles (`gi_relight.rs`).
            (None, _) if self.gi.surface_cull.is_some() => self.shadow_atlas.size,
            (None, _) => 1,
        };
        self.ensure_shadow_atlas(device, atlas_size);
        // Tiles whose light and casters did not change keep their depth (`shadow_cache`).
        // Each light view's casters are kept and patched like a cascade's, so a level's
        // shadowed lights do not test and hash every caster again each frame.
        let mut tile_batches = Vec::with_capacity(local.views.len());
        let mut tiles = std::mem::take(&mut scratch.tile_casters);
        scratch.frames += 1;
        for tile in &local.views {
            if trusted && self.shadow_cache.holds(tile.rect, tile.view_proj) {
                tile_batches.push(None);
                continue;
            }
            let mut key = [0u32; 20];
            for (k, v) in key.iter_mut().zip(
                tile.view_proj
                    .to_cols_array()
                    .into_iter()
                    .chain(tile.light_position.to_array())
                    .chain([tile.light_range]),
            ) {
                *k = v.to_bits();
            }
            let at = match tiles.iter().position(|t| t.key == key) {
                Some(at) => at,
                None => {
                    tiles.push(super::TileCasters {
                        key,
                        list: Vec::new(),
                        set: CasterSet::default(),
                        generation: None,
                        used: 0,
                    });
                    tiles.len() - 1
                }
            };
            let entry = &mut tiles[at];
            let (position, range, frustum) = (tile.light_position, tile.light_range, &tile.frustum);
            scratch.update_caster_list(entry.generation, &mut entry.list, &mut entry.set, |aabb| {
                aabb_sphere_overlap(aabb, position, range) && frustum.intersects_aabb(aabb)
            });
            entry.generation = Some(scratch.caster_gen);
            entry.used = scratch.frames;
            let contents = entry.set.hash();
            tile_batches.push(
                self.shadow_cache
                    .needs_render(tile.rect, tile.view_proj, contents)
                    .then(|| merge_batches(&entry.list, &mut scratch.instances)),
            );
        }
        // Lists that can no longer be patched, or not used for a while, go.
        let (current, frames) = (scratch.caster_gen, scratch.frames);
        tiles.retain(|t| {
            t.generation == Some(current) && frames - t.used <= super::TILE_CASTERS_FRAMES
        });
        scratch.tile_casters = tiles;
        self.shadow_renders.tiles += tile_batches.iter().filter(|b| b.is_some()).count() as u64;
        self.shadow_session = self.capturing.then_some(self.capture_session);
        if !self.capturing {
            self.last_shadow_tiles.clear();
            self.last_shadow_tiles
                .extend(
                    local
                        .views
                        .iter()
                        .zip(&tile_batches)
                        .map(|(view, batches)| super::ShadowTileStats {
                            size: view.rect.size,
                            rendered: batches.is_some(),
                        }),
                );
        }
        self.cpu_phase("prepare: shadow batches", shadow_start);

        let uploads = std::time::Instant::now();
        self.before_queue_writes();
        if self.prepare_decals(device, &ctx.queue, frame.decals, size) {
            self.lighting_group = None;
        }
        self.upload_draws(ctx, scratch, frame.joint_matrices);
        self.upload_views(ctx, &view, &cascades, &local, frame.time);
        self.upload_lights(
            ctx,
            frame,
            &LightInputs {
                sun: sun.zip(sun_dir),
                cascades: &cascades,
                local: &local,
                atlas_size,
            },
        );
        if frame.settings.tonemapper == crate::settings::Tonemapper::TonyMcMapface {
            self.ensure_tony_lut(ctx);
        }
        let post = self.upload_post_params(ctx, frame, &view);
        let dof_active = self.upload_dof(ctx, frame, &view);
        self.prepare_probes(ctx, frame, view.position, &view.frustum);
        self.prepare_gi(ctx, frame, view.position, &view.frustum);
        self.prepare_area_lights(ctx, &area);
        let fx = self.prepare_screen_fx(
            ctx,
            frame,
            &FxCamera {
                view: view.view,
                proj: view.proj,
                width: view.width,
                height: view.height,
            },
            samples,
        );
        let forward = -Vec3::new(view.view.x_axis.z, view.view.y_axis.z, view.view.z_axis.z);
        self.prepare_particles(
            ctx,
            frame,
            (view.position, forward.normalize_or(Vec3::NEG_Z)),
            &view.frustum,
            samples,
            !debug.is_data_view(),
        );
        let (depth_line_vertices, line_vertices, triangle_vertices) =
            self.upload_lines(ctx, frame, scratch);
        self.cpu_phase("prepare: uploads & effects", uploads);

        let main_eyes = self.facing_eyes(
            &main_batches,
            scratch,
            view.ortho_half_height.is_none().then_some(view.position),
        );
        FramePlan {
            output,
            ldr_output,
            samples,
            debug,
            main_batches,
            main_eyes,
            transparent_batches,
            outline_batches,
            flood_batches,
            flood_step,
            dof_active,
            fx,
            cascade_batches,
            tile_batches,
            tile_viewports: local
                .views
                .iter()
                .map(|v| (v.rect.x, v.rect.y, v.rect.size))
                .collect(),
            // Screen-space GI's misses are the occlusion: it replaces SSAO.
            ssao_enabled: settings.ssao.enabled && fx.ssgi.is_none(),
            bloom_active: post.bloom_active,
            auto_exposure: post.auto_exposure,
            meter: post.meter,
            exposure_stops: post.exposure_stops,
            show_skybox: settings.show_skybox,
            clear_color: if debug.is_data_view() {
                Vec3::ZERO
            } else if settings.clear_color.is_finite() {
                clamp_radiance(settings.clear_color)
            } else {
                Vec3::ZERO
            },
            format,
            depth_line_vertices,
            line_vertices,
            triangle_vertices,
        }
    }

    /// Records a CPU sub-phase of the frame that began at `start` (see
    /// [`super::CpuTiming`]); probe captures are not the user's frame.
    fn cpu_phase(&mut self, name: &'static str, start: std::time::Instant) {
        if !self.capturing {
            self.cpu_timings.push(super::CpuTiming {
                name,
                start,
                duration: start.elapsed(),
            });
        }
    }

    /// Builds the wireframe edge lists of the given meshes that do not have one yet: their
    /// index buffers are read back once (a stall acceptable for a debug view).
    fn prepare_wireframes(&mut self, ctx: &GpuContext, meshes: &[usize]) {
        let device = &ctx.device;
        let mut pending: Vec<(usize, wgpu::Buffer, u32)> = Vec::new();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("wireframe index readback"),
        });
        for &index in meshes {
            if pending.iter().any(|(i, _, _)| *i == index) {
                continue;
            }
            let Some(mesh) = self.meshes.get_index(index as u32) else {
                continue;
            };
            if mesh.wire_tried {
                continue;
            }
            let Some((source, first_index)) = self.index_source(mesh) else {
                continue;
            };
            if mesh.index_count == 0 || mesh.index_count > MAX_WIRE_INDICES {
                continue;
            }
            let bytes = u64::from(mesh.index_count) * 4;
            let staging = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("wireframe index staging"),
                size: bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            encoder.copy_buffer_to_buffer(source, u64::from(first_index) * 4, &staging, 0, bytes);
            pending.push((index, staging, mesh.index_count));
        }
        if pending.is_empty() {
            return;
        }
        // One attempt per mesh: a failed or degenerate mesh never stalls later frames.
        for (index, _, _) in &pending {
            if let Some(mesh) = self.meshes.get_index_mut(*index as u32) {
                mesh.wire_tried = true;
            }
        }
        ctx.queue.submit([encoder.finish()]);
        let (tx, rx) = mpsc::channel();
        for (i, (_, staging, _)) in pending.iter().enumerate() {
            let tx = tx.clone();
            staging.map_async(wgpu::MapMode::Read, .., move |result| {
                // The receiver only disappears if this function already returned.
                let _ = tx.send((i, result.is_ok()));
            });
        }
        drop(tx);
        if let Err(e) = device.poll(wgpu::PollType::wait_indefinitely()) {
            log::warn!("wireframe readback failed: {e}");
            return;
        }
        let mapped: Vec<(usize, bool)> = rx.iter().collect();
        for (i, ok) in mapped {
            let (mesh_index, staging, count) = &pending[i];
            if !ok {
                continue;
            }
            let edges = match staging.get_mapped_range(..) {
                Ok(range) => {
                    let indices: Vec<u32> = range
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .take(*count as usize)
                        .map(|b| u32::from_le_bytes(*b))
                        .collect();
                    super::wire::edge_list(&indices)
                }
                Err(_) => continue,
            };
            staging.unmap();
            if edges.is_empty() {
                continue;
            }
            let buffer = wgpu::util::DeviceExt::create_buffer_init(
                device,
                &wgpu::util::BufferInitDescriptor {
                    label: Some("wireframe edges"),
                    contents: bytemuck::cast_slice(&edges),
                    usage: wgpu::BufferUsages::INDEX,
                },
            );
            if let Some(mesh) = self.meshes.get_index_mut(*mesh_index as u32) {
                mesh.wire = Some((buffer, edges.len() as u32));
            }
        }
    }

    /// Fills the draw data, culls against the camera and collects shadow casters
    /// (for the sun cascades and the local shadow atlas).
    /// Returns the opaque/masked batches, the back-to-front sorted transparent batches and
    /// the outline batches.
    ///
    /// Two halves: preparing each draw (packed data, world bounds, sort keys; see
    /// [`PreparedDraw`]) only for the draws that changed since the frame prepared last
    /// ([`crate::DrawChanges`]; every draw without that hint), then culling and batching
    /// all of them for this view.
    fn collect_draws(
        &mut self,
        device: &wgpu::Device,
        frame: &FrameDesc<'_>,
        view: &FrameCamera,
        collect_casters: bool,
        samples: u32,
        scratch: &mut Scratch,
    ) -> (Vec<Batch>, Vec<Batch>, Vec<Batch>) {
        // The per-frame palette and weight buffers are bound whole: keep them within the
        // device's storage binding limit; half of it, because they grow to the next power of
        // two (draws beyond it render undeformed).
        let binding_limit = device.limits().max_storage_buffer_binding_size as usize;
        let capacity = DeformCapacity {
            joints: binding_limit / size_of::<JointMatrix>() / 2,
            weights: binding_limit / size_of::<f32>() / 2,
        };
        scratch.frame_palettes =
            !self.copy_palettes && frame.joint_matrices.len() <= capacity.joints;
        let rebuilt = !self.plan_draw_preparation(frame, scratch);
        // Every deformed draw is volatile, so the palettes and weights are rebuilt whenever
        // any draw is prepared; a frame that prepares none (a later face of a capture)
        // keeps them, and the volatile list.
        if !scratch.redo.is_empty() {
            scratch.joints.clear();
            scratch.morph_weights.clear();
            scratch.volatile.clear();
        }
        // The deformed draws' bounds and mirrored joints need nothing but the frame's own
        // palettes, so a crowd's (120,000 joint boxes for 5000 skinned characters) are
        // computed at once on the thread pool; the loop below then only fills the buffers.
        let meshes = &self.meshes;
        let capturing = self.capturing;
        let cull = |&index: &u32| {
            let item = &frame.draws[index as usize];
            // Levels of detail only captures draw are skipped by `prepare_draw`.
            if !item.lod.main && !capturing {
                return None;
            }
            let mesh = meshes.get(item.mesh.index, item.mesh.generation)?;
            Self::deform_cull(frame, item, mesh.deform.as_ref()?, mesh.aabb?)
        };
        // Only deformed draws have culling data to compute: a level of rigid meshes
        // stays off the thread pool (waking it costs more than the empty checks).
        let deformed_draws = scratch
            .redo
            .iter()
            .filter(|&&i| frame.draws[i as usize].deform.is_some())
            .count();
        if deformed_draws >= PARALLEL_CULL_MIN {
            use rayon::prelude::*;
            scratch
                .redo
                .par_iter()
                .map(cull)
                .collect_into_vec(&mut scratch.deform_cull);
        } else {
            scratch.deform_cull.clear();
            scratch.deform_cull.extend(scratch.redo.iter().map(cull));
        }
        let deform_cull = std::mem::take(&mut scratch.deform_cull);
        let redo = std::mem::take(&mut scratch.redo);
        self.draws_prepared += redo.len() as u64;
        // The view half depends on nothing but the prepared draws and the view: when no
        // draw is prepared again and the view is the last one (a still camera over an
        // idle scene, an editor viewport), last frame's lists and batches stand. When a
        // few draws were prepared again for the same view (a spawn, a hidden prop, the
        // skinned characters of a level), the lists are patched: the redone draws leave
        // them and are culled again, so the frame costs what changed.
        let key = ViewKey::new(view, frame.debug_view, collect_casters, frame.draws.len());
        let wireframe = frame.debug_view == DebugView::Wireframe;
        // Instance batches (mesh particles) change every frame: a frame with them, or
        // after one, culls and batches again.
        let had_instances = scratch.instanced.0 != scratch.instanced.1;
        // A list that lost its last draws (no longer in `prepared`) is culled again.
        let same_view = !rebuilt
            && !self.capturing
            && frame.instance_batches.is_empty()
            && !had_instances
            && scratch
                .view_key
                .as_ref()
                .is_some_and(|last| last.same_view(&key) && last.draws <= key.draws);
        scratch.view_reused =
            same_view && redo.is_empty() && scratch.view_key.as_ref() == Some(&key);
        // Patching visits every kept list entry once; past a quarter of the draws a full
        // pass is as cheap. The wireframe view's mesh list is not patched.
        let patching = same_view
            && !scratch.view_reused
            && !wireframe
            && redo.len() <= frame.draws.len() / PATCH_MAX_FRACTION;
        // The shadow casters do not depend on the view: whenever the prepared draws are
        // kept and the last frame's casters were collected the same way, they are patched
        // like the view's lists (the cascades and shadow tiles then patch theirs, see
        // `caster_gen`), even for a moving camera or a capture face.
        let casters_patchable = collect_casters
            && !rebuilt
            && frame.instance_batches.is_empty()
            && !had_instances
            && scratch.caster_draws.is_some_and(|d| d <= frame.draws.len())
            && redo.len() <= frame.draws.len() / PATCH_MAX_FRACTION;
        let patch_casters = patching || (casters_patchable && !scratch.view_reused);
        scratch.removed_casters.clear();
        scratch.added_casters.clear();
        if patching {
            scratch.view_key = Some(key);
            scratch.remove_redone(&redo);
        } else if !scratch.view_reused {
            scratch.view_key = (!self.capturing).then_some(key);
            scratch.outlines.clear();
            scratch.instances.clear();
            scratch.visible.clear();
            scratch.transparent.clear();
            scratch.drawn_meshes.clear();
            scratch.any_deformed = false;
            if patch_casters {
                scratch.remove_redone_casters(&redo);
            } else {
                scratch.casters.clear();
            }
        }
        // The sorted prefixes the redone draws are merged into when patching.
        let kept = (
            scratch.visible.len(),
            scratch.outlines.len(),
            scratch.casters.len(),
        );
        let mut bad_deform = false;
        let mut last_material = None;
        let data_view = frame.debug_view.is_data_view();
        // A surface capture of a dynamic irradiance volume renders the faces of many
        // probes at once: it culls by the box around all of them (each face by its own
        // frustum later, see `gi_surface.rs`).
        let frustum = self.gi.surface_cull.unwrap_or(view.frustum);
        // A capture face draws the levels of detail chosen for its capture point; a surface
        // capture those of any of its probes (each probe picks its own, see
        // `gi_surface.rs`).
        let capture = self.capturing;
        let eyes = self
            .gi
            .surface_eyes
            .unwrap_or((view.position, view.position));
        // The next due draw, as a position in `redo` (ascending draw indices).
        let mut due = 0;
        // One pass: each draw is prepared (when it is due) and culled for the view. A
        // patch visits the redone draws only.
        let culled_draws = if scratch.view_reused {
            0
        } else if patching {
            redo.len()
        } else {
            frame.draws.len()
        };
        self.draws_culled += culled_draws as u64;
        // Captures cull every draw for each face, and the six faces of a probe (or the
        // faces of a surface capture batch) share their capture point: the draws whose
        // level-of-detail range holds it are listed once (`capture_draws`), and the other
        // faces test only those. A face that prepares draws, or collects the casters of
        // every draw, visits them all and lists them again.
        let all_casters = collect_casters && !patch_casters;
        let listing = capture && !patching && !scratch.view_reused;
        if listing && redo.is_empty() && !all_casters {
            if scratch.capture_draws_for != Some(eyes) {
                scratch.list_capture_draws(eyes);
            }
            scratch.any_deformed = scratch.capture_any_deformed;
            let listed = std::mem::take(&mut scratch.capture_draws);
            for &slot in &listed {
                if frustum.intersects_aabb(&scratch.cull[slot as usize].world) {
                    scratch.push_drawn(slot as usize, view.position, wireframe, data_view);
                }
            }
            scratch.capture_draws = listed;
        } else {
            if listing {
                scratch.capture_draws.clear();
                scratch.capture_draws_for = Some(eyes);
            } else {
                scratch.capture_draws_for = None;
            }
            for step in 0..culled_draws {
                let slot = if patching { redo[step] as usize } else { step };
                let redone = redo.get(due).is_some_and(|&index| index as usize == slot);
                if redone {
                    let index = redo[due];
                    let culled = deform_cull[due];
                    due += 1;
                    let item = &frame.draws[index as usize];
                    if item.deform.is_some() || item.material.custom.is_some() {
                        scratch.volatile.push(index);
                    }
                    let request = DrawRequest {
                        index,
                        culled,
                        capacity,
                        samples,
                    };
                    let prepared = self.prepare_draw(
                        frame,
                        request,
                        scratch,
                        &mut last_material,
                        &mut bad_deform,
                    );
                    scratch.cull[slot] = super::CullEntry::of(prepared.as_ref());
                    scratch.prepared[slot] = prepared;
                }
                // Culled on the dense entries: most draws of a capture face are culled (a
                // quarter of the level is in view, and the levels of detail chosen for
                // other distances are left out), and the prepared draws are large.
                let cull = &scratch.cull[slot];
                if cull.flags & super::CullEntry::PRESENT == 0 {
                    continue;
                }
                scratch.any_deformed |= cull.flags & super::CullEntry::DEFORMED != 0;
                let captured = !capture || cull.captured_within(eyes.0, eyes.1);
                if listing && captured {
                    scratch.capture_draws.push(slot as u32);
                }
                let drawn = captured && frustum.intersects_aabb(&cull.world);
                if drawn {
                    scratch.push_drawn(slot, view.position, wireframe, data_view);
                }
                // Patched casters keep the unchanged draws' entries.
                if collect_casters
                    && (redone || !patch_casters)
                    && let Some(prepared) = &scratch.prepared[slot]
                    && let Some((caster, contents)) = prepared.caster
                {
                    scratch.casters.push((caster, prepared.world, contents));
                }
            }
            scratch.capture_any_deformed = scratch.any_deformed;
        }
        debug_assert!(
            scratch.view_reused || due == redo.len(),
            "every due draw was prepared"
        );
        if patching {
            // The redone draws were appended in draw order: sort them into the kept lists.
            scratch.merge_patch(kept);
        } else if patch_casters {
            scratch.merge_casters(kept.2);
        }
        // A new generation of casters whenever they changed (see `caster_gen`).
        if !scratch.view_reused {
            let changed = !patch_casters
                || !scratch.removed_casters.is_empty()
                || !scratch.added_casters.is_empty();
            if changed {
                scratch.caster_base = patch_casters.then_some(scratch.caster_gen);
                scratch.caster_gen = scratch.caster_gen.wrapping_add(1);
            } else {
                scratch.caster_base = None;
            }
        } else {
            scratch.caster_base = None;
        }
        scratch.caster_draws =
            (collect_casters && frame.instance_batches.is_empty()).then_some(frame.draws.len());
        scratch.redo = redo;
        scratch.deform_cull = deform_cull;
        if rebuilt {
            scratch.rebuilt_materials = scratch.material_keys.len();
        }
        let n = frame.draws.len() as u32;
        scratch.instanced = (n, n);
        if !scratch.view_reused && !frame.instance_batches.is_empty() {
            self.collect_instances(
                frame,
                &super::instances::InstanceView {
                    frustum: &frustum,
                    position: view.position,
                    collect_casters,
                    samples,
                },
                scratch,
            );
        }
        if bad_deform && !self.warned_bad_deform {
            self.warned_bad_deform = true;
            log::warn!(
                "draws with out-of-range or non-finite joint matrices (or beyond the per-frame deformation capacity) were rendered undeformed"
            );
        }
        self.ensure_material_groups(
            device,
            &scratch.material_keys,
            &scratch.material_uvs,
            &mut scratch.materials_checked,
        );
        if scratch.view_reused {
            scratch.instances.truncate(scratch.view_instances);
            return scratch.view_batches.clone();
        }
        if patching {
            // The patched lists are sorted: rebuild the instance list and batches from them.
            scratch.instances.clear();
        } else {
            sort_items(&mut scratch.visible);
            sort_items(&mut scratch.outlines);
        }
        let main = merge_batches(&scratch.visible, &mut scratch.instances);
        // Back to front; ties keep submission order so the result is deterministic.
        scratch
            .transparent
            .sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.draw.cmp(&b.1.draw)));
        scratch.sorted_transparent.clear();
        scratch
            .sorted_transparent
            .extend(scratch.transparent.iter().map(|(_, item)| *item));
        let transparent = merge_batches(&scratch.sorted_transparent, &mut scratch.instances);
        let outlines = merge_batches(&scratch.outlines, &mut scratch.instances);
        scratch.view_instances = scratch.instances.len();
        scratch.view_batches = (main.clone(), transparent.clone(), outlines.clone());
        (main, transparent, outlines)
    }

    /// Decides which draws [`Self::collect_draws`] prepares (`scratch.redo`) and sizes the
    /// per-draw buffers for the frame. Returns whether earlier draws are reused: the
    /// frame's [`crate::DrawChanges`] are relative to the frame this scratch prepared last
    /// (the main view and captures have one each, see `ViewStorage`), and nothing changed
    /// since (no destroyed mesh or texture). Volatile draws
    /// (deformed, custom shaders) and new ones are always prepared; without reuse, all.
    fn plan_draw_preparation(&self, frame: &FrameDesc<'_>, scratch: &mut Scratch) -> bool {
        let n = frame.draws.len();
        let context = (self.resource_epoch, self.gi.is_capturing());
        // The faces of a capture session render one frame: after the first face, nothing
        // is prepared again (not even the volatile draws: their deformation and shader
        // inputs are the frame's, the same for every face).
        let capture_kept = (self.capturing
            && scratch.prepared_context == context
            && scratch.prepared_capture == Some(self.capture_session)
            && scratch.prepared.len() == n)
            .then_some(n);
        let kept = capture_kept.or_else(|| {
            frame.draw_changes.and_then(|changes| {
                // Captures prepare into their own scratch (`ViewStorage`), so their faces
                // reuse draws across frames like the main view.
                if scratch.prepared_context != context {
                    return None;
                }
                let last = scratch.prepared_revision?;
                let kept = if last == changes.revision {
                    // The same list again (prepared for another target): nothing changed.
                    n
                } else if changes.base == Some(last) {
                    changes.kept as usize
                } else {
                    return None;
                };
                // Reused frames only add materials: start over once they doubled.
                let materials = scratch.material_keys.len() <= 2 * scratch.rebuilt_materials + 64;
                (kept <= n && kept <= scratch.prepared.len() && materials).then_some(kept)
            })
        });
        scratch.redo.clear();
        match kept {
            Some(_) if capture_kept.is_some() => {}
            Some(kept) => {
                let below = |i: &u32| (*i as usize) < kept;
                scratch
                    .redo
                    .extend(scratch.volatile.iter().copied().filter(below));
                if let Some(changes) = frame.draw_changes
                    && scratch.prepared_revision != Some(changes.revision)
                {
                    scratch
                        .redo
                        .extend(changes.changed.iter().copied().filter(below));
                }
                scratch.redo.sort_unstable();
                scratch.redo.dedup();
                scratch.redo.extend(kept as u32..n as u32);
            }
            None => {
                scratch.material_keys.clear();
                scratch.materials_checked = None;
                scratch.material_uvs.clear();
                scratch.material_lookup.clear();
                scratch.redo.extend(0..n as u32);
            }
        }
        let reusing = kept.is_some();
        scratch.reused = kept.is_some_and(|kept| kept > 0);
        // Every entry past the kept ones is prepared (written) again.
        if scratch.prepared.len() != n {
            // The capture's list names draws by index (a frame that prepares none keeps it).
            scratch.capture_draws_for = None;
        }
        scratch.prepared.resize(n, None);
        scratch.cull.resize(n, super::CullEntry::ABSENT);
        scratch.draws.resize(n, bytemuck::Zeroable::zeroed());
        scratch.prepared_revision = frame.draw_changes.map(|c| c.revision);
        scratch.prepared_context = context;
        scratch.prepared_capture = self.capturing.then_some(self.capture_session);
        reusing
    }

    /// Prepares one draw: writes its packed data to `scratch.draws` (zeroed when it is
    /// skipped: unknown or empty mesh, non-finite transform) and returns what the view
    /// half of [`Self::collect_draws`] needs.
    fn prepare_draw<'f>(
        &self,
        frame: &FrameDesc<'f>,
        request: DrawRequest,
        scratch: &mut Scratch,
        last_material: &mut Option<(&'f MaterialParams, u32, usize)>,
        bad_deform: &mut bool,
    ) -> Option<PreparedDraw> {
        let DrawRequest {
            index,
            culled,
            capacity,
            samples,
        } = request;
        let item = &frame.draws[index as usize];
        // The frame's own view draws only its chosen levels of detail (captures pick
        // theirs by distance, see `DrawLod`).
        let mesh = self
            .meshes
            .get(item.mesh.index, item.mesh.generation)
            .filter(|m| {
                m.index_count > 0 && item.transform.is_finite() && (item.lod.main || self.capturing)
            });
        let Some((mesh, aabb)) = mesh.and_then(|m| Some((m, m.aabb?))) else {
            scratch.draws[index as usize] = bytemuck::Zeroable::zeroed();
            return None;
        };
        let mut gpu_draw = GpuDraw::new(item);
        // Lightmap UVs are indexed by the vertex index, which counts from the pool page.
        if gpu_draw.lightmap[0] != crate::uniforms::NO_LIGHTMAP {
            match &mesh.geometry {
                Some(Geometry::Pooled(slot)) => gpu_draw.lightmap[1] = slot.base_vertex,
                Some(Geometry::Own { .. }) => gpu_draw.lightmap[1] = 0,
                None => gpu_draw.lightmap[0] = crate::uniforms::NO_LIGHTMAP,
            }
            if item.deform.is_some() {
                gpu_draw.lightmap[0] = crate::uniforms::NO_LIGHTMAP;
            }
        }
        if self.capturing {
            // Captures draw the level of their own choice whole.
            gpu_draw.toon[3] = 0.0;
        }
        // Determinant signs of the joints the mesh uses: (any positive, any negative).
        let mut joint_signs = (true, false);
        let (local, deformed) = match (&mesh.deform, item.deform) {
            (Some(deform), Some(_)) => {
                let words = culled.and_then(|culled| {
                    let words =
                        Self::fill_deform(frame, item, deform, culled.joints, scratch, capacity)?;
                    Some((culled, words))
                });
                match words {
                    // Nothing to skin or morph (e.g. an empty palette): rigid.
                    Some((_, [_, 0, _, 0])) => (aabb, false),
                    Some((culled, words)) => {
                        gpu_draw.deform = words;
                        joint_signs = culled.signs;
                        (culled.bounds, true)
                    }
                    None => {
                        *bad_deform = true;
                        (aabb, false)
                    }
                }
            }
            _ => (aabb, false),
        };
        // Hidden while its custom pipelines build (see `custom_shader_key`).
        let Some((shader, padding)) =
            self.custom_shader_key(item.material.custom.as_ref(), deformed, samples)
        else {
            scratch.draws[index as usize] = bytemuck::Zeroable::zeroed();
            return None;
        };
        let mut world = local.transformed(&item.transform);
        if padding > 0.0 {
            // A vertex hook moves vertices up to `padding` world units.
            world = Aabb {
                min: world.min - Vec3::splat(padding),
                max: world.max + Vec3::splat(padding),
            };
        }
        // Crowds draw runs of one material: compare with the last draw's before hashing.
        // (The shader key decides the group layout: one material may draw with its shader
        // and, while that builds for another flavour, without.)
        let material = match *last_material {
            Some((params, key, material)) if *params == item.material && key == shader => material,
            _ => Self::material_index(
                scratch,
                &item.material,
                self.shader_texture_key(&item.material, shader),
            ),
        };
        *last_material = Some((&item.material, shader, material));
        let blend = item.material.alpha_mode == AlphaMode::Blend;
        // A level-of-detail cross-fade discards dithered pixels, like an alpha test.
        let fading = gpu_draw.toon[3] != 0.0;
        let masked = matches!(item.material.alpha_mode, AlphaMode::Mask(_)) || fading;
        // Mirrored joints (negative scale) flip the winding of the triangles they move. All
        // joints mirrored: the whole draw is mirrored. A mix: render both faces and let
        // the shader decide facing per vertex from the skinning matrix's determinant.
        let model_mirrored = Mat3::from_mat4(item.transform).determinant() < 0.0;
        let mixed_mirror = joint_signs.0 && joint_signs.1;
        if mixed_mirror {
            gpu_draw.alpha[2] = 1.0;
        }
        let sort = SortItem {
            // Irradiance bakes see back faces (to flag them) and so render both sides.
            double_sided: item.material.double_sided || mixed_mirror || self.gi.is_capturing(),
            mirrored: model_mirrored != (joint_signs.1 && !joint_signs.0),
            masked,
            deformed,
            shader,
            material,
            mesh: item.mesh.index as usize,
            draw: index,
            count: 1,
        };
        // Outlines: closed meshes only (an open mesh's hull shows through it) and opaque
        // materials only (the hull has no alpha test).
        let outline = item.material.stylized.has_outline()
            && mesh.closed
            && item.material.alpha_mode == AlphaMode::Opaque;
        // Blended surfaces cast no shadow; masked ones cast cut-out shadows. Of the levels
        // of detail, the frame's own view's choice casts (in captures too: their shadow
        // maps serve every face).
        let caster = (item.cast_shadows && !blend && item.lod.main).then(|| {
            // Shadow batches ignore the material's culling mode: closed meshes cull the faces
            // towards the light (same silhouette, half the work), open ones render both
            // (`double_sided`) unless the draw asks for single-sided shadows, which cull the
            // faces turned away from the light. That is the closed pipeline with the
            // winding flipped (`mirrored` inverted), so it needs no pipelines of its own.
            // Only masked and custom-shaded casters need the material.
            let closed = mesh.closed && !masked && shader == 0 && !mixed_mirror;
            let single_sided = !closed
                && item.single_sided_shadows
                && !item.material.double_sided
                && !masked
                && !mixed_mirror;
            let caster = SortItem {
                double_sided: !closed && !single_sided,
                mirrored: (closed && sort.mirrored) || (single_sided && !sort.mirrored),
                material: if masked || shader != 0 { material } else { 0 },
                ..sort
            };
            // What the caster's depth depends on (see `shadow_cache`).
            let contents = (!deformed && shader == 0).then(|| {
                let mut h = FastHasher::default();
                h.write_u32(item.mesh.index);
                h.write_u32(item.mesh.generation);
                // The faces cast (both, or those towards or away from the light).
                h.write_u8(u8::from(caster.double_sided) | u8::from(caster.mirrored) << 1);
                for v in item.transform.to_cols_array() {
                    h.write_u32(v.to_bits());
                }
                if masked {
                    scratch.material_keys[material].hash(&mut h);
                    h.write_u32(gpu_draw.base_color[3].to_bits());
                    h.write_u32(gpu_draw.alpha[0].to_bits());
                    h.write_u32(gpu_draw.toon[3].to_bits());
                }
                h.finish()
            });
            (caster, contents)
        });
        scratch.draws[index as usize] = gpu_draw;
        Some(PreparedDraw {
            world,
            sort,
            blend,
            outline,
            caster,
            lod: item.lod,
        })
    }

    /// The index of `material`'s bind group key in the frame's material tables, added
    /// when new. `shader_textures`: [`Self::shader_texture_key`] of the draw.
    pub(super) fn material_index(
        scratch: &mut Scratch,
        material: &MaterialParams,
        shader_textures: Option<crate::frame::ShaderTextureKey>,
    ) -> usize {
        let key = crate::frame::MaterialKey {
            shader_textures,
            ..material.material_key()
        };
        *scratch.material_lookup.entry(key).or_insert_with(|| {
            scratch.material_keys.push(key);
            scratch.material_uvs.push(UvTransformUniform::new(material));
            scratch.material_keys.len() - 1
        })
    }

    /// A deformed draw's palette (validated: at most [`MAX_DRAW_JOINTS`] matrices, inside
    /// the frame's slice, all finite; empty for a mesh that is only morphed), or `None` if
    /// the draw must render undeformed.
    fn draw_palette<'f>(
        frame: &FrameDesc<'f>,
        request: crate::frame::Deform,
        deform: &GpuDeform,
    ) -> Option<&'f [JointMatrix]> {
        if !deform.skinned || request.joint_count == 0 {
            return Some(&[]);
        }
        if request.joint_count > MAX_DRAW_JOINTS {
            return None;
        }
        let start = request.joint_offset as usize;
        let end = start.checked_add(request.joint_count as usize)?;
        let palette = frame.joint_matrices.get(start..end)?;
        palette
            .iter()
            .all(JointMatrix::is_finite)
            .then_some(palette)
    }

    /// A deformed draw's morph weights (missing ones zero, clamped to
    /// [`MAX_MORPH_WEIGHT`], non-finite ones zero), one per morph target of the mesh.
    fn draw_weights<'f>(
        frame: &FrameDesc<'f>,
        request: crate::frame::Deform,
        deform: &GpuDeform,
    ) -> impl Iterator<Item = f32> + use<'f> {
        let start = request.weight_offset as usize;
        let given = start
            .checked_add(request.weight_count as usize)
            .and_then(|end| frame.morph_weights.get(start..end))
            .unwrap_or(&[]);
        (0..deform.morph_targets as usize).map(move |i| {
            let w = given.get(i).copied().unwrap_or(0.0);
            if w.is_finite() {
                w.clamp(-MAX_MORPH_WEIGHT, MAX_MORPH_WEIGHT)
            } else {
                0.0
            }
        })
    }

    /// A deformed draw's culling data, or `None` when its joint range is invalid (it then
    /// renders undeformed). Reads only the frame, so it runs for many draws in parallel.
    fn deform_cull(
        frame: &FrameDesc<'_>,
        item: &DrawItem,
        deform: &GpuDeform,
        aabb: Aabb,
    ) -> Option<DeformCull> {
        let request = item.deform?;
        let palette = Self::draw_palette(frame, request, deform)?;
        let mut cull = deform.cull(aabb, palette, Self::draw_weights(frame, request, deform));
        if !palette.is_empty() {
            cull.joints = (request.joint_offset, request.joint_count);
        }
        Some(cull)
    }

    /// Places a draw's joint palette (validated by [`Renderer::deform_cull`]) and morph
    /// weights in the frame buffers: the palette stays where the frame has it when the
    /// frame's palettes are uploaded as given (`Scratch::frame_palettes`), else it is
    /// copied. Returns the draw's deform words, or `None` when the frame's buffers are full
    /// (the draw then renders undeformed).
    fn fill_deform(
        frame: &FrameDesc<'_>,
        item: &DrawItem,
        deform: &GpuDeform,
        joints: (u32, u32),
        scratch: &mut Scratch,
        capacity: DeformCapacity,
    ) -> Option<[u32; 4]> {
        let request = item.deform?;
        let (offset, count) = joints;
        let copied = if scratch.frame_palettes {
            0
        } else {
            count as usize
        };
        if scratch.joints.len() + copied > capacity.joints
            || scratch.morph_weights.len() + deform.morph_targets as usize > capacity.weights
        {
            return None;
        }
        let joint_offset = if scratch.frame_palettes || count == 0 {
            offset
        } else {
            let start = offset as usize;
            let palette = frame.joint_matrices.get(start..start + count as usize)?;
            let at = scratch.joints.len() as u32;
            scratch.joints.extend_from_slice(palette);
            at
        };
        let weight_offset = scratch.morph_weights.len();
        scratch
            .morph_weights
            .extend(Self::draw_weights(frame, request, deform));
        Some([
            joint_offset,
            count,
            weight_offset as u32,
            deform.morph_targets,
        ])
    }

    pub(super) fn material_group(&self, scratch: &Scratch, material: usize) -> &wgpu::BindGroup {
        self.material_groups
            .get(&scratch.material_keys[material])
            .expect("material bind groups are created before encoding")
    }

    fn upload_draws(
        &mut self,
        ctx: &GpuContext,
        scratch: &Scratch,
        frame_palettes: &[JointMatrix],
    ) {
        let (device, queue) = (&ctx.device, &ctx.queue);
        let draw_bytes: &[u8] = bytemuck::cast_slice(&scratch.draws);
        let instance_bytes: &[u8] = bytemuck::cast_slice(&scratch.instances);
        let joint_bytes: &[u8] = if scratch.frame_palettes {
            bytemuck::cast_slice(frame_palettes)
        } else {
            bytemuck::cast_slice(&scratch.joints)
        };
        let weight_bytes: &[u8] = bytemuck::cast_slice(&scratch.morph_weights);
        let grew_draws = self.draw_buffer.ensure(device, draw_bytes.len() as u64);
        let grew_instances = self
            .instance_buffer
            .ensure(device, instance_bytes.len() as u64);
        let grew_joints = self.joint_buffer.ensure(device, joint_bytes.len() as u64);
        let grew_weights = self
            .morph_weight_buffer
            .ensure(device, weight_bytes.len() as u64);
        let lightmaps_changed = self.view_lightmaps != self.lightmaps.generation;
        if grew_draws || grew_instances || grew_joints || grew_weights || lightmaps_changed {
            self.view_group = Self::create_view_group(
                device,
                &self.pipelines,
                &ViewBuffers {
                    view: &self.view_buffer,
                    draws: &self.draw_buffer.buffer,
                    instances: &self.instance_buffer.buffer,
                    joints: &self.joint_buffer.buffer,
                    morph_weights: &self.morph_weight_buffer.buffer,
                    lightmap_uvs: &self.lightmaps.uvs,
                },
            );
            self.view_lightmaps = self.lightmaps.generation;
        }
        // Reused draws are in the buffer already (the frame prepared last uploaded them,
        // see `plan_draw_preparation`): only the prepared ones are written.
        if scratch.reused && !grew_draws {
            write_draw_ranges(
                queue,
                &self.draw_buffer.buffer,
                &scratch.draws,
                &scratch.redo,
            );
            // The instance draws behind them are new every frame.
            let (start, end) = (scratch.instanced.0 as usize, scratch.instanced.1 as usize);
            if start < end {
                queue.write_buffer(
                    &self.draw_buffer.buffer,
                    (start * size_of::<GpuDraw>()) as u64,
                    bytemuck::cast_slice(&scratch.draws[start..end]),
                );
            }
        } else if !draw_bytes.is_empty() {
            queue.write_buffer(&self.draw_buffer.buffer, 0, draw_bytes);
        }
        for (buffer, bytes) in [
            (&self.instance_buffer.buffer, instance_bytes),
            (&self.joint_buffer.buffer, joint_bytes),
            (&self.morph_weight_buffer.buffer, weight_bytes),
        ] {
            if !bytes.is_empty() {
                queue.write_buffer(buffer, 0, bytes);
            }
        }
    }

    /// Uploads debug lines (depth-tested first, then overlay lines) and, after them, debug
    /// triangles. Returns `(depth-tested line vertex count, line vertex count, triangle
    /// vertex count)`.
    fn upload_lines(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        scratch: &mut Scratch,
    ) -> (u32, u32, u32) {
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
        let lines = scratch.lines.len() as u32;
        for t in frame.debug_triangles {
            if !(t.points.iter().all(|p| p.is_finite()) && t.color.is_finite()) {
                continue;
            }
            let color = t.color.to_array();
            for p in t.points {
                scratch.lines.push(LineVertex {
                    position: p.to_array(),
                    color,
                });
            }
        }
        let total = scratch.lines.len() as u32;
        if total > 0 {
            let bytes: &[u8] = bytemuck::cast_slice(&scratch.lines);
            self.line_buffer.ensure(&ctx.device, bytes.len() as u64);
            ctx.queue.write_buffer(&self.line_buffer.buffer, 0, bytes);
        }
        (depth_tested_vertices, lines, total - lines)
    }

    fn upload_views(
        &self,
        ctx: &GpuContext,
        view: &FrameCamera,
        cascades: &[Cascade],
        local: &LocalLightPlan,
        time: f32,
    ) {
        let main_view = ViewUniform::new(
            view.view,
            view.proj,
            view.position,
            view.ortho_half_height.is_some(),
            view.width,
            view.height,
        )
        .with_time(time);
        ctx.queue
            .write_buffer(&self.view_buffer, 0, bytemuck::bytes_of(&main_view));
        let slots = cascades
            .iter()
            .enumerate()
            .map(|(i, c)| (i as u64 + 1, c.view_proj))
            .chain(
                local
                    .views
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (TILE_VIEW_SLOT + i as u64, t.view_proj)),
            );
        for (slot, view_proj) in slots {
            ctx.queue.write_buffer(
                &self.view_buffer,
                self.view_stride * slot,
                bytemuck::bytes_of(&ViewUniform::from_view_proj(view_proj).with_time(time)),
            );
        }
    }

    fn upload_lights(&self, ctx: &GpuContext, frame: &FrameDesc<'_>, input: &LightInputs<'_>) {
        let settings = frame.settings;
        let shadow_settings = &settings.shadows;
        let mut lights: LightsUniform = bytemuck::Zeroable::zeroed();
        let mut fog: FogUniform = bytemuck::Zeroable::zeroed();
        if let Some((sun, dir)) = input.sun {
            let color = if sun.color.is_finite() && sun.intensity.is_finite() {
                clamp_radiance(sun.color.max(Vec3::ZERO) * sun.intensity.max(0.0))
            } else {
                Vec3::ZERO
            };
            lights.sun_direction = (-dir).extend(1.0).to_array();
            lights.sun_color = color
                .extend(if input.cascades.is_empty() { 0.0 } else { 1.0 })
                .to_array();
            fog.sun_direction = (-dir).extend(1.0).to_array();
            fog.sun_color = color.extend(0.0).to_array();
        }
        lights.sun_cookie = [-1.0, 0.0, 0.0, 0.0];
        if let Some((cookie, dir)) = input.sun.and_then(|(s, dir)| Some((s.cookie?, dir)))
            && let Some((u, v)) =
                crate::lights::sun_cookie_rows(&cookie, dir, self.light_textures.count)
        {
            lights.sun_cookie_u = u;
            lights.sun_cookie_v = v;
            lights.sun_cookie = [cookie.texture.0 as f32, 0.0, 0.0, 0.0];
        }
        let mut splits = [f32::MAX; 4];
        let mut texels = [0.0; 4];
        let mut biases = [0.0; 4];
        for (i, c) in input.cascades.iter().enumerate() {
            lights.cascade_view_proj[i] = c.view_proj.to_cols_array_2d();
            splits[i] = c.split_far;
            texels[i] = c.texel_world_size;
            biases[i] = finite_or(shadow_settings.depth_bias, 1.0).max(0.0) * c.texel_world_size
                / c.depth_range.max(1e-6);
        }
        lights.cascade_splits = splits;
        lights.cascade_texel = texels;
        lights.cascade_bias = biases;
        let shadow_end = input.cascades.last().map_or(0.0, |c| c.split_far);
        lights.shadow_params = [
            finite_or(shadow_settings.normal_bias, 1.5).max(0.0),
            finite_or(shadow_settings.pcf_radius, 1.5).clamp(0.0, 16.0),
            input.cascades.len() as f32,
            1.0 / self.shadow_map.resolution as f32,
        ];
        // Captures pick cascades by the distance from the capture point (omnidirectional
        // cascades, see `shadow.rs`), the regular view by view depth.
        let radial = if self.capturing { 1.0 } else { 0.0 };
        lights.shadow_fade = [shadow_end * 0.9, shadow_end, radial, 0.0];
        let debug = frame.debug_view;
        let ibl = finite_or(settings.ibl_intensity, 1.0).clamp(0.0, MAX_HALF);
        lights.env_params = [
            ibl,
            (self.environment.prefiltered_mips - 1) as f32,
            if settings.ssao.enabled { 1.0 } else { 0.0 },
            finite_or(settings.ssao.direct_lighting_strength, 0.0).clamp(0.0, 1.0),
        ];
        let rotation = finite_or(settings.environment_rotation, 0.0);
        let tint = sanitized_color(settings.sky_tint, Vec3::ONE, 64.0);
        lights.env_rotation = [
            rotation.cos(),
            rotation.sin(),
            debug.shader_id() as f32,
            0.0,
        ];
        lights.env_tint = tint.extend(0.0).to_array();
        let ibl_tint = sanitized_color(settings.ibl_tint, Vec3::ONE, 64.0);
        lights.ibl_tint = (tint * ibl_tint * ibl)
            .min(Vec3::splat(MAX_HALF))
            .extend(0.0)
            .to_array();
        lights.ambient_light = sanitized_color(settings.ambient_light, Vec3::ZERO, MAX_HALF)
            .extend(0.0)
            .to_array();
        let dirs = directional_lights(frame.directional_lights);
        lights.counts = [input.local.lights.len() as u32, dirs.len() as u32, 0, 0];
        lights.local_shadow = [
            finite_or(shadow_settings.pcf_radius, 1.5).clamp(0.0, 16.0),
            1.0 / input.atlas_size.max(1) as f32,
            0.0,
            0.0,
        ];
        lights.dir_lights[..dirs.len()].copy_from_slice(&dirs);
        lights.local_lights[..input.local.lights.len()].copy_from_slice(&input.local.lights);
        crate::lights::drop_missing_textures(
            &mut lights.local_lights[..input.local.lights.len()],
            self.light_textures.count,
        );
        lights.shadow_tiles[..input.local.tiles.len()].copy_from_slice(&input.local.tiles);
        ctx.queue
            .write_buffer(&self.lights_buffer, 0, bytemuck::bytes_of(&lights));

        let f = &settings.fog;
        let start = finite_or(f.start, 0.0).clamp(0.0, 1e7);
        let fog_on = f.enabled && !debug.is_data_view();
        fog.color_mode = sanitized_color(f.color, Vec3::splat(0.5), MAX_HALF)
            .extend(f.mode.shader_id())
            .to_array();
        fog.params = [
            finite_or(f.density, 0.0).clamp(0.0, 100.0),
            start,
            finite_or(f.end, start + 100.0).clamp(start + 1e-3, 1e8),
            finite_or(f.max_opacity, 1.0).clamp(0.0, 1.0),
        ];
        fog.height = [
            if f.height_fog { 1.0 } else { 0.0 },
            finite_or(f.height, 0.0).clamp(-1e7, 1e7),
            finite_or(f.height_density, 0.0).clamp(0.0, 100.0),
            finite_or(f.height_falloff, 0.2).clamp(1e-4, 100.0),
        ];
        fog.extra = [
            if fog_on { 1.0 } else { 0.0 },
            finite_or(f.sky_tint, 0.0).clamp(0.0, 1.0),
            finite_or(f.sun_scattering, 0.0).clamp(0.0, 100.0),
            finite_or(f.sky_amount, 1.0).clamp(0.0, 1.0),
        ];
        ctx.queue
            .write_buffer(&self.fog_buffer, 0, bytemuck::bytes_of(&fog));
        let sky_intensity = finite_or(settings.sky_intensity, 1.0).clamp(0.0, MAX_HALF);
        ctx.queue.write_buffer(
            &self.sky_buffer,
            0,
            bytemuck::bytes_of(&SkyUniform {
                params: [
                    (ibl * sky_intensity).min(MAX_HALF),
                    rotation.cos(),
                    rotation.sin(),
                    if debug.is_data_view() { 1.0 } else { 0.0 },
                ],
                tint: tint.extend(ibl).to_array(),
                mips: [
                    self.environment.prefiltered_mips.saturating_sub(1) as f32,
                    0.0,
                    0.0,
                    0.0,
                ],
            }),
        );
    }

    /// Uploads SSAO, bloom, eye adaptation and tonemap parameters.
    fn upload_post_params(
        &self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        view: &FrameCamera,
    ) -> PostState {
        let settings = frame.settings;
        let queue = &ctx.queue;
        let debug = frame.debug_view;
        let data_view = debug.is_data_view();
        if settings.ssao.enabled {
            let ssao = SsaoUniform {
                proj: view.proj.to_cols_array_2d(),
                inv_proj: view.proj.inverse().to_cols_array_2d(),
                params: [
                    finite_or(settings.ssao.radius, 0.5).clamp(1e-3, 100.0),
                    finite_or(settings.ssao.bias, 0.025).clamp(0.0, 10.0),
                    finite_or(settings.ssao.intensity, 1.0).clamp(0.0, 16.0),
                    settings.ssao.samples.clamp(4, MAX_SSAO_SAMPLES) as f32,
                ],
                screen: [
                    view.width as f32,
                    view.height as f32,
                    1.0 / view.width as f32,
                    1.0 / view.height as f32,
                ],
            };
            queue.write_buffer(&self.ssao_buffer, 0, bytemuck::bytes_of(&ssao));
        }
        let grading = frame.camera.grading.unwrap_or(settings.grading);
        let compensation = finite_or(grading.exposure_compensation, 0.0)
            + finite_or(frame.camera.exposure_compensation, 0.0);
        let exposure = (finite_or(settings.exposure, 1.0).max(0.0)
            * 2f32.powf(compensation.clamp(-24.0, 24.0)))
        .min(MAX_HALF);
        let auto = &settings.auto_exposure;
        let auto_exposure = auto.enabled && !data_view;
        // The meter also runs for tools (a readout, a histogram) with a fixed exposure.
        let meter = (auto_exposure || self.exposure_metering) && !data_view && !self.capturing;
        let bloom = &settings.bloom;
        let bloom_levels = self
            .targets
            .as_ref()
            .and_then(|t| t.bloom.as_ref())
            .map_or(0, |b| b.mip_views.len());
        let bloom_active = bloom.enabled && bloom_levels > 0 && !data_view;
        let spread = finite_or(bloom.spread, 1.0).clamp(0.25, 2.0);
        let dirt = if self.lens_dirt.is_some() {
            finite_or(bloom.dirt_intensity, 0.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        queue.write_buffer(
            &self.bloom_buffer,
            0,
            bytemuck::bytes_of(&BloomUniform {
                params: [
                    finite_or(bloom.threshold, 1.0).max(0.0),
                    finite_or(bloom.knee, 0.5).clamp(0.0, 1.0),
                    finite_or(bloom.radius, 1.0).clamp(0.0, 8.0),
                    exposure,
                ],
                auto: [if auto_exposure { 1.0 } else { 0.0 }, spread, 0.0, 0.0],
            }),
        );
        // Fixed exposure in stops (manual × compensation): the range bounds the exposure
        // the camera ends up with, so it moves with it.
        let exposure_stops = exposure.max(1e-12).log2();
        if auto_exposure || meter {
            let min_ev = finite_or(auto.min_ev, -5.0).clamp(-20.0, 20.0);
            let max_ev = finite_or(auto.max_ev, 5.0).clamp(min_ev, 20.0);
            let (min_ev, max_ev) = (min_ev + exposure_stops, max_ev + exposure_stops);
            let low = finite_or(auto.low_percent, 0.1).clamp(0.0, 0.99);
            let high = finite_or(auto.high_percent, 0.9).clamp(low + 0.01, 1.0);
            let dt = frame.delta_time;
            let instant = !(dt.is_finite() && dt > 0.0);
            queue.write_buffer(
                &self.exposure_params_buffer,
                0,
                bytemuck::bytes_of(&ExposureUniform {
                    range: [min_ev, max_ev, low, high],
                    adapt: [
                        finite_or(auto.speed_up, 3.0).clamp(0.0, 100.0),
                        finite_or(auto.speed_down, 1.0).clamp(0.0, 100.0),
                        if instant { 0.0 } else { dt.min(10.0) },
                        if instant { 1.0 } else { 0.0 },
                    ],
                }),
            );
        }
        let wb = white_balance_matrix(grading.temperature, grading.tint);
        let col = |i: usize| wb.col(i).extend(0.0).to_array();
        let (lut_strength, lut_size, lut_min, lut_scale, lut_input) = match self.lut {
            Some(info) => (
                finite_or(grading.lut_strength, 1.0).clamp(0.0, 1.0),
                info.size as f32,
                info.domain_min,
                Vec3::ONE / (info.domain_max - info.domain_min).max(Vec3::splat(1e-6)),
                match info.input {
                    crate::lut::LutInput::Display => 0.0,
                    crate::lut::LutInput::AcesCct => 1.0,
                },
            ),
            None => (0.0, 2.0, Vec3::ZERO, Vec3::ONE, 0.0),
        };
        let clamp3 = |v: Vec3, lo: f32, hi: f32, fallback: f32| {
            Vec3::from_array(v.to_array().map(|c| finite_or(c, fallback).clamp(lo, hi)))
        };
        let gamma = clamp3(grading.gamma, 0.01, 10.0, 1.0);
        let tonemap = TonemapUniform {
            params: [
                exposure,
                if self.is_capturing() {
                    CAPTURE_TONEMAPPER
                } else {
                    settings.tonemapper.shader_id() as f32
                },
                finite_or(bloom.intensity, 0.0).max(0.0)
                    / crate::uniforms::bloom_chain_weight(bloom_levels, spread),
                if bloom_active { 1.0 } else { 0.0 },
            ],
            white_balance: [col(0), col(1), col(2)],
            grade: [
                finite_or(grading.contrast, 1.0).clamp(0.0, 4.0),
                finite_or(grading.saturation, 1.0).clamp(0.0, 4.0),
                lut_strength,
                lut_size,
            ],
            lift: clamp3(grading.lift, -1.0, 1.0, 0.0)
                .extend(finite_or(grading.vignette_intensity, 0.0).clamp(0.0, 1.0))
                .to_array(),
            inv_gamma: (Vec3::ONE / gamma)
                .extend(finite_or(grading.vignette_smoothness, 0.5).clamp(0.01, 1.0))
                .to_array(),
            gain: clamp3(grading.gain, 0.0, 16.0, 1.0)
                .extend(finite_or(grading.chromatic_aberration, 0.0).clamp(0.0, 1.0))
                .to_array(),
            misc: [
                finite_or(grading.grain_intensity, 0.0).clamp(0.0, 1.0),
                (self.frame_index % 4096) as f32,
                if auto_exposure { 1.0 } else { 0.0 },
                debug.shader_id() as f32,
            ],
            lut_min: lut_min.extend(lut_input).to_array(),
            lut_scale: lut_scale.extend(dirt).to_array(),
        };
        queue.write_buffer(&self.tonemap_buffer, 0, bytemuck::bytes_of(&tonemap));
        PostState {
            bloom_active,
            auto_exposure,
            meter: meter || (auto_exposure && !self.capturing),
            exposure_stops,
        }
    }

    /// Uploads the depth-of-field parameters. Returns whether the effect runs this frame:
    /// enabled by the camera (or the settings when the camera has none), a perspective
    /// view, a shaded debug view and a blur radius of at least half a pixel.
    /// Uploads the depth-of-field parameters; returns whether the effect runs this frame
    /// (creating its targets the first time it does).
    fn upload_dof(&mut self, ctx: &GpuContext, frame: &FrameDesc<'_>, view: &FrameCamera) -> bool {
        let dof = frame
            .camera
            .depth_of_field
            .unwrap_or(frame.settings.depth_of_field);
        if !dof.enabled || view.ortho_half_height.is_some() || frame.debug_view.is_data_view() {
            return false;
        }
        let (scale, focus, max) = dof.coc_params(view.fov, view.height);
        if max < 0.5 || scale <= 0.0 || !scale.is_finite() {
            return false;
        }
        let uniform = DofUniform {
            inv_proj: view.proj.inverse().to_cols_array_2d(),
            params: [scale, focus, max, dof.quality.samples() as f32],
            screen: [
                view.width as f32,
                view.height as f32,
                DOF_TILE as f32,
                (max / DOF_TILE as f32).ceil() + 1.0,
            ],
        };
        ctx.queue
            .write_buffer(&self.dof_buffer, 0, bytemuck::bytes_of(&uniform));
        if let Some(targets) = self.targets.as_mut()
            && targets.dof.is_none()
        {
            targets.dof = Some(DofTargets::new(
                &ctx.device,
                &self.pipelines,
                targets,
                &self.dof_buffer,
            ));
            self.tonemap_dof_group = None;
        }
        true
    }

    /// Records every pass of the frame.
    fn encode_passes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
        target: &wgpu::TextureView,
    ) {
        let targets = self.targets.as_ref().expect("targets created");
        // GPU timing marks the end of each group of `stats::GPU_PASS_GROUPS`.
        let mark = |encoder: &mut wgpu::CommandEncoder, group: usize| {
            if let (false, Some(t)) = (self.capturing, &self.gpu_timer) {
                t.mark(encoder, group);
            }
        };
        self.encode_shadows(encoder, plan, scratch);
        mark(encoder, 0);
        self.encode_prepass(encoder, plan, scratch, targets);
        self.encode_decals(encoder);
        mark(encoder, 1);
        self.encode_ssao(encoder, plan, targets);
        self.encode_linear_depth(encoder, &plan.fx, targets);
        self.encode_ssgi(encoder, plan.fx.ssgi, targets);
        mark(encoder, 2);
        // The fog's compute passes count towards the forward group's GPU time.
        if let Some(lighting_group) = &self.lighting_group {
            self.encode_fx_pre(encoder, &plan.fx, lighting_group);
        }
        self.encode_gpu_particles(encoder);
        let particles = plan.debug != DebugView::Overdraw && self.has_particle_draws();
        let flood = self.encode_flood_outlines(encoder, plan, scratch);
        let history_kept = self.encode_forward(encoder, plan, scratch, targets, particles, flood);
        // With MSAA the hulls are only in the multisampled depth: resolve it again so soft
        // particles, depth of field, lines and the wireframe see the outlines.
        if let Some(ms) = &targets.msaa
            && let Some((_, resolve)) = &self.msaa_resolve
            && (!plan.outline_batches.is_empty() || flood.is_some())
        {
            Self::encode_depth_resolve(resolve, encoder, targets, ms, self.pass_timestamps());
        }
        mark(encoder, 3);
        if particles {
            self.encode_particles(encoder, targets);
        }
        if !history_kept {
            self.encode_ssr_history(encoder, &plan.fx, targets);
        }
        mark(encoder, 4);
        if plan.auto_exposure || plan.meter {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("eye adaptation"),
                timestamp_writes: self.compute_timestamps(),
            });
            pass.set_pipeline(&self.pipelines.exposure);
            pass.set_bind_group(0, &targets.exposure_group, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        self.encode_bloom(encoder, plan, targets);
        if let (true, Some(dof)) = (plan.dof_active, &targets.dof) {
            let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
            fullscreen_pass(
                encoder,
                "depth of field tiles",
                &dof.tile_view,
                Some((&self.pipelines.dof_tile, &dof.tile_group)),
                clear,
                self.pass_timestamps(),
            );
            fullscreen_pass(
                encoder,
                "depth of field tile dilation",
                &dof.dilated_view,
                Some((&self.pipelines.dof_dilate, &dof.dilate_group)),
                clear,
                self.pass_timestamps(),
            );
            fullscreen_pass(
                encoder,
                "depth of field pass",
                &dof.view,
                Some((&self.pipelines.dof, &dof.gather_group)),
                clear,
                self.pass_timestamps(),
            );
        }
        mark(encoder, 5);
        self.encode_output(encoder, plan, scratch, targets, target);
        mark(encoder, 6);
    }

    /// Particle billboards over the resolved HDR image, depth tested against the scene
    /// depth and fading near a copy of it (see [`crate::targets::ParticleDepth`]).
    fn encode_particles(&self, encoder: &mut wgpu::CommandEncoder, targets: &Targets) {
        let lighting_group = self
            .lighting_group
            .as_ref()
            .expect("lighting group created");
        let (Some(depth_copy), Some(copy)) = (
            targets.particle_depth.as_ref(),
            self.particles.depth_copy(targets.samples),
        ) else {
            return;
        };
        // The soft fade reads a copy of the depth (each pixel's farthest sample with MSAA),
        // written here, so the particle pass never samples its own depth attachment.
        fullscreen_pass(
            encoder,
            "particle depth copy",
            &depth_copy.view,
            Some((copy, &targets.particle_depth_group)),
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            self.pass_timestamps(),
        );
        // With MSAA: into the multisampled color, depth tested per sample against the
        // multisampled depth (so silhouettes in front of particles stay anti-aliased),
        // resolving the color at the end. The pipelines never write depth; the attachment
        // is load/store rather than read-only because wgpu stores read-only attachments
        // anyway, without the write access in its barriers.
        let (color_view, resolve_target, depth_view, store) = match &targets.msaa {
            Some(ms) => (
                &ms.hdr_view,
                Some(&targets.hdr_view),
                &ms.depth_view,
                wgpu::StoreOp::Discard,
            ),
            None => (
                &targets.hdr_view,
                None,
                &targets.depth_view,
                wgpu::StoreOp::Store,
            ),
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("particle pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color_view,
                depth_slice: None,
                resolve_target,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: self.pass_timestamps(),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.view_group, &[0]);
        pass.set_bind_group(2, lighting_group, &[]);
        pass.set_bind_group(3, &depth_copy.group, &[]);
        self.draw_particles(&mut pass);
    }

    /// Draws depth-only shadow batches with the shadow pipelines.
    fn draw_shadow_batches(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        batches: &[Batch],
        scratch: &Scratch,
    ) {
        let mut current: Option<(bool, bool, u32, usize, bool)> = None;
        let mut bound = None;
        for batch in batches {
            let Some(set) = self.pipelines.shadow_for(batch.shader, batch.deformed) else {
                continue;
            };
            // Opaque rigid casters read only positions, from the slim stream.
            let slim = set
                .slim
                .as_ref()
                .filter(|_| !batch.masked && self.has_slim_stream(batch));
            // Casters are marked double sided unless they are closed or single sided; the
            // latter use the closed pipeline of the other winding (see `prepare_draw`).
            let state = (
                batch.masked,
                batch.deformed,
                batch.shader,
                batch.variant(),
                slim.is_some(),
            );
            if current != Some(state) {
                pass.set_pipeline(match slim {
                    _ if batch.masked => &set.shadow_mask,
                    Some(slim) if batch.double_sided => &slim.shadow,
                    Some(slim) => &slim.shadow_closed[usize::from(batch.mirrored)],
                    None if batch.double_sided => &set.shadow,
                    None => &set.shadow_closed[usize::from(batch.mirrored)],
                });
                current = Some(state);
            }
            // Custom shaders read the material in every pass.
            if batch.masked || batch.shader != 0 {
                pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
            }
            self.draw_batch_from(
                pass,
                batch,
                batch.first..batch.first + batch.count,
                &mut bound,
                slim.is_some(),
                None,
            );
        }
    }

    fn encode_shadows(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
    ) {
        let timer = self.gpu_timer.as_ref().filter(|_| !self.capturing);
        for (i, batches) in plan.cascade_batches.iter().enumerate() {
            // A cascade whose projection and casters did not change keeps its depth.
            let Some(batches) = batches else { continue };
            let timed = timer.and_then(|t| t.detail_start(encoder, stats::DETAIL_CASCADE + i));
            {
                let mut pass = depth_pass(
                    encoder,
                    "shadow cascade pass",
                    &self.shadow_map.layer_views[i],
                    1.0,
                    self.pass_timestamps(),
                );
                let offset = (self.view_stride * (i as u64 + 1)) as u32;
                pass.set_bind_group(0, &self.view_group, &[offset]);
                self.draw_shadow_batches(&mut pass, batches, scratch);
            }
            if let Some(t) = timer {
                t.detail_end(encoder, timed);
            }
        }
        if plan.tile_batches.iter().all(Option::is_none) {
            return;
        }
        let timed = timer.and_then(|t| t.detail_start(encoder, stats::DETAIL_LOCAL_SHADOWS));
        // One pass over the whole atlas, keeping the tiles that are still valid: each changed
        // tile is a viewport, reset to the far depth and rendered again.
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("local shadow atlas pass"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.shadow_atlas.view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: self.pass_timestamps(),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        for (i, (batches, viewport)) in plan
            .tile_batches
            .iter()
            .zip(&plan.tile_viewports)
            .enumerate()
        {
            let Some(batches) = batches else { continue };
            let (x, y, size) = *viewport;
            pass.set_viewport(x as f32, y as f32, size as f32, size as f32, 0.0, 1.0);
            pass.set_scissor_rect(x, y, size, size);
            pass.set_pipeline(&self.pipelines.shadow_clear);
            pass.draw(0..3, 0..1);
            let offset = (self.view_stride * (TILE_VIEW_SLOT + i as u64)) as u32;
            pass.set_bind_group(0, &self.view_group, &[offset]);
            self.draw_shadow_batches(&mut pass, batches, scratch);
        }
        drop(pass);
        if let Some(t) = timer {
            t.detail_end(encoder, timed);
        }
    }

    /// Records only the shadow passes of a planned frame: the lights and shadow maps a
    /// dynamic irradiance volume's relight shades its cached surfaces with
    /// (`gi_relight.rs`). The plan's other passes are dropped.
    pub(super) fn record_shadows(&mut self, encoder: &mut wgpu::CommandEncoder, plan: &FramePlan) {
        self.unrecorded_plan = false;
        let scratch = std::mem::take(&mut self.scratch);
        self.encode_shadows(encoder, plan, &scratch);
        self.scratch = scratch;
    }

    fn encode_prepass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
        targets: &Targets,
    ) {
        let (normal_view, depth_view) = match &targets.msaa {
            Some(ms) => (&ms.normal_view, &ms.depth_view),
            None => (&targets.normal_view, &targets.depth_view),
        };
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("prepass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: normal_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: self.pass_timestamps(),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.view_group, &[0]);
            let mut current: Option<(bool, bool, usize, u32, bool)> = None;
            let mut bound = None;
            for (i, batch) in plan.main_batches.iter().enumerate() {
                let Some(set) =
                    self.pipelines
                        .forward_for(batch.shader, batch.deformed, plan.samples)
                else {
                    continue;
                };
                // Opaque rigid draws read positions and normals from the slim stream.
                let slim = set
                    .prepass_slim
                    .as_ref()
                    .filter(|_| !batch.masked && self.has_slim_stream(batch));
                let state = (
                    batch.masked,
                    batch.deformed,
                    batch.variant(),
                    batch.shader,
                    slim.is_some(),
                );
                if current != Some(state) {
                    pass.set_pipeline(match slim {
                        _ if batch.masked => &set.prepass_mask[batch.variant()],
                        Some(slim) => &slim[batch.variant()],
                        None => &set.prepass[batch.variant()],
                    });
                    current = Some(state);
                }
                if batch.masked || batch.shader != 0 {
                    pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                }
                self.draw_batch_from(
                    &mut pass,
                    batch,
                    batch.first..batch.first + batch.count,
                    &mut bound,
                    slim.is_some(),
                    plan.main_eyes.get(i).copied().flatten(),
                );
            }
        }
        if let Some(ms) = &targets.msaa
            && let Some((_, resolve)) = &self.msaa_resolve
        {
            Self::encode_depth_resolve(resolve, encoder, targets, ms, self.pass_timestamps());
        }
    }

    /// Nearest-sample resolve of the multisampled depth and normals into the single-sample
    /// targets read by SSAO, soft particles, depth of field, lines and the wireframe.
    fn encode_depth_resolve(
        pipeline: &wgpu::RenderPipeline,
        encoder: &mut wgpu::CommandEncoder,
        targets: &Targets,
        ms: &crate::targets::MsaaTargets,
        timing: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) {
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("msaa depth/normal resolve"),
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
                timestamp_writes: timing,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &ms.resolve_group, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    fn encode_ssao(&self, encoder: &mut wgpu::CommandEncoder, plan: &FramePlan, targets: &Targets) {
        let clear_white = wgpu::LoadOp::Clear(wgpu::Color::WHITE);
        if plan.ssao_enabled {
            fullscreen_pass(
                encoder,
                "ssao input",
                &targets.ao_input_view,
                Some((&self.pipelines.ssao_prepare, &targets.ssao_prepare_group)),
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                self.pass_timestamps(),
            );
            fullscreen_pass(
                encoder,
                "ssao pass",
                &targets.ao_raw_view,
                Some((&self.pipelines.ssao, &targets.ssao_group)),
                clear_white,
                self.pass_timestamps(),
            );
            fullscreen_pass(
                encoder,
                "ssao blur (horizontal)",
                &targets.ao_tmp_view,
                Some((&self.pipelines.ssao_blur_h, &targets.blur_h_group)),
                clear_white,
                self.pass_timestamps(),
            );
            fullscreen_pass(
                encoder,
                "ssao blur (vertical)",
                &targets.ao_view,
                Some((&self.pipelines.ssao_blur_v, &targets.blur_v_group)),
                clear_white,
                self.pass_timestamps(),
            );
        } else if plan.fx.ssgi.is_none() {
            // (With screen-space GI the target is not bound.)
            fullscreen_pass(
                encoder,
                "ssao clear",
                &targets.ao_view,
                None,
                clear_white,
                self.pass_timestamps(),
            );
        }
    }

    /// Records the forward pass. Returns whether it already kept the reflection history:
    /// with volumetric fog and screen-space reflections both on, the pass is split after
    /// the sky, so the history holds the scene before the fog (the reflecting surface
    /// fogs what it reflects; a fogged history would fog reflections twice).
    /// The batches that get screen-space outlines (see `outline_flood`): transparent ones,
    /// and opaque ones whose mesh is open or whose material is masked (closed opaque
    /// meshes get hulls), when one of their draws has an outline; and the first flood step
    /// for the widest of those outlines.
    fn flood_outline_batches(
        &self,
        main: &[Batch],
        transparent: &[Batch],
        scratch: &Scratch,
    ) -> (Vec<Batch>, usize) {
        let mut out = Vec::new();
        let mut widest = 0.0f32;
        let candidates = main
            .iter()
            .map(|b| (b, false))
            .chain(transparent.iter().map(|b| (b, true)));
        for (batch, blended) in candidates {
            let Some(mesh) = self.meshes.get_index(batch.mesh as u32) else {
                continue;
            };
            if !blended && mesh.closed && !batch.masked {
                continue;
            }
            let range = batch.first as usize..(batch.first + batch.count) as usize;
            let width = scratch
                .instances
                .get(range)
                .unwrap_or_default()
                .iter()
                .filter_map(|&d| scratch.draws.get(d as usize))
                .map(|d| d.outline[3])
                .fold(0.0f32, f32::max);
            if width > 0.0 {
                out.push(*batch);
                widest = widest.max(width);
            }
        }
        (out, super::outline_flood::first_step(widest))
    }

    /// Renders the seeds of the screen-space outlines and floods them (see
    /// `outline_flood`); returns the flood image the composite reads, if any.
    fn encode_flood_outlines(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
    ) -> Option<usize> {
        if plan.flood_batches.is_empty() {
            return None;
        }
        let flood = self.outline_flood.as_ref()?;
        let lighting_group = self.lighting_group.as_ref()?;
        {
            let mut pass = flood.seed_pass(encoder, self.pass_timestamps())?;
            pass.set_bind_group(0, &self.view_group, &[0]);
            pass.set_bind_group(2, lighting_group, &[]);
            let mut current_material: Option<usize> = None;
            let mut bound = None;
            for batch in &plan.flood_batches {
                // The seeds are single sample: the pipelines of every sample count have them.
                let Some(set) =
                    self.pipelines
                        .forward_for(batch.shader, batch.deformed, plan.samples)
                else {
                    continue;
                };
                pass.set_pipeline(&set.outline_seed[batch.variant()]);
                if current_material != Some(batch.material) {
                    pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                    current_material = Some(batch.material);
                }
                self.draw_batch(&mut pass, batch, &mut bound);
            }
        }
        Some(flood.encode_flood(encoder, plan.flood_step, &|| self.pass_timestamps()))
    }

    fn encode_forward(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
        targets: &Targets,
        particles: bool,
        flood: Option<usize>,
    ) -> bool {
        let lighting_group = self
            .lighting_group
            .as_ref()
            .expect("lighting group created");
        let sky_group = self.sky_group.as_ref().expect("sky group created");
        let overdraw = plan.debug == DebugView::Overdraw;
        let clear = if overdraw {
            Vec3::ZERO
        } else {
            plan.clear_color
        };
        let composite = self.fog_composite(&plan.fx, targets, plan.samples);
        let split = !overdraw && plan.fx.history && composite.is_some();
        let keep = |b: bool| {
            if b {
                wgpu::StoreOp::Store
            } else {
                wgpu::StoreOp::Discard
            }
        };
        // With MSAA the color resolves here unless the particle pass follows (it draws into
        // the multisampled color and resolves it); the multisampled depth is kept when the
        // particles or the post-outline depth resolve read it.
        let (color_view, resolve_target, depth_view, color_store, depth_store) = match &targets.msaa
        {
            Some(ms) => (
                &ms.hdr_view,
                (!particles).then_some(&targets.hdr_view),
                &ms.depth_view,
                keep(particles),
                keep(particles || !plan.outline_batches.is_empty() || flood.is_some()),
            ),
            None => (
                &targets.hdr_view,
                None,
                &targets.depth_view,
                wgpu::StoreOp::Store,
                wgpu::StoreOp::Store,
            ),
        };
        let clear_color = wgpu::LoadOp::Clear(wgpu::Color {
            r: f64::from(clear.x),
            g: f64::from(clear.y),
            b: f64::from(clear.z),
            a: 1.0,
        });
        // A split pass's first half keeps everything for the second and resolves the
        // multisampled color, which the history is blitted from.
        let mut pass = if split {
            forward_pass(
                encoder,
                "forward pass (opaque)",
                (color_view, clear_color, wgpu::StoreOp::Store),
                targets.msaa.as_ref().map(|_| &targets.hdr_view),
                (depth_view, wgpu::StoreOp::Store),
                self.pass_timestamps(),
            )
        } else {
            forward_pass(
                encoder,
                "forward pass",
                (color_view, clear_color, color_store),
                resolve_target,
                (depth_view, depth_store),
                self.pass_timestamps(),
            )
        };
        pass.set_bind_group(0, &self.view_group, &[0]);
        pass.set_bind_group(2, lighting_group, &[]);
        if overdraw {
            // Every surface adds one, opaque or not, with no depth test.
            let mut current_material: Option<usize> = None;
            let mut bound = None;
            for batch in plan.main_batches.iter().chain(&plan.transparent_batches) {
                let Some(set) =
                    self.pipelines
                        .overdraw_for(batch.shader, batch.deformed, plan.samples)
                else {
                    continue;
                };
                pass.set_pipeline(&set[batch.variant()]);
                if current_material != Some(batch.material) {
                    pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                    current_material = Some(batch.material);
                }
                self.draw_batch(&mut pass, batch, &mut bound);
            }
            return false;
        }
        // Draw groups are timed inside the pass where the device can.
        let timer = self.gpu_timer.as_ref().filter(|_| !self.capturing);
        let timed = timer.and_then(|t| t.pass_detail_start(&mut pass, stats::DETAIL_OPAQUE));
        let mut current_pipeline: Option<(u32, bool, usize)> = None;
        let mut current_material: Option<usize> = None;
        let mut bound = None;
        for (i, batch) in plan.main_batches.iter().enumerate() {
            let Some(set) = self
                .pipelines
                .forward_for(batch.shader, batch.deformed, plan.samples)
            else {
                continue;
            };
            let eye = plan.main_eyes.get(i).copied().flatten();
            let state = (batch.shader, batch.deformed, batch.variant());
            if current_pipeline != Some(state) {
                pass.set_pipeline(&set.main[batch.variant()]);
                current_pipeline = Some(state);
            }
            if current_material != Some(batch.material) {
                pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                current_material = Some(batch.material);
            }
            self.draw_timed_batch(&mut pass, batch, &mut bound, timer, false, eye);
        }
        if let Some(t) = timer {
            t.pass_detail_end(&mut pass, timed);
        }
        let timed = (!plan.outline_batches.is_empty() || flood.is_some())
            .then(|| timer.and_then(|t| t.pass_detail_start(&mut pass, stats::DETAIL_OPAQUE + 1)))
            .flatten();
        // Inverted hulls of outlined materials: back faces only, so the surface itself
        // covers the hull everywhere but at the silhouette.
        let mut current_pipeline: Option<(u32, bool, bool)> = None;
        let mut current_material: Option<usize> = None;
        let mut bound = None;
        for batch in &plan.outline_batches {
            let Some(set) = self
                .pipelines
                .forward_for(batch.shader, batch.deformed, plan.samples)
            else {
                continue;
            };
            let state = (batch.shader, batch.deformed, batch.mirrored);
            if current_pipeline != Some(state) {
                pass.set_pipeline(&set.outline[usize::from(batch.mirrored)]);
                current_pipeline = Some(state);
            }
            // The outline shader reads only the draw data; the layout still needs group 1.
            if current_material != Some(batch.material) {
                pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                current_material = Some(batch.material);
            }
            self.draw_batch(&mut pass, batch, &mut bound);
        }
        // Screen-space outlines of open, masked and blended surfaces, at their seeds'
        // depth like the hulls (the sky below restores group 0).
        if let (Some(f), Some(outlines)) = (flood, &self.outline_flood) {
            outlines.draw_composite(&mut pass, plan.samples, f);
            pass.set_bind_group(0, &self.view_group, &[0]);
        }
        if let Some(t) = timer {
            t.pass_detail_end(&mut pass, timed);
        }
        let timed = timer.and_then(|t| t.pass_detail_start(&mut pass, stats::DETAIL_OPAQUE + 2));
        if plan.show_skybox
            && let Some(sky) = self.pipelines.sky(plan.samples)
        {
            pass.set_pipeline(sky);
            pass.set_bind_group(0, &self.view_group, &[0]);
            pass.set_bind_group(1, sky_group, &[]);
            pass.draw(0..3, 0..1);
        }
        let mut timed = timed;
        if split {
            // The opaque scene and the sky, unfogged, become the next frame's reflection
            // source; the fog and the transparents continue in a second pass.
            if let Some(t) = timer {
                t.pass_detail_end(&mut pass, timed);
            }
            drop(pass);
            self.encode_ssr_history(encoder, &plan.fx, targets);
            pass = forward_pass(
                encoder,
                "forward pass (fog and transparents)",
                (color_view, wgpu::LoadOp::Load, color_store),
                resolve_target,
                (depth_view, depth_store),
                self.pass_timestamps(),
            );
            pass.set_bind_group(2, lighting_group, &[]);
            timed = timer.and_then(|t| t.pass_detail_start(&mut pass, stats::DETAIL_OPAQUE + 2));
        }
        // Volumetric fog over the opaque scene and the sky (transparents fog themselves).
        if let Some((pipeline, group)) = composite {
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..3, 0..1);
        }
        pass.set_bind_group(0, &self.view_group, &[0]);
        if let Some(t) = timer {
            t.pass_detail_end(&mut pass, timed);
        }
        let timed = (!plan.transparent_batches.is_empty())
            .then(|| timer.and_then(|t| t.pass_detail_start(&mut pass, stats::DETAIL_OPAQUE + 3)))
            .flatten();
        // Alpha-blended surfaces last, back to front over the opaque scene and the sky.
        let mut current_pipeline: Option<(u32, bool, usize)> = None;
        let mut current_material: Option<usize> = None;
        let mut bound = None;
        for batch in &plan.transparent_batches {
            let Some(set) = self
                .pipelines
                .forward_for(batch.shader, batch.deformed, plan.samples)
            else {
                continue;
            };
            let state = (batch.shader, batch.deformed, batch.variant());
            if current_pipeline != Some(state) {
                pass.set_pipeline(&set.blend[batch.variant()]);
                current_pipeline = Some(state);
            }
            if current_material != Some(batch.material) {
                pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                current_material = Some(batch.material);
            }
            self.draw_timed_batch(&mut pass, batch, &mut bound, timer, true, None);
        }
        if let Some(t) = timer {
            t.pass_detail_end(&mut pass, timed);
        }
        split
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
                self.pass_timestamps(),
            );
            for mip in 1..chain.mip_views.len() {
                fullscreen_pass(
                    encoder,
                    "bloom downsample",
                    &chain.mip_views[mip],
                    Some((&self.pipelines.bloom_downsample, &chain.mip_groups[mip - 1])),
                    clear,
                    self.pass_timestamps(),
                );
            }
            for mip in (0..chain.mip_views.len().saturating_sub(1)).rev() {
                fullscreen_pass(
                    encoder,
                    "bloom upsample",
                    &chain.mip_views[mip],
                    Some((&self.pipelines.bloom_upsample, &chain.mip_groups[mip + 1])),
                    wgpu::LoadOp::Load,
                    self.pass_timestamps(),
                );
            }
        }
    }

    /// Tonemapping (+ FXAA) into the output target, then the wireframe overlay and debug
    /// lines on top.
    fn encode_output(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scratch: &Scratch,
        targets: &Targets,
        target: &wgpu::TextureView,
    ) {
        let output = &plan.output;
        let tonemap_group = if plan.dof_active {
            self.tonemap_dof_group.as_ref()
        } else {
            self.tonemap_group.as_ref()
        }
        .expect("tonemap group created");
        let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        if let Some(ldr) = &plan.ldr_output {
            fullscreen_pass(
                encoder,
                "tonemap pass",
                &targets.ldr_view,
                Some((&ldr.tonemap, tonemap_group)),
                clear,
                self.pass_timestamps(),
            );
            fullscreen_pass(
                encoder,
                "fxaa pass",
                target,
                Some((&output.fxaa, &targets.fxaa_group)),
                clear,
                self.pass_timestamps(),
            );
        } else {
            fullscreen_pass(
                encoder,
                "tonemap pass",
                target,
                Some((&output.tonemap, tonemap_group)),
                clear,
                self.pass_timestamps(),
            );
        }

        let wireframe = plan.debug == DebugView::Wireframe;
        if plan.line_vertices == 0 && plan.triangle_vertices == 0 && !wireframe {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("overlay (wireframe, debug lines)"),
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
            timestamp_writes: self.pass_timestamps(),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.view_group, &[0]);
        if wireframe {
            for batch in plan.main_batches.iter().chain(&plan.transparent_batches) {
                let Some((pipeline, custom)) =
                    self.pipelines
                        .wire_for(batch.shader, plan.format, batch.deformed)
                else {
                    continue;
                };
                pass.set_pipeline(pipeline);
                if custom {
                    // The shader's `vertex` function may read the material.
                    pass.set_bind_group(1, self.material_group(scratch, batch.material), &[]);
                }
                self.draw_wire_batch(&mut pass, batch);
            }
        }
        if plan.line_vertices == 0 && plan.triangle_vertices == 0 {
            return;
        }
        pass.set_vertex_buffer(0, self.line_buffer.buffer.slice(..));
        // Triangles (fills) first, so the lines outlining them stay on top.
        if plan.triangle_vertices > 0 {
            pass.set_pipeline(&output.triangles_depth);
            let first = plan.line_vertices;
            pass.draw(first..first + plan.triangle_vertices, 0..1);
        }
        if plan.depth_line_vertices > 0 {
            pass.set_pipeline(&output.lines_depth);
            pass.draw(0..plan.depth_line_vertices, 0..1);
        }
        if plan.line_vertices > plan.depth_line_vertices {
            pass.set_pipeline(&output.lines_overlay);
            pass.draw(plan.depth_line_vertices..plan.line_vertices, 0..1);
        }
    }

    /// Resamples a frame rendered at the [render scale](super::Renderer::set_render_scale)
    /// into the output `target`.
    pub(super) fn record_resample(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        plan: &FramePlan,
        scaled: &super::scale::ScaledOutput,
        target: &wgpu::TextureView,
        upscale: bool,
    ) {
        let pipeline = if upscale {
            &plan.output.upscale
        } else {
            &plan.output.downscale
        };
        fullscreen_pass(
            encoder,
            "render scale resample",
            target,
            Some((pipeline, &scaled.group)),
            wgpu::LoadOp::Clear(wgpu::Color::BLACK),
            self.pass_timestamps(),
        );
    }

    /// A mesh's index buffer and its first index in it.
    fn index_source<'a>(&'a self, mesh: &'a GpuMesh) -> Option<(&'a wgpu::Buffer, u32)> {
        match mesh.geometry.as_ref()? {
            Geometry::Own { index, .. } => Some((index, 0)),
            Geometry::Pooled(slot) => {
                Some((&self.mesh_pool.page(slot.page)?.index, slot.first_index))
            }
        }
    }

    /// Binds the vertex and index buffers of mesh `index` unless `bound` says they already
    /// are (consecutive meshes of one pool page), and returns its `base_vertex` and first
    /// index.
    ///
    /// With `slim` the vertex buffer is the mesh's slim stream (see
    /// [`Self::has_slim_stream`]); a mesh without one is not drawn.
    fn bind_mesh(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        index: u32,
        mesh: &GpuMesh,
        bound: &mut Option<Bound>,
        slim: bool,
    ) -> Option<(i32, u32)> {
        match mesh.geometry.as_ref()? {
            Geometry::Own {
                vertex,
                index: indices,
                slim: slim_vertex,
            } => {
                if *bound != Some(Bound::Mesh(index, slim)) {
                    let vertex = if slim { slim_vertex.as_ref()? } else { vertex };
                    pass.set_vertex_buffer(0, vertex.slice(..));
                    pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
                    *bound = Some(Bound::Mesh(index, slim));
                }
                Some((0, 0))
            }
            Geometry::Pooled(slot) => {
                match *bound {
                    Some(Bound::Page(page, was_slim)) if page == slot.page => {
                        // Same page, the other stream: only the vertex buffer changes.
                        if was_slim != slim {
                            let page = self.mesh_pool.page(slot.page)?;
                            let vertex = if slim { &page.slim } else { &page.vertex };
                            pass.set_vertex_buffer(0, vertex.slice(..));
                            *bound = Some(Bound::Page(slot.page, slim));
                        }
                    }
                    _ => {
                        let page = self.mesh_pool.page(slot.page)?;
                        let vertex = if slim { &page.slim } else { &page.vertex };
                        pass.set_vertex_buffer(0, vertex.slice(..));
                        pass.set_index_buffer(page.index.slice(..), wgpu::IndexFormat::Uint32);
                        *bound = Some(Bound::Page(slot.page, slim));
                    }
                }
                Some((i32::try_from(slot.base_vertex).ok()?, slot.first_index))
            }
        }
    }

    /// Whether a batch can be drawn from the slim vertex stream: rigid, with the stream
    /// uploaded (pooled meshes always; own buffers when they have vertices).
    fn has_slim_stream(&self, batch: &Batch) -> bool {
        self.slim_streams
            && !batch.deformed
            && self
                .meshes
                .get_index(batch.mesh as u32)
                .and_then(|mesh| mesh.geometry.as_ref())
                .is_some_and(|geometry| match geometry {
                    Geometry::Own { slim, .. } => slim.is_some(),
                    Geometry::Pooled(_) => true,
                })
    }

    /// [`Self::draw_batch`] of a forward draw, bracketed by timestamps when draw timing is
    /// on (see [`stats`]); with timing off this is one `Option` check.
    fn draw_timed_batch(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        batch: &Batch,
        bound: &mut Option<Bound>,
        timer: Option<&stats::GpuTimer>,
        transparent: bool,
        eye: Option<Vec3>,
    ) {
        let mark = timer.filter(|t| t.times_draws()).and_then(|t| {
            let mesh = self.meshes.get_index(batch.mesh as u32)?;
            let info = stats::DrawInfo {
                mesh: crate::frame::MeshHandle {
                    index: batch.mesh as u32,
                    generation: self.meshes.generation(batch.mesh as u32)?,
                },
                instances: batch.count,
                triangles: u64::from(mesh.index_count / 3) * u64::from(batch.count),
                transparent,
            };
            t.draw_start(pass, info)
        });
        self.draw_batch_from(
            pass,
            batch,
            batch.first..batch.first + batch.count,
            bound,
            false,
            eye,
        );
        if let Some(t) = timer {
            t.draw_end(pass, mark);
        }
    }

    /// Binds a batch's mesh (and deformation inputs) and draws its instances. `bound`
    /// tracks the vertex and index buffers bound in this pass (start each batch loop with
    /// `None`).
    fn draw_batch(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        batch: &Batch,
        bound: &mut Option<Bound>,
    ) {
        self.draw_batch_instances(pass, batch, batch.first..batch.first + batch.count, bound);
    }

    /// [`Self::draw_batch`] with other instances than the batch's own (a surface capture's
    /// (draw, tile) pairs, see `gi_surface.rs`).
    pub(super) fn draw_batch_instances(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        batch: &Batch,
        instances: std::ops::Range<u32>,
        bound: &mut Option<Bound>,
    ) {
        self.draw_batch_from(pass, batch, instances, bound, false, None);
    }

    /// The camera in the mesh space of each batch whose draw can leave out the faces
    /// facing away from it (`crate::facing`): single-sided, rigid, one instance, a mesh
    /// with facing groups and an invertible transform. Empty when facing culling is off
    /// or the camera has no position (orthographic).
    fn facing_eyes(
        &self,
        batches: &[Batch],
        scratch: &Scratch,
        eye: Option<Vec3>,
    ) -> Vec<Option<Vec3>> {
        let Some(eye) = eye.filter(|e| self.facing_culling && e.is_finite()) else {
            return Vec::new();
        };
        batches
            .iter()
            .map(|batch| {
                if batch.double_sided || batch.deformed || batch.count != 1 {
                    return None;
                }
                self.meshes.get_index(batch.mesh as u32)?.facing.as_ref()?;
                let draw = *scratch.instances.get(batch.first as usize)? as usize;
                let model = Mat4::from_cols_array_2d(&scratch.draws.get(draw)?.model);
                let local = model.inverse().transform_point3(eye);
                local.is_finite().then_some(local)
            })
            .collect()
    }

    /// [`Self::draw_batch_instances`] from the full vertex stream or, with `slim`, the
    /// slim one (rigid batches whose pipeline reads [`crate::mesh::SlimVertex`]). With
    /// `eye` (the camera in the mesh's space, see [`Self::facing_eyes`]) only the facing
    /// groups that can face it are drawn.
    fn draw_batch_from(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        batch: &Batch,
        instances: std::ops::Range<u32>,
        bound: &mut Option<Bound>,
        slim: bool,
        eye: Option<Vec3>,
    ) {
        let Some(mesh) = self.meshes.get_index(batch.mesh as u32) else {
            return;
        };
        if batch.deformed {
            let Some(deform) = &mesh.deform else {
                return;
            };
            pass.set_vertex_buffer(1, deform.skin_stream.slice(..));
            pass.set_bind_group(3, &deform.group, &[]);
        }
        let Some((base_vertex, first_index)) =
            self.bind_mesh(pass, batch.mesh as u32, mesh, bound, slim)
        else {
            return;
        };
        let whole = [(0, mesh.index_count)];
        let (facing, shown) = match (eye, &mesh.facing) {
            (Some(eye), Some(groups)) => groups.visible_ranges(eye),
            _ => ([(0, 0); 4], 0),
        };
        let ranges: &[(u32, u32)] = if eye.is_some() && mesh.facing.is_some() {
            &facing[..shown]
        } else {
            &whole
        };
        let mut drawn = 0;
        for &(first, count) in ranges {
            let first = first_index + first;
            pass.draw_indexed(first..first + count, base_vertex, instances.clone());
            if !self.capturing {
                self.draw_counter.add(count, instances.len() as u32);
                if slim {
                    self.draw_counter.add_slim();
                }
            }
            drawn += count;
        }
        if !self.capturing && drawn < mesh.index_count {
            self.draw_counter.add_facing_culled(
                u64::from((mesh.index_count - drawn) / 3) * instances.len() as u64,
            );
        }
    }

    /// Draws a batch's wireframe edge list (skipped until the edge list exists).
    fn draw_wire_batch(&self, pass: &mut wgpu::RenderPass<'_>, batch: &Batch) {
        let Some(mesh) = self.meshes.get_index(batch.mesh as u32) else {
            return;
        };
        let Some((wire, count)) = &mesh.wire else {
            return;
        };
        let (vertex, base_vertex) = match mesh.geometry.as_ref() {
            Some(Geometry::Own { vertex, .. }) => (vertex, 0),
            Some(Geometry::Pooled(slot)) => {
                let Some(page) = self.mesh_pool.page(slot.page) else {
                    return;
                };
                let Ok(base) = i32::try_from(slot.base_vertex) else {
                    return;
                };
                (&page.vertex, base)
            }
            None => return,
        };
        if batch.deformed {
            let Some(deform) = &mesh.deform else {
                return;
            };
            pass.set_vertex_buffer(1, deform.skin_stream.slice(..));
            pass.set_bind_group(3, &deform.group, &[]);
        }
        pass.set_vertex_buffer(0, vertex.slice(..));
        pass.set_index_buffer(wire.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(
            0..*count,
            base_vertex,
            batch.first..batch.first + batch.count,
        );
    }
}

/// Inputs of [`Renderer::upload_lights`].
struct LightInputs<'a> {
    sun: Option<(crate::frame::DirectionalLightDesc, Vec3)>,
    cascades: &'a [Cascade],
    local: &'a LocalLightPlan,
    atlas_size: u32,
}

/// Post-processing decisions of a frame.
struct PostState {
    bloom_active: bool,
    auto_exposure: bool,
    /// The exposure meter runs (eye adaptation or metering for tools).
    meter: bool,
    /// The fixed exposure in stops.
    exposure_stops: f32,
}

/// Everything the pass encoders need, produced by [`Renderer::prepare_frame`].
pub(super) struct FramePlan {
    output: OutputPipelines,
    ldr_output: Option<OutputPipelines>,
    format: wgpu::TextureFormat,
    samples: u32,
    debug: DebugView,
    pub(super) main_batches: Vec<Batch>,
    /// For each of `main_batches`: the camera in its mesh's space when the depth prepass
    /// and the opaque pass draw only the faces that can face it (`crate::facing`).
    main_eyes: Vec<Option<Vec3>>,
    /// Alpha-blended draws, back to front.
    transparent_batches: Vec<Batch>,
    /// Inverted hulls of outlined opaque/masked draws.
    outline_batches: Vec<Batch>,
    /// Main and transparent batches whose outlines are drawn in screen space (open,
    /// masked and blended surfaces, see `outline_flood`), and the first flood step.
    flood_batches: Vec<Batch>,
    flood_step: usize,
    /// The depth-of-field pass runs and the tonemap pass reads its output.
    dof_active: bool,
    /// Each sun cascade's batches; `None` keeps the cascade's depth (`cascade_cache`).
    cascade_batches: Vec<Option<Vec<Batch>>>,
    /// Caster batches of each local shadow atlas tile.
    /// Batches of every planned atlas tile; `None` for tiles whose depth is reused.
    tile_batches: Vec<Option<Vec<Batch>>>,
    /// Pixel viewport `(x, y, size)` of each tile.
    tile_viewports: Vec<(u32, u32, u32)>,
    ssao_enabled: bool,
    /// Screen-space reflections and volumetric fog of the frame.
    fx: FxPlan,
    bloom_active: bool,
    auto_exposure: bool,
    /// The exposure meter runs this frame (see `PostState::meter`).
    meter: bool,
    /// The frame's fixed exposure in stops.
    exposure_stops: f32,
    show_skybox: bool,
    clear_color: Vec3,
    depth_line_vertices: u32,
    line_vertices: u32,
    /// Debug triangle vertices, after the line vertices in the line buffer.
    triangle_vertices: u32,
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
    ortho_half_height: Option<f32>,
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
            ortho_half_height: camera.ortho_half_extent(),
            width,
            height,
        }
    }
}

/// Begins a depth-only pass that clears `view` to `clear`.
fn depth_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    clear: f32,
    timing: Option<wgpu::RenderPassTimestampWrites<'_>>,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear),
                store: wgpu::StoreOp::Store,
            }),
            stencil_ops: None,
        }),
        timestamp_writes: timing,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

/// A frustum holding everything within `radius` of `center` (every direction): the light
/// selection of a capture, shared by its six faces.
fn omni_frustum(center: Vec3, radius: f32) -> Frustum {
    let r = finite_or(radius, 1.0).clamp(1e-3, 1e7);
    box_frustum(center - Vec3::splat(r), center + Vec3::splat(r))
}

/// The frustum of the axis-aligned box `lo..hi` (finite, `lo <= hi`): culls what lies
/// outside it.
pub(super) fn box_frustum(lo: Vec3, hi: Vec3) -> Frustum {
    let center = (lo + hi) * 0.5;
    let h = ((hi - lo) * 0.5).max(Vec3::splat(1e-3));
    let proj = glam::camera::rh::proj::directx::orthographic(-h.x, h.x, -h.y, h.y, -h.z, h.z);
    Frustum::from_view_proj(&(proj * Mat4::from_translation(-center)))
}

/// Begins (a part of) the forward pass: one HDR color attachment, optionally resolved, and
/// the prepass depth, loaded.
fn forward_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    label: &str,
    (view, load, store): (&wgpu::TextureView, wgpu::LoadOp<wgpu::Color>, wgpu::StoreOp),
    resolve_target: Option<&wgpu::TextureView>,
    (depth_view, depth_store): (&wgpu::TextureView, wgpu::StoreOp),
    timing: Option<wgpu::RenderPassTimestampWrites<'_>>,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target,
            ops: wgpu::Operations { load, store },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: depth_view,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: depth_store,
            }),
            stencil_ops: None,
        }),
        timestamp_writes: timing,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

/// Records a render pass with one color attachment, optionally drawing a fullscreen triangle.
fn fullscreen_pass(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    view: &wgpu::TextureView,
    draw: Option<(&wgpu::RenderPipeline, &wgpu::BindGroup)>,
    load: wgpu::LoadOp<wgpu::Color>,
    timing: Option<wgpu::RenderPassTimestampWrites<'_>>,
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
        timestamp_writes: timing,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    if let Some((pipeline, group)) = draw {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..3, 0..1);
    }
}

pub(super) fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

/// A color with non-finite components replaced by the fallback's and clamped to
/// `0..=max`.
pub(super) fn sanitized_color(c: Vec3, fallback: Vec3, max: f32) -> Vec3 {
    Vec3::new(
        finite_or(c.x, fallback.x),
        finite_or(c.y, fallback.y),
        finite_or(c.z, fallback.z),
    )
    .clamp(Vec3::ZERO, Vec3::splat(max))
}

/// Whether a box and a sphere overlap.
fn aabb_sphere_overlap(aabb: &Aabb, center: Vec3, radius: f32) -> bool {
    let closest = center.clamp(aabb.min, aabb.max);
    (closest - center).length_squared() <= radius * radius
}

/// Draws apart by at most this many are written in one range (rewriting a few unchanged
/// ones costs less than another write).
const DRAW_RANGE_GAP: u32 = 16;

/// Most separate ranges [`write_draw_ranges`] writes; past it, one range from the first
/// draw to the last.
const MAX_DRAW_RANGES: usize = 64;

/// Writes the draws at `indices` (ascending) of `draws` to `buffer`, nearby ones merged
/// into one write.
fn write_draw_ranges(
    queue: &wgpu::Queue,
    buffer: &wgpu::Buffer,
    draws: &[GpuDraw],
    indices: &[u32],
) {
    for (start, end) in draw_ranges(indices, DRAW_RANGE_GAP, MAX_DRAW_RANGES) {
        let (start, end) = (start as usize, (end as usize).min(draws.len()));
        if start < end {
            let offset = (start * size_of::<GpuDraw>()) as u64;
            queue.write_buffer(buffer, offset, bytemuck::cast_slice(&draws[start..end]));
        }
    }
}

/// The half-open ranges covering `indices` (ascending), merging indices at most `gap`
/// apart; when that leaves more than `max` ranges, the one range from the first to the
/// last index.
fn draw_ranges(indices: &[u32], gap: u32, max: usize) -> Vec<(u32, u32)> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for &i in indices {
        match ranges.last_mut() {
            Some((_, end)) if i <= end.saturating_add(gap) => *end = (*end).max(i + 1),
            _ => ranges.push((i, i + 1)),
        }
    }
    if ranges.len() > max
        && let (Some(first), Some(last)) = (ranges.first(), ranges.last())
    {
        return vec![(first.0, last.1)];
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_ranges_merge_nearby_draws() {
        assert_eq!(draw_ranges(&[], 16, 64), vec![]);
        assert_eq!(draw_ranges(&[3], 16, 64), vec![(3, 4)]);
        assert_eq!(
            draw_ranges(&[0, 1, 2, 10, 40], 16, 64),
            vec![(0, 11), (40, 41)]
        );
        assert_eq!(draw_ranges(&[0, 100, 200], 16, 2), vec![(0, 201)]);
        assert_eq!(
            draw_ranges(&[0, 100, 200], 16, 3),
            vec![(0, 1), (100, 101), (200, 201)]
        );
    }

    #[test]
    fn sanitizers() {
        assert_eq!(finite_or(f32::NAN, 2.0), 2.0);
        assert_eq!(
            sanitized_color(Vec3::new(f32::NAN, -1.0, 1e9), Vec3::ONE, 64.0),
            Vec3::new(1.0, 0.0, 64.0)
        );
        let b = Aabb::new(Vec3::ZERO, Vec3::ONE);
        assert!(aabb_sphere_overlap(&b, Vec3::new(2.0, 0.5, 0.5), 1.0));
        assert!(!aabb_sphere_overlap(&b, Vec3::new(2.5, 0.5, 0.5), 1.0));
        assert!(aabb_sphere_overlap(&b, Vec3::splat(0.5), 0.01), "inside");
    }
}
