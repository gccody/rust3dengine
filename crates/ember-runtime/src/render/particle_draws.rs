//! Render bridge for mesh particles and particle trails.
//!
//! Billboards are extracted by [`crate::particles::extract`]; the two other ways an emitter
//! can draw live here so `render.rs` only calls in. Mesh particles become ordinary
//! [`DrawItem`]s (so they are lit, shadowed, fogged and batched like any mesh), each with the
//! emitter's material tinted by the particle's colour. Trails are handed to the renderer's
//! trail pass as point strips.

use ember_core::assets::AssetSource;
use ember_core::glam::{Mat4, Vec4};
use ember_core::{EntityId, Material, MeshSource, ParticleEmitter, World};
use ember_renderer::{DrawItem, GpuContext, MaterialParams, MeshHandle};

use super::SceneRenderer;
use crate::particle_meshes::MeshInstance;

/// Largest emission multiplier a mesh particle's intensity applies (matches the billboard
/// colour clamp's order of magnitude).
const MAX_EMISSIVE_STRENGTH: f32 = 1.0e4;

/// The material of a mesh particle: the emitter's base `material` tinted by the particle.
fn tinted(material: &MaterialParams, instance: &MeshInstance, intensity: f32) -> MaterialParams {
    let tint = instance.color.clamp(Vec4::ZERO, Vec4::ONE);
    MaterialParams {
        base_color: material.base_color * tint,
        emissive_strength: (material.emissive_strength * intensity)
            .clamp(0.0, MAX_EMISSIVE_STRENGTH),
        ..*material
    }
}

impl SceneRenderer {
    /// Appends the mesh particles of `world` to the frame's draws and extracts its particle
    /// trails. `transform_of` gives an entity's drawn world matrix.
    pub(super) fn extract_particle_draws(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        transform_of: &dyn Fn(EntityId) -> Mat4,
    ) {
        let mut meshes = std::mem::take(&mut self.mesh_particles);
        crate::particle_meshes::extract(world, &mut meshes, transform_of);
        for emitter in &meshes.emitters {
            let Some(e) = world.get::<ParticleEmitter>(emitter.id) else {
                continue;
            };
            let Some(mesh) = &e.mesh else { continue };
            let instances = &meshes.instances[emitter.first..emitter.first + emitter.count];
            self.push_particle_meshes(
                ctx,
                assets,
                &e,
                &mesh.mesh,
                mesh.material.as_deref(),
                mesh.cast_shadows,
                instances,
            );
        }
        self.mesh_particles = meshes;

        let mut trails = std::mem::take(&mut self.trails);
        crate::particle_trails::extract(world, &mut trails, transform_of, &mut |path| {
            self.particle_texture(ctx, assets, path)
        });
        self.trails = trails;
    }

    /// The draws of one mesh emitter's particles.
    #[allow(clippy::too_many_arguments)]
    fn push_particle_meshes(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        e: &ParticleEmitter,
        mesh: &MeshSource,
        material_path: Option<&str>,
        cast_shadows: bool,
        instances: &[MeshInstance],
    ) {
        let intensity = e.intensity_clamped();
        let asset = material_path
            .filter(|p| !p.is_empty())
            .and_then(|p| self.material_asset(assets, p));
        let asset = asset.map(|m| self.material(ctx, assets, &m));
        let push = |draws: &mut Vec<DrawItem>, mesh: MeshHandle, material: &MaterialParams| {
            draws.extend(instances.iter().map(|i| DrawItem {
                mesh,
                material: tinted(material, i, intensity),
                transform: i.transform,
                cast_shadows,
                single_sided_shadows: false,
                decal_layers: ember_renderer::DEFAULT_DECAL_LAYERS,
                deform: None,
            }));
        };
        match mesh {
            MeshSource::Primitive(p) => {
                let handle = self.primitive(ctx, *p);
                let material = match asset {
                    Some(m) => m,
                    None => self.material(ctx, assets, &Material::default()),
                };
                push(&mut self.draws, handle, &material);
            }
            MeshSource::Gltf { path, node } => {
                let Some(model) = self.model(ctx, assets, path) else {
                    return;
                };
                let Some(n) = model.nodes.get(*node) else {
                    return;
                };
                for (handle, own) in &n.primitives {
                    push(&mut self.draws, *handle, asset.as_ref().unwrap_or(own));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ember_core::glam::Vec3;

    use super::*;

    #[test]
    fn particles_tint_the_base_colour_and_scale_the_glow() {
        let material = MaterialParams {
            base_color: Vec4::new(0.5, 1.0, 1.0, 1.0),
            emissive: Vec3::ONE,
            emissive_strength: 2.0,
            ..MaterialParams::default()
        };
        let instance = MeshInstance {
            transform: Mat4::IDENTITY,
            color: Vec4::new(2.0, 0.5, -1.0, 0.25),
        };
        let m = tinted(&material, &instance, 3.0);
        assert_eq!(
            m.base_color,
            Vec4::new(0.5, 0.5, 0.0, 0.25),
            "the tint is clamped to [0, 1]"
        );
        assert_eq!(m.emissive_strength, 6.0);
        assert_eq!(m.roughness, material.roughness);
        assert!(tinted(&material, &instance, f32::MAX).emissive_strength <= MAX_EMISSIVE_STRENGTH);
    }
}
