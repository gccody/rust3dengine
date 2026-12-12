//! The module stack of a particle emitter, compiled for one update.
//!
//! An emitter's stack ([`ember_core::particle_modules`]) says which modules run and in
//! which order. Walking it per particle would mean matching module kinds and converting
//! spaces thousands of times a frame, so each update first compiles the Particle Spawn
//! and Particle Update stages into small fixed arrays of operations ([`SpawnProgram`],
//! [`UpdateProgram`]) with everything precomputed that does not depend on the particle:
//! vectors already in the space the particles live in, the drag factor for this step's
//! `dt`, curves borrowed from the emitter. Arrays are fixed size
//! ([`ember_core::particle_modules::MAX_MODULES`]), so compiling never allocates and the
//! update stays allocation free (`tests/particles_alloc.rs`).
//!
//! The canonical stack compiles to the classic pipeline: spawn draws its random numbers in
//! the same order (shape, speed, lifetime, size, rotation, colour) and update applies
//! gravity, turbulence and drag to the velocity before the particle moves with the speed
//! and spin curves, so effects saved before stacks existed replay the same.

use ember_core::glam::{Affine3A, Mat3A, Quat, Vec3};
use ember_core::particle_modules::{MAX_MODULES, ModuleStage, ParticleModule};
use ember_core::particles::{ParticleCurve, ParticleEmitter, ParticleNoise, SimulationSpace};

/// How the emitter maps vectors and points into the space its particles live in.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SimSpace {
    /// World vectors → particle space.
    pub world_vector: Mat3A,
    /// Vectors in the emitter's axes (rotation only, world units) → particle space.
    pub local_vector: Mat3A,
    /// Points relative to the emitter → particle space.
    pub local_point: Affine3A,
}

impl SimSpace {
    /// The space of an emitter in `space` posed at `affine` (rotation `rotation`,
    /// world→local vector map `to_local`).
    pub fn new(space: SimulationSpace, affine: Affine3A, rotation: Quat, to_local: Mat3A) -> Self {
        let rot = Mat3A::from_quat(rotation);
        match space {
            SimulationSpace::World => Self {
                world_vector: Mat3A::IDENTITY,
                local_vector: rot,
                local_point: affine,
            },
            SimulationSpace::Local => Self {
                world_vector: to_local,
                local_vector: to_local * rot,
                local_point: Affine3A::IDENTITY,
            },
        }
    }
}

/// A finite vector within ±`limit` per axis (settings come from files and scripts).
fn sane(v: Vec3, limit: f32) -> Vec3 {
    let f = |x: f32| if x.is_finite() { x } else { 0.0 };
    Vec3::new(f(v.x), f(v.y), f(v.z)).clamp(Vec3::splat(-limit), Vec3::splat(limit))
}

