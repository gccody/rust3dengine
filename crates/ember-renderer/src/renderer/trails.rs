//! Particle trails and ribbons on the GPU: the per-frame strip expansion and upload
//! (validation, frustum culling, back-to-front sorting of alpha strips) and the indexed
//! draws, recorded in the particle pass between the billboards by depth.
//!
//! Trails share the particle shader module (`trails.wgsl` follows `particles.wgsl`) and
//! its pipeline layout: the same view, lighting and scene-depth groups, and a texture group
//! of the particle layout whose sampler repeats, so a tiled trail texture wraps along the
//! trail. All storage is reused between frames, so steady trails do not allocate.
//!
//! The expansion is the CPU cost of trails (~55–65 ns a point on one thread, measured by
//! `trail_expansion_cost`), so it writes each strip straight into its upload slots and
//! runs on rayon's pool once a frame has more than [`SERIAL_POINTS`] points. Each strip
//! gets its slots before expanding: two vertices per point and six indices per segment,
//! an upper bound (points that are not drawable or repeat their predecessor are skipped),
//! so the strips are independent; a strip's unused index slots become degenerate
//! triangles, which the GPU drops before rasterizing. The output does not depend on the
//! number of threads. The side direction of a strip is chosen point after point (it keeps
//! its orientation so the strip never twists), which is why the parallelism is across
//! strips and why the expansion stays on the CPU: a GPU version would walk each strip in
//! one invocation all the same and still needs the culling and back-to-front order here.

use std::collections::HashMap;

use glam::Vec3;

use super::GrowBuffer;
use crate::frame::TextureHandle;
use crate::gpu_util;
use crate::math::Frustum;
use crate::mesh::Aabb;
use crate::particles::{ParticleBlendMode, sort_back_to_front};
use crate::trails::{
    Facing, MAX_TRAIL_POINTS_PER_FRAME, TrailBatch, TrailPoint, TrailStrip, expand_strip_with,
};

/// Largest colour component written into a vertex (half-float range).
const MAX_COLOR: f32 = 60000.0;

/// One strip vertex as the trail vertex shader reads it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct GpuTrailVertex {
    /// xyz world position, w across the strip (-0.5 … 0.5).
    pub pos_across: [f32; 4],
    pub color: [f32; 4],
    /// x along-trail texture coordinate, y textured flag.
    pub uv: [f32; 4],
    /// x soft fade distance, y lit amount.
    pub misc: [f32; 4],
}

pub(super) const TRAIL_ATTRIBUTES: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
    0 => Float32x4,
    1 => Float32x4,
    2 => Float32x4,
    3 => Float32x4
];

/// One indexed draw: a batch's strips in the index buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TrailDraw {
    pub blend: ParticleBlendMode,
    /// Valid texture handle, or `None` for the soft strip (white texture bound).
    pub texture: Option<TextureHandle>,
    pub first_index: u32,
    pub index_count: u32,
    /// Depth of the batch centre along the view direction (sort key against billboards).
    pub depth: f32,
}

/// GPU buffers and reusable storage of the trail draws.
#[derive(Debug)]
pub(super) struct TrailRenderer {
    pub sampler: wgpu::Sampler,
    pub groups: HashMap<Option<TextureHandle>, wgpu::BindGroup>,
    pub vertices: GrowBuffer,
    pub indices: GrowBuffer,
    pub gpu: Vec<GpuTrailVertex>,
    pub index_data: Vec<u32>,
    pub draws: Vec<TrailDraw>,
    scratch: Scratch,
    warned_budget: bool,
}

/// Frames with more trail points than this expand on rayon's pool (and every piece of
/// work there has at least this many points), smaller ones on the calling thread.
pub(super) const SERIAL_POINTS: usize = 4096;

/// Per-frame scratch of [`build_into`].
#[derive(Debug, Default)]
pub(super) struct Scratch {
    order: Vec<(f32, u32)>,
    jobs: Vec<StripJob>,
}

