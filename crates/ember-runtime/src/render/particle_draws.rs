//! Render bridge for mesh particles and particle trails.
//!
//! Billboards are extracted by [`crate::particles::extract`]; the two other ways an emitter
//! can draw live here so `render.rs` only calls in. Mesh particles become
//! [`InstanceBatch`]es: one per emitter and mesh primitive, all primitives of an emitter
//! sharing its run of instances (transform and tint per particle), so the renderer draws
//! each with one instanced call and lights, shadows and fogs them like any mesh. Trails are
//! handed to the renderer's trail pass as point strips.

use ember_core::assets::AssetSource;
use ember_core::glam::Mat4;
use ember_core::{EntityId, Material, MeshSource, ParticleEmitter, World};
use ember_renderer::{GpuContext, InstanceBatch, MaterialParams};

use super::SceneRenderer;

/// Largest emission multiplier a mesh particle's intensity applies (matches the billboard
/// colour clamp's order of magnitude).
const MAX_EMISSIVE_STRENGTH: f32 = 1.0e4;

/// The material of an emitter's mesh particles: `material` with its emission scaled by the
/// emitter's intensity (the base colour is tinted per particle by the renderer).
fn glowing(material: &MaterialParams, intensity: f32) -> MaterialParams {
    MaterialParams {
        emissive_strength: (material.emissive_strength * intensity)
            .clamp(0.0, MAX_EMISSIVE_STRENGTH),
        ..*material
    }
}

impl SceneRenderer {
    /// Turns the mesh particles of `world` into the frame's instance batches and extracts
    /// its particle trails. `transform_of` gives an entity's drawn world matrix.
    pub(super) fn extract_particle_draws(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        transform_of: &dyn Fn(EntityId) -> Mat4,
    ) {
        let mut meshes = std::mem::take(&mut self.mesh_particles);
        crate::particle_meshes::extract(world, &mut meshes, transform_of);
        self.instance_batches.clear();
        for emitter in &meshes.emitters {
            if !self.shown(emitter.id) {
                continue;
            }
            let Some(e) = world.get::<ParticleEmitter>(emitter.id) else {
                continue;
            };
            let Some(mesh) = e.active_mesh() else {
                continue;
            };
            let range = ParticleRange {
                first: emitter.first as u32,
                count: emitter.count as u32,
            };
            self.push_particle_meshes(
                ctx,
                assets,
                &e,
                &mesh.mesh,
                mesh.material.as_deref(),
                mesh.cast_shadows,
                range,
            );
        }
        self.mesh_particles = meshes;

        let mut trails = std::mem::take(&mut self.trails);
        trails.only = self.live_isolation();
        crate::particle_trails::extract(world, &mut trails, transform_of, &mut |path| {
            self.particle_texture(ctx, assets, path)
        });
        self.trails = trails;
    }

    /// The instance batches of one mesh emitter's particles (`range` of the extracted
    /// instances).
    #[allow(clippy::too_many_arguments)]
    fn push_particle_meshes(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        e: &ParticleEmitter,
        mesh: &MeshSource,
        material_path: Option<&str>,
        cast_shadows: bool,
        range: ParticleRange,
    ) {
        let intensity = e.intensity_clamped();
        let asset = material_path
            .filter(|p| !p.is_empty())
            .and_then(|p| self.material_asset(assets, p));
        let asset = asset.map(|m| self.material(ctx, assets, &m));
        let batch = |mesh, material: &MaterialParams| InstanceBatch {
            mesh,
            material: glowing(material, intensity),
            cast_shadows,
            decal_layers: ember_renderer::DEFAULT_DECAL_LAYERS,
            first: range.first,
            count: range.count,
        };
        match mesh {
            MeshSource::Primitive(p) => {
                let handle = self.primitive(ctx, *p);
                let material = match asset {
                    Some(m) => m,
                    None => self.material(ctx, assets, &Material::default()),
                };
                self.instance_batches.push(batch(handle, &material));
            }
            MeshSource::Generated(m) => {
                let material = match asset {
                    Some(m) => m,
                    None => self.material(ctx, assets, &Material::default()),
                };
                let handle = self.generated(ctx, m);
                self.instance_batches.push(batch(handle, &material));
            }
            MeshSource::Editable(m) => {
                let material = match asset {
                    Some(m) => m,
                    None => self.material(ctx, assets, &Material::default()),
                };
                for (_, handle) in self.editable(ctx, m) {
                    self.instance_batches.push(batch(handle, &material));
                }
            }
            MeshSource::Gltf { path, node } => {
                let Some(model) = self.model(ctx, assets, path) else {
                    return;
                };
                let Some(n) = model.nodes.get(*node) else {
                    return;
                };
                for (handle, own) in &n.primitives {
                    self.instance_batches
                        .push(batch(*handle, asset.as_ref().unwrap_or(own)));
                }
            }
        }
    }
}

/// A run of the extracted mesh particle instances.
#[derive(Clone, Copy, Debug)]
struct ParticleRange {
    first: u32,
    count: u32,
}

#[cfg(test)]
mod tests {
    use ember_core::glam::{Vec3, Vec4};

    use super::*;

    #[test]
    fn intensity_scales_the_glow_only() {
        let material = MaterialParams {
            base_color: Vec4::new(0.5, 1.0, 1.0, 1.0),
            emissive: Vec3::ONE,
            emissive_strength: 2.0,
            ..MaterialParams::default()
        };
        let m = glowing(&material, 3.0);
        assert_eq!(
            m.base_color, material.base_color,
            "tinted per instance instead"
        );
        assert_eq!(m.emissive_strength, 6.0);
        assert_eq!(m.roughness, material.roughness);
        assert!(glowing(&material, f32::MAX).emissive_strength <= MAX_EMISSIVE_STRENGTH);
    }
}
