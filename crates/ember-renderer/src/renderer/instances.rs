//! Instanced mesh batches ([`crate::InstanceBatch`]): mesh particles.
//!
//! **Why a path of their own.** As ordinary [`crate::DrawItem`]s, every particle was a draw
//! the CPU resolved on its own: a material comparison and hash (each particle's tint makes
//! its material differ from its neighbour's), a culling test, a sort key, a shadow-cache
//! hash and a sort of thousands of items per view and cascade. A batch resolves its mesh,
//! material, custom shader and pipeline state once, then writes each instance's packed
//! draw data (matrices and tinted base colour, everything else copied from a template)
//! straight into the frame's draw buffer behind the ordinary draws, in one tight loop. The
//! batch is culled, sorted and shadow-cast as one item covering its run of consecutive
//! draws ([`crate::uniforms::SortItem::count`]), so it is one instanced call per pass.
//!
//! Instance draws are written again every frame (particles move every frame); the ordinary
//! draws in front of them keep their retained preparation.

use glam::Vec4;

use super::{Renderer, Scratch};
use crate::frame::{AlphaMode, DrawItem, FrameDesc};
use crate::math::Frustum;
use crate::mesh::Aabb;
use crate::uniforms::{GpuDraw, SortItem};

/// Most mesh instances drawn per frame (the rest are dropped with one warning): their
/// packed draw data is 320 bytes each, written and uploaded every frame.
pub const MAX_FRAME_MESH_INSTANCES: usize = 1 << 17;

/// What the view half of the frame needs from the instance batches.
pub(super) struct InstanceView<'a> {
    pub frustum: &'a Frustum,
    pub position: glam::Vec3,
    pub collect_casters: bool,
    pub samples: u32,
}

impl Renderer {
    /// Writes the draws of the frame's instance batches behind the ordinary ones in
    /// `scratch.draws` and adds the visible batches to the view lists (and every caster to
    /// the shadow casters). `scratch.draws` must hold exactly the ordinary draws.
    pub(super) fn collect_instances(
        &mut self,
        frame: &FrameDesc<'_>,
        view: &InstanceView<'_>,
        scratch: &mut Scratch,
    ) {
        let first_draw = scratch.draws.len();
        // The draw buffer is bound whole: stay well inside the storage binding limit.
        let budget = MAX_FRAME_MESH_INSTANCES
            .min((self.max_storage_binding / size_of::<GpuDraw>() / 2).saturating_sub(first_draw));
        let mut dropped = false;
        let wireframe = frame.debug_view == crate::frame::DebugView::Wireframe;
        for batch in frame.instance_batches {
            let start = (batch.first as usize).min(frame.mesh_instances.len());
            let end = start
                .saturating_add(batch.count as usize)
                .min(frame.mesh_instances.len());
            let room = budget.saturating_sub(scratch.draws.len() - first_draw);
            let end = if end - start > room {
                dropped = true;
                start + room
            } else {
                end
            };
            if start == end {
                continue;
            }
            let Some((mesh, aabb)) = self
                .meshes
                .get(batch.mesh.index, batch.mesh.generation)
                .filter(|m| m.index_count > 0)
                .and_then(|m| Some((m, m.aabb?)))
            else {
                continue;
            };
            let closed = mesh.closed;
            // Hidden while its custom pipelines build (see `custom_shader_key`).
            let Some((shader, padding)) =
                self.custom_shader_key(batch.material.custom.as_ref(), false, view.samples)
            else {
                continue;
            };
            let material = Self::material_index(
                scratch,
                &batch.material,
                self.shader_texture_key(&batch.material, shader),
            );
            let template = GpuDraw::new(&DrawItem {
                mesh: batch.mesh,
                material: batch.material,
                transform: glam::Mat4::IDENTITY,
                cast_shadows: batch.cast_shadows,
                single_sided_shadows: false,
                decal_layers: batch.decal_layers,
                deform: None,
                fade: 0.0,
                lod: crate::frame::DrawLod::ALL,
                lightmap: None,
            });
            let base = Vec4::from_array(template.base_color);
            let draw = scratch.draws.len() as u32;
            let mut bounds: Option<Aabb> = None;
            for instance in &frame.mesh_instances[start..end] {
                if !instance.transform.is_finite() {
                    continue;
                }
                let tint = Vec4::from_array(instance.color.to_array().map(|c| {
                    if c.is_finite() {
                        c.clamp(0.0, 1.0)
                    } else {
                        1.0
                    }
                }));
                let (model, normal_matrix) = GpuDraw::matrices(&instance.transform);
                scratch.draws.push(GpuDraw {
                    model,
                    normal_matrix,
                    base_color: (base * tint).to_array(),
                    ..template
                });
                let world = aabb.transformed(&instance.transform);
                bounds = Some(bounds.map_or(world, |b| b.union(&world)));
            }
            let Some(mut world) = bounds else { continue };
            if padding > 0.0 {
                world = Aabb {
                    min: world.min - glam::Vec3::splat(padding),
                    max: world.max + glam::Vec3::splat(padding),
                };
            }
            let count = scratch.draws.len() as u32 - draw;
            let blend = batch.material.alpha_mode == AlphaMode::Blend;
            let masked = matches!(batch.material.alpha_mode, AlphaMode::Mask(_));
            let sort = SortItem {
                double_sided: batch.material.double_sided || self.gi.is_capturing(),
                mirrored: false,
                masked,
                deformed: false,
                shader,
                material,
                mesh: batch.mesh.index as usize,
                draw,
                count,
            };
            if view.frustum.intersects_aabb(&world) {
                if wireframe {
                    scratch.drawn_meshes.push(sort.mesh);
                }
                if blend {
                    let distance = (world.center() - view.position).length_squared();
                    scratch.transparent.push((distance, sort));
                } else {
                    scratch.visible.push(sort);
                }
            }
            if view.collect_casters && batch.cast_shadows && !blend {
                // Like an ordinary caster (see `prepare_draw`); instances move every frame,
                // so their shadow tiles are never reused (no content hash).
                let closed = closed && !masked && shader == 0;
                let caster = SortItem {
                    double_sided: !closed,
                    mirrored: false,
                    material: if masked || shader != 0 { material } else { 0 },
                    ..sort
                };
                scratch.casters.push((caster, world, None));
            }
        }
        scratch.instanced = (first_draw as u32, scratch.draws.len() as u32);
        if dropped && !self.warned_instances {
            self.warned_instances = true;
            log::warn!("more than {budget} mesh instances in one frame; the rest are not drawn");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frame_budget_fits_the_default_storage_binding_limit() {
        let limit = wgpu::Limits::default().max_storage_buffer_binding_size as usize;
        assert!(MAX_FRAME_MESH_INSTANCES * size_of::<GpuDraw>() <= limit / 2);
    }
}