/// A strip to expand and its slots in the frame's vertices and indices.
#[derive(Clone, Copy, Debug)]
struct StripJob {
    strip: u32,
    /// First vertex slot (two per point).
    vertex: u32,
    /// First index slot (six per segment).
    index: u32,
    /// Points of the strip (drawable or not).
    points: u32,
}

/// What every strip of a batch shares.
#[derive(Clone, Copy)]
struct StripShading<'a> {
    strips: &'a [TrailStrip],
    points: &'a [TrailPoint],
    facing: Facing,
    textured: f32,
    soft: f32,
    lit: f32,
}

impl TrailRenderer {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        Self {
            sampler: gpu_util::linear_sampler(
                device,
                "trail sampler",
                wgpu::AddressMode::Repeat,
                true,
            ),
            groups: HashMap::new(),
            vertices: GrowBuffer::new(
                device,
                "trail vertices",
                wgpu::BufferUsages::VERTEX,
                64 * size_of::<GpuTrailVertex>() as u64,
            ),
            indices: GrowBuffer::new(
                device,
                "trail indices",
                wgpu::BufferUsages::INDEX,
                256 * size_of::<u32>() as u64,
            ),
            gpu: Vec::new(),
            index_data: Vec::new(),
            draws: Vec::new(),
            scratch: Scratch::default(),
            warned_budget: false,
        }
    }

    /// Forgets the bind group of a destroyed texture.
    pub(super) fn forget_texture(&mut self, texture: TextureHandle) {
        self.groups.remove(&Some(texture));
    }

    /// Clears this frame's draws.
    pub(super) fn clear(&mut self) {
        self.gpu.clear();
        self.index_data.clear();
        self.draws.clear();
    }

    /// Builds this frame's vertices, indices and draws (see [`build_into`]).
    pub(super) fn build(
        &mut self,
        input: TrailInput<'_>,
        view: &ViewInfo<'_>,
        valid_texture: &dyn Fn(TextureHandle) -> bool,
    ) {
        build_into(
            &mut BuildTargets {
                gpu: &mut self.gpu,
                indices: &mut self.index_data,
                draws: &mut self.draws,
                scratch: &mut self.scratch,
                warned_budget: &mut self.warned_budget,
            },
            input,
            view,
            valid_texture,
        );
    }
}

/// The trail data of a frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct TrailInput<'a> {
    pub batches: &'a [TrailBatch],
    pub strips: &'a [TrailStrip],
    pub points: &'a [TrailPoint],
}

/// The camera of a frame as the expansion needs it.
#[derive(Clone, Copy, Debug)]
pub(super) struct ViewInfo<'a> {
    pub eye: Vec3,
    pub forward: Vec3,
    pub perspective: bool,
    pub frustum: &'a Frustum,
}

/// The reusable storage [`build_into`] fills.
pub(super) struct BuildTargets<'a> {
    pub gpu: &'a mut Vec<GpuTrailVertex>,
    pub indices: &'a mut Vec<u32>,
    pub draws: &'a mut Vec<TrailDraw>,
    pub scratch: &'a mut Scratch,
    pub warned_budget: &'a mut bool,
}

/// Bounds of a strip's drawable points grown by half their width, if it has any.
fn strip_bounds(points: &[TrailPoint]) -> Option<Aabb> {
    let mut bounds: Option<Aabb> = None;
    for p in points.iter().filter(|p| p.is_drawable()) {
        let r = Vec3::splat(p.width.min(1.0e4) * 0.5);
        let (min, max) = (p.position - r, p.position + r);
        bounds = Some(match bounds {
            Some(b) => Aabb {
                min: b.min.min(min),
                max: b.max.max(max),
            },
            None => Aabb { min, max },
        });
    }
    bounds
}