/// A finite value within `lo..=hi` (`fallback` when not finite).
fn sane_f(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

/// One Particle Update operation, ready to apply.
#[derive(Clone, Copy, Debug)]
pub(crate) enum UpdateOp<'a> {
    /// Nothing (unused array slots).
    Nop,
    /// `v += a · dt` (particle space).
    Accel(Vec3),
    /// Turbulence at the particle's position on the emitter's noise clock.
    Noise(ParticleNoise),
    /// `v *= damping` (`exp(-coef · dt)` for this step).
    Drag { coef: f32, damping: f32 },
    /// Towards `center` (particle space) at `strength`, fading to 0 at `radius` (0: none).
    Attract {
        center: Vec3,
        strength: f32,
        radius: f32,
    },
    /// Around the line through `center` along unit `axis`.
    Vortex {
        center: Vec3,
        axis: Vec3,
        strength: f32,
        pull: f32,
    },
    /// Speed cap.
    SpeedLimit(f32),
    /// The speed curve scales the move.
    SpeedCurve(&'a ParticleCurve),
    /// The spin curve scales the spin.
    SpinCurve(&'a ParticleCurve),
}

/// The Particle Update stage of an emitter for one step (see the module docs).
#[derive(Clone, Copy, Debug)]
pub(crate) struct UpdateProgram<'a> {
    ops: [UpdateOp<'a>; MAX_MODULES],
    len: usize,
}

impl<'a> UpdateProgram<'a> {
    /// Compiles `e`'s update modules for a step of `dt` seconds in `space`.
    pub fn new(e: &'a ParticleEmitter, space: &SimSpace, dt: f32) -> Self {
        let mut ops = [UpdateOp::Nop; MAX_MODULES];
        let mut len = 0;
        for (m, on) in e.stage_modules(ModuleStage::Update) {
            if !on || len >= MAX_MODULES {
                continue;
            }
            let op = match m {
                ParticleModule::Gravity => {
                    UpdateOp::Accel(space.world_vector * e.gravity_clamped())
                }
                ParticleModule::Turbulence if e.noise.active() => UpdateOp::Noise(e.noise),
                ParticleModule::TurbulenceLayer(n) if n.active() => UpdateOp::Noise(*n),
                ParticleModule::Drag => {
                    let coef = e.drag_clamped();
                    UpdateOp::Drag {
                        coef,
                        damping: (-coef * dt).exp(),
                    }
                }
                ParticleModule::Force(f) => {
                    let a = sane(f.acceleration, 1000.0);
                    UpdateOp::Accel(if f.local {
                        space.local_vector * a
                    } else {
                        space.world_vector * a
                    })
                }
                ParticleModule::Attractor(a) => UpdateOp::Attract {
                    center: space.local_point.transform_point3(sane(a.offset, 1e4)),
                    strength: sane_f(a.strength, -1000.0, 1000.0, 0.0),
                    radius: sane_f(a.radius, 0.0, 1e4, 0.0),
                },
                ParticleModule::Vortex(v) => {
                    let axis = (space.local_vector * sane(v.axis, 1e4))
                        .try_normalize()
                        .unwrap_or(Vec3::Y);
                    UpdateOp::Vortex {
                        center: space.local_point.transform_point3(Vec3::ZERO),
                        axis,
                        strength: sane_f(v.strength, -1000.0, 1000.0, 0.0),
                        pull: sane_f(v.pull, -1000.0, 1000.0, 0.0),
                    }
                }
                ParticleModule::SpeedLimit(s) => {
                    UpdateOp::SpeedLimit(sane_f(s.max_speed, 0.0, 1e5, 1e5))
                }
                ParticleModule::SpeedOverLife if !e.speed_over_lifetime.keys.is_empty() => {
                    UpdateOp::SpeedCurve(&e.speed_over_lifetime)
                }
                ParticleModule::SpinOverLife if !e.spin_over_lifetime.keys.is_empty() => {
                    UpdateOp::SpinCurve(&e.spin_over_lifetime)
                }
                _ => continue,
            };
            ops[len] = op;
            len += 1;
        }
        Self { ops, len }
    }

    fn ops(&self) -> &[UpdateOp<'a>] {
        &self.ops[..self.len]
    }

    /// Runs the velocity operations on a particle at `position` with velocity `v` and
    /// normalized age `t` for `dt` seconds (the noise field at `noise_time`; `noise` off
    /// skips it, for the part of a step a newborn lived). Returns the new velocity and the
    /// speed and spin multipliers of the move.
    pub fn velocity(
        &self,
        position: Vec3,
        mut v: Vec3,
        t: f32,
        dt: f32,
        noise_time: Option<f32>,
    ) -> (Vec3, f32, f32) {
        let (mut speed, mut spin) = (1.0, 1.0);
        for op in self.ops() {
            match *op {
                UpdateOp::Nop => {}
                UpdateOp::Accel(a) => v += a * dt,
                UpdateOp::Noise(n) => {
                    if let Some(time) = noise_time {
                        v += n.acceleration(position, time) * dt;
                    }
                }
                UpdateOp::Drag { coef, damping } => {
                    // The step's factor, or this part of one.
                    v *= if noise_time.is_some() {
                        damping
                    } else {
                        (-coef * dt).exp()
                    };
                }
                UpdateOp::Attract {
                    center,
                    strength,
                    radius,
                } => {
                    let to = center - position;
                    let d = to.length();
                    if d > 1e-4 {
                        let fade = if radius > 0.0 {
                            (1.0 - d / radius).max(0.0)
                        } else {
                            1.0
                        };
                        v += to / d * (strength * fade * dt);
                    }
                }
                UpdateOp::Vortex {
                    center,
                    axis,
                    strength,
                    pull,
                } => {
                    let r = position - center;
                    let radial = r - axis * r.dot(axis);
                    if let Some(out) = radial.try_normalize() {
                        v += (axis.cross(out) * strength - out * pull) * dt;
                    }
                }
                UpdateOp::SpeedLimit(max) => {
                    let s = v.length();
                    if s > max {
                        v *= max / s;
                    }
                }
                UpdateOp::SpeedCurve(c) => speed *= c.evaluate(t),
                UpdateOp::SpinCurve(c) => spin *= c.evaluate(t),
            }
        }
        (v, speed, spin)
    }
}

/// One Particle Spawn operation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SpawnOp {
    /// Nothing (unused array slots).
    Nop,
    /// Position and direction from the shape (two random draws: the shape, a direction).
    Shape,
    /// Speed along the direction (one draw).
    Velocity,
    /// Lifetime (one draw).
    Lifetime,
    /// Start size (one draw).
    Size,
    /// Start rotation and spin (two draws).
    Rotation,
    /// Start colour (one draw).
    Color,
    /// A world-space velocity added.
    AddVelocity(Vec3),
}

/// The Particle Spawn stage of an emitter (see the module docs).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpawnProgram {
    ops: [SpawnOp; MAX_MODULES],
    len: usize,
}

