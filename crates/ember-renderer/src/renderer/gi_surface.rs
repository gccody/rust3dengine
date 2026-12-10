//! Surface captures of dynamic irradiance volumes: the six cube faces of many probes in one
//! render pass (see `gi_relight.rs` for what the captures are for).
//!
//! A probe's surface capture shows what each of its six cube faces sees. Rendered as six
//! frames (the bake's captures do), it cost about 2 ms of CPU per probe on the TPS demo:
//! every face culled every draw, sorted, uploaded and recorded its own list, and wgpu
//! validated every command, so warming a level's thousands of probes took seconds and a
//! `Realtime` volume refreshing one probe per frame paid 2 ms each frame. A batch of probes
//! shares all of that:
//!
//! * the draws are prepared and culled once, for the box around the whole batch (one frame
//!   plan, with the bake's capture settings);
//! * each draw's world bounds are tested against the face frustums of every probe with a
//!   handful of comparisons ([`face_mask`]), and every (draw, face) pair that can show it
//!   becomes one instance of the draw: one instanced draw call per batch of the plan for
//!   all probes and faces together;
//! * the vertex shader (`vs_surface`) projects each instance with its face's camera into the
//!   face's tile of an atlas (a row of six tiles per probe) and the fragment shader drops
//!   what lands outside the tile (triangles reaching past the face's edge), so every tile
//!   holds exactly what a capture of that face alone would: the same pixel centres, the
//!   same depth test;
//! * one compute pass (`cs_store`) copies the tiles into the probes' cache slots.
//!
//! The GPU does what it did before (each draw for each face that can see it); the CPU does
//! one plan and one pass per batch instead of six of each per probe: on the TPS demo about
//! 0.2 ms of CPU per probe, while the GPU's vertex work, about 0.7 ms per probe there, is
//! what is left (`docs/renderer.md`, *Performance*). Layered rendering (a
//! layer index per primitive) would make the atlas unnecessary, but WGSL cannot write one
//! and multiview is not available on every backend.

use bytemuck::{Pod, Zeroable};
use glam::Vec3;

use super::Renderer;
use super::passes::box_frustum;
use super::probes::CAPTURE_NEAR;
use crate::context::GpuContext;
use crate::effects::cube_face_basis;
use crate::frame::{CameraDesc, DebugView, FrameDesc};
use crate::gpu_util::{self, DEPTH_FORMAT, HDR_FORMAT, src, texture_entry, uniform_entry};
use crate::lighting::MAX_SURFACE_CAPTURES;
use crate::mesh::Aabb;
use crate::pipelines::storage_rw_entry;
use crate::settings::RenderSettings;

/// Format of the capture atlas: a texel's three words (`gi_pack_surface` in gi.wgsl) and
/// one unused.
pub(crate) const SURFACE_ATLAS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Uint;
/// Words per texel of a surface cache (`GI_SURFACE_WORDS` in gi.wgsl).
pub(crate) const SURFACE_WORDS: u64 = crate::lighting::SURFACE_TEXEL_WORDS as u64;
/// Workgroup size of `cs_store` (one texel per invocation).
const STORE_THREADS: u32 = 64;
/// Most (draw, face) pairs one pass draws (8 bytes each): a batch that would draw more is
/// split.
const MAX_PAIRS: usize = 1 << 21;
/// Probes per atlas (rows of six tiles).
const ATLAS_ROWS: u32 = MAX_SURFACE_CAPTURES;

/// One tile of the atlas (`SurfaceTile` in mesh.wgsl).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
struct GpuSurfaceTile {
    /// The face camera's view-projection.
    view_proj: [[f32; 4]; 4],
    /// xyz: the probe.
    eye: [f32; 4],
    /// Clip-space move into the tile: scale xy, then offset xy (times w).
    remap: [f32; 4],
    /// The tile's pixels, `[min, max)`.
    rect: [f32; 4],
}

/// Where a batch's captures go: slots `first_slot..` of `cache` (wrapping around at
/// `slots`), faces of `size`².
#[derive(Clone, Copy, Debug)]
pub(super) struct SurfaceTarget<'a> {
    /// The surface cache (three words per texel, `6 × size²` texels per slot).
    pub cache: &'a wgpu::Buffer,
    /// Slot of the first probe.
    pub first_slot: u32,
    /// Slots in the cache.
    pub slots: u32,
    /// Cube face size.
    pub size: u32,
}