/// Expands every visible strip of the frame into vertices and indices: strips of batches
/// outside the frustum are skipped, alpha batches draw their strips back to front, and at
/// most [`MAX_TRAIL_POINTS_PER_FRAME`] points are expanded (the rest are dropped with one
/// warning).
pub(super) fn build_into(
    t: &mut BuildTargets<'_>,
    input: TrailInput<'_>,
    view: &ViewInfo<'_>,
    valid_texture: &dyn Fn(TextureHandle) -> bool,
) {
    // The vectors keep last frame's length: slots are overwritten, so a steady frame
    // neither allocates nor clears them. They are cut to this frame's size at the end.
    let (mut vertices, mut indices) = (0usize, 0usize);
    t.draws.clear();
    let facing = if view.perspective {
        Facing::Eye(view.eye)
    } else {
        Facing::Forward(view.forward)
    };
    let mut budget_hit = false;
    for batch in input.batches {
        let strips = batch.strips(input.strips);
        let mut bounds: Option<Aabb> = None;
        for s in strips {
            if let Some(b) = strip_bounds(s.points(input.points)) {
                bounds = Some(match bounds {
                    Some(a) => Aabb {
                        min: a.min.min(b.min),
                        max: a.max.max(b.max),
                    },
                    None => b,
                });
            }
        }
        let Some(bounds) = bounds else { continue };
        if !view.frustum.intersects_aabb(&bounds) {
            continue;
        }
        // Strip order: back to front for alpha batches (by the strip's middle point).
        t.scratch.order.clear();
        t.scratch
            .order
            .extend(strips.iter().enumerate().map(|(i, s)| {
                let pts = s.points(input.points);
                let mid = pts
                    .get(pts.len() / 2)
                    .map_or(0.0, |p| (p.position - view.eye).dot(view.forward));
                (mid, i as u32)
            }));
        if batch.blend == ParticleBlendMode::Alpha {
            sort_back_to_front(&mut t.scratch.order);
        }
        let texture = batch.texture.filter(|t| valid_texture(*t));
        let (soft, lit) = batch.shading();
        let shading = StripShading {
            strips,
            points: input.points,
            facing,
            textured: if texture.is_some() { 1.0 } else { 0.0 },
            soft,
            lit,
        };
        // Slots for every strip, in draw order.
        let (first_vertex, first_index) = (vertices, indices);
        t.scratch.jobs.clear();
        for &(_, i) in &t.scratch.order {
            let n = strips[i as usize].points(input.points).len();
            if n < 2 {
                continue;
            }
            if vertices / 2 + n > MAX_TRAIL_POINTS_PER_FRAME {
                budget_hit = true;
                break;
            }
            t.scratch.jobs.push(StripJob {
                strip: i,
                vertex: vertices as u32,
                index: indices as u32,
                points: n as u32,
            });
            vertices += 2 * n;
            indices += 6 * (n - 1);
        }
        if t.gpu.len() < vertices {
            t.gpu.resize(vertices, GpuTrailVertex::default());
        }
        if t.indices.len() < indices {
            t.indices.resize(indices, 0);
        }
        let used = expand_jobs(
            &t.scratch.jobs,
            &mut t.gpu[first_vertex..vertices],
            &mut t.indices[first_index..indices],
            &shading,
        );
        if used == 0 {
            // Nothing drawable: give the slots back.
            (vertices, indices) = (first_vertex, first_index);
        } else {
            let centre = (bounds.min + bounds.max) * 0.5;
            t.draws.push(TrailDraw {
                blend: batch.blend,
                texture,
                first_index: first_index as u32,
                index_count: (indices - first_index) as u32,
                depth: (centre - view.eye).dot(view.forward),
            });
        }
        if budget_hit {
            break;
        }
    }
    t.gpu.truncate(vertices);
    t.indices.truncate(indices);
    if budget_hit && !*t.warned_budget {
        *t.warned_budget = true;
        log::warn!(
            "more than {MAX_TRAIL_POINTS_PER_FRAME} trail points in one frame; the rest are not drawn"
        );
    }
    t.draws.sort_unstable_by(|a, b| {
        b.depth
            .total_cmp(&a.depth)
            .then(a.first_index.cmp(&b.first_index))
    });
}

