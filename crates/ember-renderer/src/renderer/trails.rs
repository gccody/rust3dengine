//! Particle trails and ribbons on the GPU: the per-frame strip expansion and upload
//! (validation, frustum culling, back-to-front sorting of alpha strips) and the indexed
//! draws, recorded in the particle pass between the billboards by depth.
//!
//! Trails share the particle shader module (`trails.wgsl` follows `particles.wgsl`) and
//! its pipeline layout: the same view, lighting and scene-depth groups, and a texture group
//! of the particle layout whose sampler repeats, so a tiled trail texture wraps along the
//! trail. All storage is reused between frames, so steady trails do not allocate.

use std::collections::HashMap;

use glam::Vec3;

use super::GrowBuffer;
use crate::frame::TextureHandle;
use crate::gpu_util;
use crate::math::Frustum;
use crate::mesh::Aabb;
use crate::particles::{ParticleBlendMode, sort_back_to_front};
use crate::trails::{
    Facing, MAX_TRAIL_POINTS_PER_FRAME, StripVertex, TrailBatch, TrailPoint, TrailStrip,
    expand_strip, strip_indices,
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

/// Per-frame scratch of [`build_into`].
#[derive(Debug, Default)]
pub(super) struct Scratch {
    strip: Vec<StripVertex>,
    order: Vec<(f32, u32)>,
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
    t.gpu.clear();
    t.indices.clear();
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
        let textured = if texture.is_some() { 1.0 } else { 0.0 };
        let (soft, lit) = batch.shading();
        let first_index = t.indices.len() as u32;
        for k in 0..t.scratch.order.len() {
            let strip = strips[t.scratch.order[k].1 as usize];
            let points = strip.points(input.points);
            if t.gpu.len() / 2 + points.len() > MAX_TRAIL_POINTS_PER_FRAME {
                budget_hit = true;
                break;
            }
            t.scratch.strip.clear();
            let used = expand_strip(points, facing, &mut t.scratch.strip);
            if used < 2 {
                continue;
            }
            let base = t.gpu.len() as u32;
            for v in &t.scratch.strip {
                let c = v
                    .color
                    .clamp(glam::Vec4::ZERO, glam::Vec4::splat(MAX_COLOR));
                t.gpu.push(GpuTrailVertex {
                    pos_across: [v.position.x, v.position.y, v.position.z, v.across],
                    color: c.to_array(),
                    uv: [v.u, textured, 0.0, 0.0],
                    misc: [soft, lit, 0.0, 0.0],
                });
            }
            strip_indices(base, used, t.indices);
        }
        let index_count = t.indices.len() as u32 - first_index;
        if index_count > 0 {
            let centre = (bounds.min + bounds.max) * 0.5;
            t.draws.push(TrailDraw {
                blend: batch.blend,
                texture,
                first_index,
                index_count,
                depth: (centre - view.eye).dot(view.forward),
            });
        }
        if budget_hit {
            break;
        }
    }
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
