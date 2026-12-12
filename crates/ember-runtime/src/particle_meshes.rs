//! Mesh particles: the world transforms and colours of the particles of emitters drawn as
//! meshes ([`ember_core::ParticleMesh`]).
//!
//! Billboards cannot show debris, leaves or shards turning in 3D, so such emitters draw a
//! mesh per particle instead. Each emitter's instances go to the renderer as one
//! [`ember_renderer::InstanceBatch`] over this frame's instance buffer, which gives them
//! the same lighting, shadows, fog and materials as any mesh renderer in one instanced
//! call per pass. This module only computes where each particle's mesh goes and its tint,
//! so it is tested without a GPU.
//!
//! The CPU still writes every instance's draw data each frame (about 0.1 ms per
//! thousand), so at most [`MAX_MESH_PARTICLES`] per emitter are drawn each frame, and the
//! inspector warns above [`ember_core::particles::RECOMMENDED_MESH_PARTICLES`].
//!
//! A particle's size scales the mesh uniformly (a size of 1 draws the mesh at its own
//! size). Orientation follows [`MeshParticleAlign`]: a random axis per particle turned by
//! the particle's rotation and spin, or the mesh's forward (-Z) along the velocity rolled
//! by the rotation. Local-space emitters place their meshes with the emitter's drawn
//! position and rotation (not its scale, like billboards).

use ember_core::glam::{Mat4, Quat, Vec3};
use ember_core::particle_modules::LifeView;
use ember_core::particles::{
    MAX_MESH_PARTICLES, MeshParticleAlign, ParticleEmitter, SimulationSpace,
};
use ember_core::{EntityId, World, world::Uid};

use crate::particles::{Particle, ParticleState};

/// One mesh particle of this frame: its world matrix and the tint of the material's base
/// colour (start colour × colour over lifetime, alpha included; the emitter's intensity
/// scales the material's emission instead, since a base colour above 1 is not a surface
/// colour). The renderer's instance type, so the extraction is drawn as it is.
pub use ember_renderer::MeshInstance;

/// The mesh particles of one emitter: `instances[first .. first + count]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeshEmitter {
    /// The emitter entity (its [`ParticleEmitter::mesh`] says what to draw).
    pub id: EntityId,
    /// First instance.
    pub first: usize,
    /// Number of instances.
    pub count: usize,
}

/// Reusable buffers for [`extract`].
#[derive(Debug, Default)]
pub struct MeshExtraction {
    ids: Vec<EntityId>,
    /// This frame's mesh emitters (ascending entity id).
    pub emitters: Vec<MeshEmitter>,
    /// Their instances.
    pub instances: Vec<MeshInstance>,
}

/// The rotation of a mesh particle in its particles' space.
fn orientation(align: MeshParticleAlign, p: &Particle) -> Quat {
    let roll = if p.rotation.is_finite() {
        p.rotation
    } else {
        0.0
    };
    match align {
        MeshParticleAlign::Random => {
            let axis = p.axis.try_normalize().unwrap_or(Vec3::Y);
            Quat::from_axis_angle(axis, roll)
        }
        MeshParticleAlign::Velocity => {
            let aim = match p.velocity.try_normalize() {
                Some(dir) => Quat::from_rotation_arc(Vec3::NEG_Z, dir),
                None => Quat::IDENTITY,
            };
            aim * Quat::from_rotation_z(roll)
        }
    }
}

/// The world matrix and tint of particle `p` of an emitter whose running over-life curves
/// are `life` ([`ParticleEmitter::life_view`]); `local` is the emitter's drawn matrix for
/// local-space emitters.
#[must_use]
pub fn instance(
    life: &LifeView<'_>,
    p: &Particle,
    align: MeshParticleAlign,
    local: Option<Mat4>,
) -> MeshInstance {
    let t = p.t();
    let size = (p.size * life.size(t)).max(0.0);
    let color = p.color * life.color(t);
    let mut rotation = orientation(align, p);
    let mut position = p.position;
    if let Some(m) = local {
        let (_, emitter_rotation, _) = m.to_scale_rotation_translation();
        let emitter_rotation = if emitter_rotation.is_finite() {
            emitter_rotation.normalize()
        } else {
            Quat::IDENTITY
        };
        position = m.transform_point3(position);
        rotation = emitter_rotation * rotation;
    }
    MeshInstance {
        transform: Mat4::from_scale_rotation_translation(Vec3::splat(size), rotation, position),
        color,
    }
}

/// Collects the mesh particles of every active emitter of `world` drawn as meshes
/// (ascending entity id). `transform_of` gives an entity's drawn world matrix.
pub fn extract(world: &World, out: &mut MeshExtraction, transform_of: &dyn Fn(EntityId) -> Mat4) {
    out.emitters.clear();
    out.instances.clear();
    out.ids.clear();
    out.ids.extend(
        world
            .ecs()
            .query::<(&Uid, &ParticleEmitter, &ParticleState)>()
            .iter()
            .filter(|(_, e, s)| e.active_mesh().is_some() && !s.particles().is_empty())
            .map(|(u, _, _)| u.0),
    );
    out.ids.sort_unstable();
    for &id in &out.ids {
        if !world.is_active(id) {
            continue;
        }
        let (Some(e), Some(state)) = (
            world.get::<ParticleEmitter>(id),
            world.get::<ParticleState>(id),
        ) else {
            continue;
        };
        let Some(mesh) = e.active_mesh() else {
            continue;
        };
        if e.trails_active() && !e.trails.draws_particles() {
            continue;
        }
        let local = (e.space == SimulationSpace::Local).then(|| transform_of(id));
        let life = e.life_view();
        let first = out.instances.len();
        let particles = state.particles();
        let skip = particles.len().saturating_sub(MAX_MESH_PARTICLES as usize);
        out.instances.extend(
            particles[skip..]
                .iter()
                .map(|p| instance(&life, p, mesh.align, local))
                .filter(|i| i.transform.is_finite() && i.color.is_finite()),
        );
        let count = out.instances.len() - first;
        if count > 0 {
            out.emitters.push(MeshEmitter { id, first, count });
        }
    }
}