/// Expands `jobs` into their slots (`vertices` and `indices` start at the first job's),
/// splitting the work in halves on rayon's pool while a half has more than
/// [`SERIAL_POINTS`] points. Returns how many strips drew something.
fn expand_jobs(
    jobs: &[StripJob],
    vertices: &mut [GpuTrailVertex],
    indices: &mut [u32],
    shading: &StripShading<'_>,
) -> usize {
    let (Some(first), Some(last)) = (jobs.first(), jobs.last()) else {
        return 0;
    };
    let points = (last.vertex - first.vertex) as usize / 2 + last.points as usize;
    if jobs.len() == 1 || points <= SERIAL_POINTS {
        return jobs
            .iter()
            .filter(|job| {
                let v = (job.vertex - first.vertex) as usize;
                let i = (job.index - first.index) as usize;
                let n = job.points as usize;
                expand_job(
                    job,
                    &mut vertices[v..v + 2 * n],
                    &mut indices[i..i + 6 * (n - 1)],
                    shading,
                )
            })
            .count();
    }
    let mid = jobs.len() / 2;
    let (va, vb) = vertices.split_at_mut((jobs[mid].vertex - first.vertex) as usize);
    let (ia, ib) = indices.split_at_mut((jobs[mid].index - first.index) as usize);
    let (a, b) = rayon::join(
        || expand_jobs(&jobs[..mid], va, ia, shading),
        || expand_jobs(&jobs[mid..], vb, ib, shading),
    );
    a + b
}

/// Expands one strip into its slots: the used points' vertex pairs, then two triangles
/// per segment between them, the rest of the index slots degenerate. Whether it drew.
fn expand_job(
    job: &StripJob,
    vertices: &mut [GpuTrailVertex],
    indices: &mut [u32],
    shading: &StripShading<'_>,
) -> bool {
    let Some(strip) = shading.strips.get(job.strip as usize) else {
        indices.fill(job.vertex);
        return false;
    };
    let points = strip.points(shading.points);
    let mut k = 0usize;
    let mut write = |v: crate::trails::StripVertex| {
        let c = v
            .color
            .clamp(glam::Vec4::ZERO, glam::Vec4::splat(MAX_COLOR));
        if let Some(slot) = vertices.get_mut(k) {
            *slot = GpuTrailVertex {
                pos_across: [v.position.x, v.position.y, v.position.z, v.across],
                color: c.to_array(),
                uv: [v.u, shading.textured, 0.0, 0.0],
                misc: [shading.soft, shading.lit, 0.0, 0.0],
            };
        }
        k += 1;
    };
    let used = expand_strip_with(points, shading.facing, |left, right| {
        write(left);
        write(right);
    });
    let segments = if used >= 2 { used - 1 } else { 0 };
    let base = job.vertex;
    for (s, tri) in indices.as_chunks_mut::<6>().0.iter_mut().enumerate() {
        if s < segments {
            let b = base + 2 * s as u32;
            let (l0, r0, l1, r1) = (b, b + 1, b + 2, b + 3);
            tri.copy_from_slice(&[l0, r0, r1, l0, r1, l1]);
        } else {
            tri.fill(base);
        }
    }
    segments > 0
}

#[cfg(test)]
mod tests {
    use glam::Vec4;

    use super::*;

    fn frustum() -> Frustum {
        let camera = crate::frame::CameraDesc::look_at(
            Vec3::new(0.0, 0.0, 10.0),
            Vec3::ZERO,
            1.0,
            0.1,
            100.0,
        );
        Frustum::from_view_proj(&(camera.projection(1.0) * camera.view))
    }

    fn line(z: f32) -> [TrailPoint; 3] {
        [-1.0, 0.0, 1.0].map(|x| TrailPoint {
            position: Vec3::new(x, 0.0, z),
            width: 0.2,
            color: Vec4::ONE,
            u: (x + 1.0) * 0.5,
        })
    }