/// The capture atlas, its buffers and the store pipeline (created by the first capture).
#[derive(Debug)]
pub(super) struct SurfaceCapturer {
    /// Face size the atlas is made for.
    size: u32,
    atlas: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    tiles: wgpu::Buffer,
    pairs: wgpu::Buffer,
    /// Group 2 of the surface pipelines: `tiles` and `pairs`.
    group: wgpu::BindGroup,
    store_layout: wgpu::BindGroupLayout,
    store: wgpu::ComputePipeline,
    store_params: wgpu::Buffer,
    /// Reused between batches: the (draw, tile) pairs and each drawn batch's range.
    pair_list: Vec<[u32; 2]>,
    ranges: Vec<(usize, u32, u32)>,
}

impl SurfaceCapturer {
    fn new(device: &wgpu::Device, surface_layout: &wgpu::BindGroupLayout, size: u32) -> Self {
        const CS: wgpu::ShaderStages = wgpu::ShaderStages::COMPUTE;
        let store_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("surface store layout"),
            entries: &[
                uniform_entry(0, CS, false),
                texture_entry(
                    1,
                    CS,
                    wgpu::TextureSampleType::Uint,
                    wgpu::TextureViewDimension::D2,
                ),
                storage_rw_entry(2, CS),
            ],
        });
        let module = gpu_util::shader(device, "surface store", &[src::GI_STORE]);
        let store = gpu_util::compute_pipeline(
            device,
            "surface store pipeline",
            &gpu_util::layout(device, "surface store pl", &[&store_layout]),
            &module,
            "cs_store",
        );
        let tiles = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("surface capture tiles"),
            size: u64::from(ATLAS_ROWS) * 6 * size_of::<GpuSurfaceTile>() as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pairs = pairs_buffer(device, 1 << 12);
        let group = surface_group(device, surface_layout, &tiles, &pairs);
        let (atlas, depth) = atlas_textures(device, size);
        Self {
            size,
            atlas_view: atlas.create_view(&wgpu::TextureViewDescriptor::default()),
            atlas,
            depth_view: depth.create_view(&wgpu::TextureViewDescriptor::default()),
            tiles,
            pairs,
            group,
            store_layout,
            store,
            store_params: super::uniform_buffer(device, "surface store params", 16),
            pair_list: Vec::new(),
            ranges: Vec::new(),
        }
    }

    /// GPU memory in bytes.
    pub(super) fn gpu_bytes(&self) -> u64 {
        let texels = u64::from(self.atlas.width()) * u64::from(self.atlas.height());
        // 16 bytes a texel of the atlas, 4 of its depth.
        texels * 20 + self.tiles.size() + self.pairs.size()
    }
}

/// The atlas of `ATLAS_ROWS` probes' faces of `size`² and its depth.
fn atlas_textures(device: &wgpu::Device, size: u32) -> (wgpu::Texture, wgpu::Texture) {
    let texture = |label: &str, format: wgpu::TextureFormat, usage: wgpu::TextureUsages| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: 6 * size,
                height: ATLAS_ROWS * size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    (
        texture(
            "surface capture atlas",
            SURFACE_ATLAS_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ),
        texture(
            "surface capture depth",
            DEPTH_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        ),
    )
}

fn pairs_buffer(device: &wgpu::Device, pairs: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("surface capture instances"),
        size: (pairs.max(1) * 8) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn surface_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    tiles: &wgpu::Buffer,
    pairs: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("surface capture group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 30,
                resource: tiles.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 31,
                resource: pairs.as_entire_binding(),
            },
        ],
    })
}

/// The cube faces (bit `f` for face `f` of [`cube_face_basis`]) of a capture at `eye` with
/// far plane `far` whose frustums can show `bounds`: the box against each face's side and
/// far planes, conservative like `Frustum::intersects_aabb`. Bounds that are not finite are
/// seen by every face.
pub(super) fn face_mask(bounds: &Aabb, eye: Vec3, far: f32) -> u8 {
    let lo = bounds.min - eye;
    let hi = bounds.max - eye;
    if !lo.is_finite() || !hi.is_finite() {
        return 0x3f;
    }
    let mut mask = 0;
    for face in 0..6 {
        let axis = face / 2;
        // How far along the face's direction the box reaches, and where it starts.
        let (reach, start) = if face % 2 == 0 {
            (hi[axis], lo[axis])
        } else {
            (-lo[axis], -hi[axis])
        };
        if reach < 0.0 || start > far {
            continue;
        }
        let sides = [(axis + 1) % 3, (axis + 2) % 3]
            .iter()
            .all(|&u| reach - lo[u] >= 0.0 && reach + hi[u] >= 0.0);
        if sides {
            mask |= 1 << face;
        }
    }
    mask
}