#[cfg(test)]
mod tests {
    use ember_core::glam::Vec4;
    use ember_core::particles::{ParticleCurve, ParticleGradient, ParticleMesh};

    use super::*;
    use crate::particle_trails::NO_TRAIL;

    fn particle() -> Particle {
        Particle {
            position: Vec3::new(1.0, 2.0, 3.0),
            velocity: Vec3::X,
            age: 0.5,
            lifetime: 1.0,
            size: 2.0,
            rotation: std::f32::consts::FRAC_PI_2,
            spin: 0.0,
            color: Vec4::new(1.0, 0.5, 0.25, 1.0),
            start_frame: 0,
            axis: Vec3::Y,
            trail: NO_TRAIL,
            serial: 0,
            gpu_slot: crate::particles::NO_GPU_SLOT,
        }
    }

    fn emitter() -> ParticleEmitter {
        ParticleEmitter {
            mesh: Some(ParticleMesh::default()),
            size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]),
            color_over_lifetime: ParticleGradient::default(),
            intensity: 2.0,
            ..ParticleEmitter::default()
        }
    }

    #[test]
    fn mesh_particles_drawn_per_emitter_are_capped() {
        // Regression: up to 100 000 mesh particles were drawn, 1 ms of CPU per thousand.
        use ember_core::particles::{FloatRange, ParticleBurst};
        let mut world = World::new();
        let id = world.spawn_named("Debris");
        world
            .insert(
                id,
                ParticleEmitter {
                    rate: 0.0,
                    max_particles: MAX_MESH_PARTICLES + 10_000,
                    lifetime: FloatRange { min: 5.0, max: 5.0 },
                    // Bursts at the start (one is at most 10 000).
                    bursts: vec![
                        ParticleBurst {
                            time: 0.0,
                            count: 10_000,
                            cycles: 1,
                            interval: 1.0,
                        };
                        (MAX_MESH_PARTICLES / 10_000 + 1) as usize
                    ],
                    ..emitter()
                },
            )
            .unwrap();
        world.update_global_transforms();
        let mut system = crate::particles::ParticleSystem::new();
        system.update(&mut world, 1.0 / 60.0, 1.0 / 60.0);
        let live = world
            .get::<ParticleState>(id)
            .map(|s| s.particles().len())
            .unwrap_or_default();
        assert!(live > MAX_MESH_PARTICLES as usize, "{live} simulated");
        let mut out = MeshExtraction::default();
        extract(&world, &mut out, &|_| Mat4::IDENTITY);
        assert_eq!(out.instances.len(), MAX_MESH_PARTICLES as usize);
        assert_eq!(out.emitters[0].count, MAX_MESH_PARTICLES as usize);
    }

    #[test]
    fn meshes_take_size_colour_and_rotation() {
        let i = instance(
            &emitter().life_view(),
            &particle(),
            MeshParticleAlign::Random,
            None,
        );
        let (scale, rotation, translation) = i.transform.to_scale_rotation_translation();
        assert!(
            scale.abs_diff_eq(Vec3::splat(1.0), 1e-5),
            "size 2 × curve 0.5"
        );
        assert!(translation.abs_diff_eq(Vec3::new(1.0, 2.0, 3.0), 1e-5));
        // A quarter turn about +Y maps +X to -Z.
        assert!((rotation * Vec3::X).abs_diff_eq(Vec3::NEG_Z, 1e-5));
        assert_eq!(
            i.color,
            Vec4::new(1.0, 0.5, 0.25, 1.0),
            "intensity is not a tint"
        );
    }

    #[test]
    fn velocity_alignment_points_forward_along_the_motion() {
        let mut p = particle();
        p.rotation = 0.0;
        p.velocity = Vec3::new(0.0, 5.0, 0.0);
        let i = instance(
            &emitter().life_view(),
            &p,
            MeshParticleAlign::Velocity,
            None,
        );
        let (_, rotation, _) = i.transform.to_scale_rotation_translation();
        assert!((rotation * Vec3::NEG_Z).abs_diff_eq(Vec3::Y, 1e-5));
        // A resting particle keeps the mesh's own orientation; garbage stays finite.
        p.velocity = Vec3::ZERO;
        p.rotation = f32::NAN;
        p.axis = Vec3::ZERO;
        for align in MeshParticleAlign::ALL {
            assert!(
                instance(&emitter().life_view(), &p, align, None)
                    .transform
                    .is_finite()
            );
        }
    }

    #[test]
    fn local_emitters_carry_their_meshes_without_scale() {
        let m = Mat4::from_scale_rotation_translation(
            Vec3::splat(10.0),
            Quat::from_rotation_y(std::f32::consts::PI),
            Vec3::new(0.0, 0.0, -5.0),
        );
        let mut p = particle();
        p.position = Vec3::X;
        p.rotation = 0.0;
        let i = instance(
            &emitter().life_view(),
            &p,
            MeshParticleAlign::Random,
            Some(m),
        );
        let (scale, rotation, translation) = i.transform.to_scale_rotation_translation();
        assert!(
            scale.abs_diff_eq(Vec3::ONE, 1e-4),
            "the emitter's scale is not applied to the mesh"
        );
        assert!(translation.abs_diff_eq(Vec3::new(-10.0, 0.0, -5.0), 1e-4));
        assert!((rotation * Vec3::X).abs_diff_eq(Vec3::NEG_X, 1e-4));
    }
}