    /// What the CPU expansion costs, against what a GPU expansion would still do on the
    /// CPU (copy the points into an upload buffer): `cargo test --release -p ember-renderer
    /// --lib trail_expansion_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "performance report"]
    fn trail_expansion_cost() {
        for (trails, per) in [(64usize, 32usize), (1024, 32), (4096, 32), (16384, 32)] {
            let mut points = Vec::with_capacity(trails * per);
            let mut strips = Vec::with_capacity(trails);
            for t in 0..trails {
                let first = points.len() as u32;
                let a = t as f32 * 0.37;
                for i in 0..per {
                    let f = i as f32 / per as f32;
                    points.push(TrailPoint {
                        position: Vec3::new(
                            (a + f * 3.0).sin() * 3.0,
                            f * 2.0 - 1.0,
                            (a + f * 3.0).cos() * 3.0,
                        ),
                        width: 0.1 * (1.0 - f),
                        color: Vec4::new(1.0, 0.6, 0.2, 1.0 - f),
                        u: f,
                    });
                }
                strips.push(TrailStrip {
                    first,
                    count: per as u32,
                });
            }
            let batches = [TrailBatch {
                texture: None,
                blend: ParticleBlendMode::Alpha,
                first: 0,
                count: strips.len() as u32,
                soft_distance: 0.0,
                lit: 0.0,
            }];
            let n = points.len();
            let reps = (2_000_000 / n).clamp(5, 200);
            let f = frustum();
            let (mut gpu, mut indices, mut draws, mut scratch, mut warned) = (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Scratch::default(),
                false,
            );
            let mut run = || {
                build_into(
                    &mut BuildTargets {
                        gpu: &mut gpu,
                        indices: &mut indices,
                        draws: &mut draws,
                        scratch: &mut scratch,
                        warned_budget: &mut warned,
                    },
                    TrailInput {
                        batches: &batches,
                        strips: &strips,
                        points: &points,
                    },
                    &ViewInfo {
                        eye: Vec3::new(0.0, 0.0, 10.0),
                        forward: Vec3::NEG_Z,
                        perspective: true,
                        frustum: &f,
                    },
                    &|_| true,
                );
            };
            run();
            let start = std::time::Instant::now();
            for _ in 0..reps {
                run();
            }
            let build = start.elapsed().as_secs_f64() / reps as f64;
            let bytes = size_of_val(gpu.as_slice()) + size_of_val(indices.as_slice());
            // The upload's staging copy, and what a GPU expansion would upload instead
            // (the points as they are).
            let mut staging = vec![0u8; bytes];
            let start = std::time::Instant::now();
            for _ in 0..reps {
                staging[..size_of_val(gpu.as_slice())].copy_from_slice(bytemuck::cast_slice(&gpu));
                std::hint::black_box(&staging);
            }
            let copy = start.elapsed().as_secs_f64() / reps as f64;
            let raw: Vec<[f32; 9]> = points
                .iter()
                .map(|p| {
                    let c = p.color;
                    [
                        p.position.x,
                        p.position.y,
                        p.position.z,
                        p.width,
                        c.x,
                        c.y,
                        c.z,
                        c.w,
                        p.u,
                    ]
                })
                .collect();
            let start = std::time::Instant::now();
            for _ in 0..reps {
                let mut out: Vec<[f32; 9]> = Vec::with_capacity(raw.len());
                out.extend_from_slice(&raw);
                std::hint::black_box(&out);
            }
            let points_copy = start.elapsed().as_secs_f64() / reps as f64;
            eprintln!(
                "{trails:>6} trails x {per} = {n:>7} points: expand {:>7.3} ms ({:>5.1} ns/pt), \
                 {:.1} MB vertices+indices (copy {:.3} ms); points only {:.1} MB (copy {:.3} ms)",
                build * 1e3,
                build * 1e9 / n as f64,
                bytes as f64 / 1e6,
                copy * 1e3,
                (raw.len() * 36) as f64 / 1e6,
                points_copy * 1e3,
            );
        }
    }