/// The atlas tile of face `face` of the probe in row `row`, captured at `eye` with far
/// plane `far`, for faces of `size`².
fn tile(eye: Vec3, face: usize, row: u32, size: u32, far: f32) -> GpuSurfaceTile {
    let camera = capture_camera(eye, face, far);
    let view_proj = camera.projection(1.0) * camera.view;
    let (cols, rows) = (6.0, ATLAS_ROWS as f32);
    let (f, r) = (face as f32, row as f32);
    let s = size as f32;
    GpuSurfaceTile {
        view_proj: view_proj.to_cols_array_2d(),
        eye: eye.extend(0.0).to_array(),
        remap: [
            1.0 / cols,
            1.0 / rows,
            (2.0 * f + 1.0) / cols - 1.0,
            1.0 - (2.0 * r + 1.0) / rows,
        ],
        rect: [f * s, r * s, (f + 1.0) * s, (r + 1.0) * s],
    }
}

/// The camera of cube face `face` of a capture at `eye` (the bake's, see
/// `Renderer::capture_face`).
pub(super) fn capture_camera(eye: Vec3, face: usize, far: f32) -> CameraDesc {
    let (forward, up) = cube_face_basis(face);
    CameraDesc {
        view: glam::camera::rh::view::look_at_mat4(eye, eye + forward, up),
        position: eye,
        fov_y_radians: std::f32::consts::FRAC_PI_2,
        near: CAPTURE_NEAR,
        far: far.max(CAPTURE_NEAR * 2.0),
        ortho_half_height: None,
        exposure_compensation: 0.0,
        grading: None,
        depth_of_field: None,
    }
}

impl Renderer {
    /// Captures the surfaces seen from `eyes` (see the module docs) into `target`, slot
    /// `target.first_slot` onwards, with `frame`'s draws and `settings` (shadows and
    /// screen-space occlusion off: nothing is lit). Between `begin_capture` and
    /// `end_capture`, with `gi.capture` set (draws prepared as an irradiance capture's).
    pub(super) fn capture_surfaces_of(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        settings: &RenderSettings,
        eyes: &[Vec3],
        target: SurfaceTarget<'_>,
    ) {
        let slots = target.slots.max(1);
        let mut rest = eyes;
        let mut first = target.first_slot % slots;
        while !rest.is_empty() {
            let n = rest.len().min(ATLAS_ROWS as usize);
            let done = self.capture_surface_batch(
                ctx,
                frame,
                settings,
                &rest[..n],
                SurfaceTarget {
                    first_slot: first,
                    ..target
                },
            );
            rest = &rest[done.max(1)..];
            first = (first + done.max(1) as u32) % slots;
        }
        self.probe_faces_rendered += 6 * eyes.len() as u64;
    }

    /// One pass of [`Self::capture_surfaces_of`] over at most `ATLAS_ROWS` probes; fewer
    /// when their pairs would exceed `MAX_PAIRS`. Returns how many it captured.
    fn capture_surface_batch(
        &mut self,
        ctx: &GpuContext,
        frame: &FrameDesc<'_>,
        settings: &RenderSettings,
        eyes: &[Vec3],
        target: SurfaceTarget<'_>,
    ) -> usize {
        let device = &ctx.device;
        let size = target.size.max(1);
        let (_, far, _) = frame.camera.sanitized();
        let far = far.max(CAPTURE_NEAR * 2.0);
        let mut capturer = match self.gi.capturer.take() {
            Some(c) if c.size == size => c,
            _ => SurfaceCapturer::new(device, &self.pipelines.surface_layout, size),
        };
        // One plan for the batch: its draws prepared and culled by the box around every
        // probe's reach. The view group's camera is the first probe's first face.
        let (lo, hi) = eyes.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(lo, hi), e| (lo.min(*e), hi.max(*e)),
        );
        let face_frame = FrameDesc {
            camera: capture_camera(eyes[0], 0, far),
            settings,
            debug_lines: &[],
            debug_triangles: &[],
            debug_view: DebugView::Lit,
            delta_time: 0.0,
            particle_batches: &[],
            particles: &[],
            reflection_probes: &[],
            ..*frame
        };
        self.gi.surface_cull = Some(box_frustum(lo - Vec3::splat(far), hi + Vec3::splat(far)));
        self.gi.surface_eyes = Some((lo, hi));
        let plan = self.plan_frame(ctx, &face_frame, HDR_FORMAT, size, size);
        self.gi.surface_cull = None;
        self.gi.surface_eyes = None;
        // Nothing of the plan but its draws is recorded (it planned no shadows).
        self.unrecorded_plan = false;