impl SpawnProgram {
    /// Compiles `e`'s spawn modules for an emitter turned by `rotation`.
    pub fn new(e: &ParticleEmitter, rotation: Quat) -> Self {
        let mut ops = [SpawnOp::Nop; MAX_MODULES];
        let mut len = 0;
        for (m, on) in e.stage_modules(ModuleStage::Spawn) {
            if !on || len >= MAX_MODULES {
                continue;
            }
            ops[len] = match m {
                ParticleModule::Shape => SpawnOp::Shape,
                ParticleModule::Velocity => SpawnOp::Velocity,
                ParticleModule::Lifetime => SpawnOp::Lifetime,
                ParticleModule::Size => SpawnOp::Size,
                ParticleModule::Rotation => SpawnOp::Rotation,
                ParticleModule::Color => SpawnOp::Color,
                ParticleModule::AddVelocity(a) => {
                    let v = sane(a.velocity, 1e4);
                    SpawnOp::AddVelocity(if a.local { rotation * v } else { v })
                }
                _ => continue,
            };
            len += 1;
        }
        Self { ops, len }
    }

    /// The operations, in order.
    pub fn ops(&self) -> &[SpawnOp] {
        &self.ops[..self.len]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::particle_modules::{
        AttractorModule, ForceModule, SpeedLimitModule, VortexModule,
    };

    fn world_space() -> SimSpace {
        SimSpace::new(
            SimulationSpace::World,
            Affine3A::IDENTITY,
            Quat::IDENTITY,
            Mat3A::IDENTITY,
        )
    }

    #[test]
    fn the_canonical_stack_compiles_to_the_classic_pipeline() {
        let e = ParticleEmitter {
            gravity: Vec3::new(0.0, -10.0, 0.0),
            drag: 1.0,
            speed_over_lifetime: ParticleCurve::from_keys(&[(0.0, 0.5)]),
            ..ParticleEmitter::default()
        };
        let p = UpdateProgram::new(&e, &world_space(), 0.1);
        let (v, speed, spin) = p.velocity(Vec3::ZERO, Vec3::X, 0.5, 0.1, Some(0.0));
        let expected = (Vec3::X + Vec3::new(0.0, -1.0, 0.0)) * (-0.1f32).exp();
        assert!((v - expected).length() < 1e-6, "{v} vs {expected}");
        assert_eq!((speed, spin), (0.5, 1.0));
        let s = SpawnProgram::new(&e, Quat::IDENTITY);
        assert_eq!(
            s.ops(),
            [
                SpawnOp::Shape,
                SpawnOp::Velocity,
                SpawnOp::Lifetime,
                SpawnOp::Size,
                SpawnOp::Rotation,
                SpawnOp::Color
            ]
        );
    }

    #[test]
    fn order_decides_what_a_speed_limit_holds_back() {
        let mut e = ParticleEmitter {
            gravity: Vec3::ZERO,
            ..ParticleEmitter::default()
        };
        e.add_module(ParticleModule::Force(ForceModule {
            acceleration: Vec3::new(100.0, 0.0, 0.0),
            local: false,
        }))
        .unwrap();
        let limit = e
            .add_module(ParticleModule::SpeedLimit(SpeedLimitModule {
                max_speed: 2.0,
            }))
            .unwrap();
        let run = |e: &ParticleEmitter| {
            UpdateProgram::new(e, &world_space(), 0.1)
                .velocity(Vec3::ZERO, Vec3::ZERO, 0.0, 0.1, Some(0.0))
                .0
        };
        // Force then limit: capped.
        assert!((run(&e).length() - 2.0).abs() < 1e-5);
        // Limit then force: the push gets through.
        e.move_module(limit, limit - 1).unwrap();
        assert!((run(&e).x - 10.0).abs() < 1e-5);
        // Off: as if absent.
        e.set_module_enabled(limit - 1, false).unwrap();
        assert!((run(&e).x - 10.0).abs() < 1e-5);
    }

    #[test]
    fn attractors_and_vortices_act_in_the_emitters_frame() {
        let mut e = ParticleEmitter::default();
        e.add_module(ParticleModule::Attractor(AttractorModule {
            offset: Vec3::new(0.0, 0.0, 1.0),
            strength: 5.0,
            radius: 0.0,
        }))
        .unwrap();
        // An emitter at (10, 0, 0) turned a quarter around Y: local +Z is world +X.
        let rotation = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let affine = Affine3A::from_rotation_translation(rotation, Vec3::new(10.0, 0.0, 0.0));
        let world = SimSpace::new(
            SimulationSpace::World,
            affine,
            rotation,
            Mat3A::from_quat(rotation.inverse()),
        );
        let p = UpdateProgram::new(&e, &world, 1.0);
        let (v, ..) = p.velocity(Vec3::new(10.0, 0.0, 0.0), Vec3::ZERO, 0.0, 1.0, Some(0.0));
        assert!((v - Vec3::new(5.0, 0.0, 0.0)).length() < 1e-4, "{v}");
        // A vortex around the emitter's up axis pushes sideways, square to the radius.
        let mut e = ParticleEmitter::default();
        e.add_module(ParticleModule::Vortex(VortexModule {
            axis: Vec3::Y,
            strength: 2.0,
            pull: 1.0,
        }))
        .unwrap();
        let p = UpdateProgram::new(&e, &world_space(), 1.0);
        let (v, ..) = p.velocity(Vec3::new(1.0, 0.5, 0.0), Vec3::ZERO, 0.0, 1.0, Some(0.0));
        // Y × X = −Z, and a pull back towards the axis.
        assert!((v - Vec3::new(-1.0, 0.0, -2.0)).length() < 1e-5, "{v}");
        // Garbage settings stay finite.
        let mut e = ParticleEmitter::default();
        e.add_module(ParticleModule::Force(ForceModule {
            acceleration: Vec3::new(f32::NAN, f32::INFINITY, 1.0),
            local: true,
        }))
        .unwrap();
        let (v, ..) = UpdateProgram::new(&e, &world_space(), 1.0).velocity(
            Vec3::ZERO,
            Vec3::ZERO,
            0.0,
            1.0,
            Some(0.0),
        );
        assert!(v.is_finite());
    }
}