    fn build(
        batches: &[TrailBatch],
        strips: &[TrailStrip],
        points: &[TrailPoint],
    ) -> (Vec<GpuTrailVertex>, Vec<u32>, Vec<TrailDraw>) {
        let (mut gpu, mut indices, mut draws, mut scratch, mut warned) = (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Scratch::default(),
            false,
        );
        let f = frustum();
        build_into(
            &mut BuildTargets {
                gpu: &mut gpu,
                indices: &mut indices,
                draws: &mut draws,
                scratch: &mut scratch,
                warned_budget: &mut warned,
            },
            TrailInput {
                batches,
                strips,
                points,
            },
            &ViewInfo {
                eye: Vec3::new(0.0, 0.0, 10.0),
                forward: Vec3::NEG_Z,
                perspective: true,
                frustum: &f,
            },
            &|_| true,
        );
        (gpu, indices, draws)
    }

    /// Many wavy strips (some with repeated or broken points) in one additive batch.
    fn many_strips(
        trails: usize,
        per: usize,
    ) -> (Vec<TrailBatch>, Vec<TrailStrip>, Vec<TrailPoint>) {
        let mut points = Vec::new();
        let mut strips = Vec::new();
        for t in 0..trails {
            let first = points.len() as u32;
            for i in 0..per {
                let f = i as f32 / per as f32;
                let mut p = TrailPoint {
                    position: Vec3::new(
                        (t as f32 * 0.3 + f * 4.0).sin(),
                        f * 2.0 - 1.0,
                        -((t % 7) as f32),
                    ),
                    width: 0.1,
                    color: Vec4::new(1.0, 0.5, 0.2, 1.0 - f),
                    u: f,
                };
                if t % 5 == 1 && i % 4 == 2 {
                    // A repeat of the previous point: skipped, leaving unused slots.
                    p.position = points
                        .last()
                        .map_or(p.position, |q: &TrailPoint| q.position);
                }
                if t % 11 == 3 && i > 0 {
                    // Broken after its first point: draws nothing.
                    p.color = Vec4::splat(f32::NAN);
                }
                points.push(p);
            }
            strips.push(TrailStrip {
                first,
                count: per as u32,
            });
        }
        let batch = TrailBatch {
            blend: ParticleBlendMode::Additive,
            count: strips.len() as u32,
            ..TrailBatch::default()
        };
        (vec![batch], strips, points)
    }