        // Every (draw, face) pair that can show the draw, batch by batch.
        let mut count = eyes.len();
        loop {
            capturer.pair_list.clear();
            capturer.ranges.clear();
            for (b, batch) in plan.main_batches.iter().enumerate() {
                if self
                    .pipelines
                    .surface_for(batch.shader, batch.deformed)
                    .is_none()
                {
                    continue;
                }
                let start = capturer.pair_list.len();
                let instances = &self.scratch.instances
                    [batch.first as usize..(batch.first + batch.count) as usize];
                for &draw in instances {
                    let prepared = self
                        .scratch
                        .prepared
                        .get(draw as usize)
                        .and_then(Option::as_ref);
                    for (row, eye) in eyes[..count].iter().enumerate() {
                        // Each probe draws the levels of detail chosen for its position.
                        if prepared.is_some_and(|p| !p.lod.captured_from(*eye)) {
                            continue;
                        }
                        let mask = prepared.map_or(0x3f, |p| face_mask(&p.world, *eye, far));
                        for face in 0..6u32 {
                            if mask & (1 << face) != 0 {
                                capturer.pair_list.push([draw, row as u32 * 6 + face]);
                            }
                        }
                    }
                }
                if capturer.pair_list.len() > start {
                    capturer
                        .ranges
                        .push((b, start as u32, capturer.pair_list.len() as u32));
                }
            }
            if capturer.pair_list.len() <= MAX_PAIRS || count == 1 {
                break;
            }
            count = count.div_ceil(2);
        }
        let eyes = &eyes[..count];
        let tiles: Vec<GpuSurfaceTile> = eyes
            .iter()
            .enumerate()
            .flat_map(|(row, eye)| (0..6).map(move |face| tile(*eye, face, row as u32, size, far)))
            .collect();
        ctx.queue
            .write_buffer(&capturer.tiles, 0, bytemuck::cast_slice(&tiles));
        let pair_bytes = (capturer.pair_list.len() * 8) as u64;
        if capturer.pairs.size() < pair_bytes {
            capturer.pairs = pairs_buffer(device, capturer.pair_list.len().next_power_of_two());
            capturer.group = surface_group(
                device,
                &self.pipelines.surface_layout,
                &capturer.tiles,
                &capturer.pairs,
            );
        }
        if !capturer.pair_list.is_empty() {
            ctx.queue.write_buffer(
                &capturer.pairs,
                0,
                bytemuck::cast_slice(&capturer.pair_list),
            );
        }
        ctx.queue.write_buffer(
            &capturer.store_params,
            0,
            bytemuck::cast_slice(&[target.first_slot, target.slots.max(1), size, count as u32]),
        );
        let store_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("surface store group"),
            layout: &capturer.store_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: capturer.store_params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&capturer.atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: target.cache.as_entire_binding(),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("surface capture"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("surface capture pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &capturer.atlas_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &capturer.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.view_group, &[0]);
            pass.set_bind_group(2, &capturer.group, &[]);
            let mut current: Option<(u32, bool, bool)> = None;
            let mut current_material: Option<usize> = None;
            let mut bound = None;
            for &(b, first, end) in &capturer.ranges {
                let batch = &plan.main_batches[b];
                let Some(set) = self.pipelines.surface_for(batch.shader, batch.deformed) else {
                    continue;
                };
                let state = (batch.shader, batch.deformed, batch.mirrored);
                if current != Some(state) {
                    pass.set_pipeline(&set[usize::from(batch.mirrored)]);
                    current = Some(state);
                }
                if current_material != Some(batch.material) {
                    pass.set_bind_group(1, self.material_group(&self.scratch, batch.material), &[]);
                    current_material = Some(batch.material);
                }
                self.draw_batch_instances(&mut pass, batch, first..end, &mut bound);
            }
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("surface store"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&capturer.store);
            pass.set_bind_group(0, &store_group, &[]);
            let texels = count as u32 * 6 * size * size;
            pass.dispatch_workgroups(texels.div_ceil(STORE_THREADS), 1, 1);
        }
        // Submitted now: the next batch rewrites the tiles, pairs and parameters.
        ctx.queue.submit([encoder.finish()]);
        self.gi.capturer = Some(capturer);
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faces_see_what_their_frustums_reach() {
        let eye = Vec3::new(1.0, 2.0, 3.0);
        let at = |c: Vec3, h: f32| Aabb {
            min: eye + c - Vec3::splat(h),
            max: eye + c + Vec3::splat(h),
        };
        // A small box straight ahead of each face: that face only.
        for face in 0..6 {
            let (forward, _) = cube_face_basis(face);
            assert_eq!(face_mask(&at(forward * 5.0, 0.1), eye, 100.0), 1 << face);
        }
        // Around the eye: every face.
        assert_eq!(face_mask(&at(Vec3::ZERO, 1.0), eye, 100.0), 0x3f);
        // On the diagonal between +X and +Z: both (and nothing behind).
        assert_eq!(
            face_mask(&at(Vec3::new(5.0, 0.0, 5.0), 0.1), eye, 100.0),
            (1 << 0) | (1 << 4)
        );
        // A corner direction: the three faces meeting there.
        assert_eq!(
            face_mask(&at(Vec3::new(-5.0, -5.0, -5.0), 0.1), eye, 100.0),
            (1 << 1) | (1 << 3) | (1 << 5)
        );
        // Beyond the far plane: none; non-finite bounds: all.
        assert_eq!(face_mask(&at(Vec3::X * 50.0, 1.0), eye, 10.0), 0);
        let bad = Aabb {
            min: Vec3::NAN,
            max: Vec3::ONE,
        };
        assert_eq!(face_mask(&bad, eye, 10.0), 0x3f);
    }

    #[test]
    fn face_masks_agree_with_the_face_frustums() {
        // Never cull what a face's own frustum (the per-face capture's culling) keeps.
        let eye = Vec3::new(-0.5, 1.5, 0.25);
        let far = 40.0;
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        };
        for _ in 0..2000 {
            let c = eye + Vec3::new(next(), next(), next()) * 30.0;
            let h = Vec3::new(next().abs(), next().abs(), next().abs()) * 3.0;
            let b = Aabb {
                min: c - h,
                max: c + h,
            };
            let mask = face_mask(&b, eye, far);
            for face in 0..6 {
                let camera = capture_camera(eye, face, far);
                let frustum =
                    crate::math::Frustum::from_view_proj(&(camera.projection(1.0) * camera.view));
                if frustum.intersects_aabb(&b) {
                    assert!(mask & (1 << face) != 0, "face {face} misses {b:?}");
                }
            }
        }
    }

    #[test]
    fn tiles_map_each_face_into_its_own_pixels() {
        let size = 16;
        let t = tile(Vec3::ZERO, 4, 3, size, 100.0);
        let remap = |ndc: f32, axis: usize| ndc * t.remap[axis] + t.remap[axis + 2];
        // The face's NDC corners land on the tile's corners in the atlas's NDC.
        let (w, h) = (6.0 * size as f32, ATLAS_ROWS as f32 * size as f32);
        let to_px = |x: f32, y: f32| ((x + 1.0) * 0.5 * w, (1.0 - y) * 0.5 * h);
        let (x0, y0) = to_px(remap(-1.0, 0), remap(1.0, 1));
        let (x1, y1) = to_px(remap(1.0, 0), remap(-1.0, 1));
        assert!((x0 - t.rect[0]).abs() < 1e-3 && (y0 - t.rect[1]).abs() < 1e-3);
        assert!((x1 - t.rect[2]).abs() < 1e-3 && (y1 - t.rect[3]).abs() < 1e-3);
        assert_eq!(t.rect, [64.0, 48.0, 80.0, 64.0]);
    }
}