    #[test]
    fn parallel_expansion_matches_each_strip_expanded_alone() {
        // Over SERIAL_POINTS, so the work is split across rayon's pool.
        let (batches, strips, points) = many_strips(400, 24);
        assert!(points.len() > 2 * SERIAL_POINTS);
        let (gpu, indices, draws) = build(&batches, &strips, &points);
        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].index_count as usize, indices.len());
        assert_eq!(gpu.len(), 2 * points.len(), "two slots per point");
        assert!(indices.iter().all(|i| (*i as usize) < gpu.len()));
        // Additive batches keep strip order: strip k owns slots k * 2 * 24.., and its
        // used vertex pairs and triangles are what expand_strip and strip_indices give.
        let eye = Facing::Eye(Vec3::new(0.0, 0.0, 10.0));
        let mut degenerate = 0;
        for (k, s) in strips.iter().enumerate() {
            let mut expected = Vec::new();
            let used = crate::trails::expand_strip(s.points(&points), eye, &mut expected);
            let base = (k * 48) as u32;
            for (v, e) in gpu[base as usize..].iter().zip(&expected) {
                assert_eq!(
                    v.pos_across,
                    [e.position.x, e.position.y, e.position.z, e.across],
                    "strip {k}"
                );
                assert_eq!(v.color, e.color.to_array());
            }
            let mut tris = Vec::new();
            crate::trails::strip_indices(base, used, &mut tris);
            let slots = &indices[k * 23 * 6..(k + 1) * 23 * 6];
            assert_eq!(&slots[..tris.len()], tris.as_slice(), "strip {k}");
            assert!(
                slots[tris.len()..].iter().all(|i| *i == base),
                "strip {k} pads"
            );
            degenerate += slots.len() - tris.len();
        }
        assert!(
            degenerate > 0,
            "repeats and broken strips leave degenerate slots"
        );
        // The same frame again gives the same bits (no dependence on scheduling).
        assert_eq!(build(&batches, &strips, &points).1, indices);
    }

    #[test]
    fn steady_frames_reuse_their_storage_and_shrinking_frames_cut_it() {
        let (batches, strips, points) = many_strips(300, 16);
        let f = frustum();
        let (mut gpu, mut indices, mut draws, mut scratch, mut warned) = (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Scratch::default(),
            false,
        );
        let mut run =
            |strips: &[TrailStrip], gpu: &mut Vec<GpuTrailVertex>, indices: &mut Vec<u32>| {
                build_into(
                    &mut BuildTargets {
                        gpu,
                        indices,
                        draws: &mut draws,
                        scratch: &mut scratch,
                        warned_budget: &mut warned,
                    },
                    TrailInput {
                        batches: &batches,
                        strips,
                        points: &points,
                    },
                    &ViewInfo {
                        eye: Vec3::new(0.0, 0.0, 10.0),
                        forward: Vec3::NEG_Z,
                        perspective: true,
                        frustum: &f,
                    },
                    &|_| true,
                );
            };
        run(&strips, &mut gpu, &mut indices);
        let (len, ptr) = (gpu.len(), gpu.as_ptr());
        run(&strips, &mut gpu, &mut indices);
        assert_eq!(
            (gpu.len(), gpu.as_ptr()),
            (len, ptr),
            "steady: same storage"
        );
        // Fewer strips: the vectors are cut to the frame (the batch count clips them).
        run(&strips[..10], &mut gpu, &mut indices);
        assert_eq!(gpu.len(), 10 * 2 * 16);
        assert_eq!(indices.len(), 10 * 15 * 6);
    }

    #[test]
    fn alpha_strips_sort_back_to_front_and_index_their_vertices() {
        let mut points = Vec::new();
        points.extend(line(2.0));
        points.extend(line(-3.0));
        let strips = [
            TrailStrip { first: 0, count: 3 },
            TrailStrip { first: 3, count: 3 },
        ];
        let batch = TrailBatch {
            blend: ParticleBlendMode::Alpha,
            count: 2,
            soft_distance: 0.5,
            ..TrailBatch::default()
        };
        let (gpu, indices, draws) = build(&[batch], &strips, &points);
        assert_eq!(gpu.len(), 12);
        assert_eq!(indices.len(), 24);
        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].index_count, 24);
        assert_eq!(gpu[0].pos_across[2], -3.0, "the far strip first");
        assert_eq!(gpu[0].misc[..2], [0.5, 0.0]);
        assert_eq!(gpu[0].uv[1], 0.0, "untextured: soft strip");
        assert!(indices.iter().all(|i| (*i as usize) < gpu.len()));
    }

    #[test]
    fn culled_empty_and_bad_batches_draw_nothing() {
        let behind = line(50.0);
        let strips = [TrailStrip { first: 0, count: 3 }];
        let (gpu, _, draws) = build(
            &[TrailBatch {
                count: 1,
                ..TrailBatch::default()
            }],
            &strips,
            &behind,
        );
        assert!(gpu.is_empty() && draws.is_empty(), "behind the camera");
        let mut bad = line(0.0);
        for p in &mut bad[1..] {
            p.color = Vec4::splat(f32::NAN);
        }
        let (gpu, _, draws) = build(
            &[TrailBatch {
                count: 5,
                first: 0,
                ..TrailBatch::default()
            }],
            &strips,
            &bad,
        );
        assert!(gpu.is_empty() && draws.is_empty(), "one usable point");
        let mut hot = line(0.0);
        hot[0].color = Vec4::new(1e9, -1.0, 0.5, 1.0);
        let (gpu, _, _) = build(
            &[TrailBatch {
                count: 1,
                ..TrailBatch::default()
            }],
            &strips,
            &hot,
        );
        assert_eq!(gpu[0].color, [MAX_COLOR, 0.0, 0.5, 1.0]);
    }
}
