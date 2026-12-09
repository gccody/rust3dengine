//! Particle collisions: where a particle's motion over one step first meets a collision
//! plane or a physics collider, and how its velocity responds.
//!
//! **Why ray casts.** A particle is a point with a small radius moving a short distance per
//! step, so testing the segment it travelled is enough to catch every surface it would cross
//! (no tunnelling through thin walls at high speed, unlike a position test) and costs one
//! ray cast per particle. Rapier answers those deterministically for the same world, so a
//! fixed-step run is reproducible; a depth-buffer test would depend on the camera and the
//! GPU instead, and would not work headless. Planes are tested analytically and cost almost
//! nothing; the ray casts are bounded per emitter and step
//! ([`ember_core::particles::MAX_COLLISION_QUERIES`]).
//!
//! The physics world is reached through [`ParticleColliders`] so the particle simulation
//! stays testable without one (the edit-mode preview has no physics world and collides with
//! planes only).

use ember_core::glam::Vec3;
use ember_core::particles::ParticleCollision;
use ember_physics::{Physics, QueryOptions};

/// Gap kept between a resting particle and the surface it rests on (m), so the next step's
/// segment starts in front of the surface.
const SKIN: f32 = 1e-3;

/// A surface a ray cast hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColliderHit {
    /// Where the ray hit (world space).
    pub point: Vec3,
    /// Unit surface normal at the hit, facing the ray's origin.
    pub normal: Vec3,
    /// Distance from the ray's origin.
    pub distance: f32,
}

/// The physics colliders particles collide with.
pub trait ParticleColliders {
    /// The first collider on `layers` hit by the ray from `origin` along the unit
    /// `direction` within `max_distance` (sensors excluded).
    fn cast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        layers: u32,
    ) -> Option<ColliderHit>;
}

impl ParticleColliders for Physics {
    fn cast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        layers: u32,
    ) -> Option<ColliderHit> {
        let hit = self.raycast_with(
            origin,
            direction,
            max_distance,
            &QueryOptions::masked(layers),
        )?;
        Some(ColliderHit {
            point: hit.point,
            normal: hit.normal,
            distance: hit.distance,
        })
    }
}

/// The sanitized collision settings of one emitter for one step.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CollisionSetup {
    planes: [(Vec3, f32); ember_core::particles::MAX_COLLISION_PLANES],
    plane_count: usize,
    pub(crate) colliders: bool,
    layers: u32,
    radius: f32,
    bounce: f32,
    friction: f32,
    pub(crate) lifetime_loss: f32,
    pub(crate) kill: bool,
}

impl CollisionSetup {
    /// The setup of `c`, or `None` when particles collide with nothing.
    pub(crate) fn new(c: &ParticleCollision) -> Option<Self> {
        if !c.is_active() {
            return None;
        }
        let mut planes = [(Vec3::Y, 0.0); ember_core::particles::MAX_COLLISION_PLANES];
        let mut plane_count = 0;
        for eq in c.active_planes().iter().filter_map(|p| p.equation()) {
            planes[plane_count] = eq;
            plane_count += 1;
        }
        Some(Self {
            planes,
            plane_count,
            colliders: c.colliders,
            layers: c.layers,
            radius: c.radius_clamped(),
            bounce: c.bounce_clamped(),
            friction: c.friction_clamped(),
            lifetime_loss: c.lifetime_loss_clamped(),
            kill: c.kill_on_hit,
        })
    }

    /// The first surface the motion `from → to` (world space) meets: `(where the particle
    /// ends, surface normal)`. `colliders` is queried only when given (the query budget
    /// decides).
    pub(crate) fn first_hit(
        &self,
        from: Vec3,
        to: Vec3,
        colliders: Option<&dyn ParticleColliders>,
    ) -> Option<(Vec3, Vec3)> {
        let r = self.radius;
        // (fraction of the motion, resting position, normal) of the earliest hit.
        let mut best: Option<(f32, Vec3, Vec3)> = None;
        for &(n, offset) in &self.planes[..self.plane_count] {
            let d1 = n.dot(to) - offset - r;
            if d1 >= 0.0 {
                continue;
            }
            // Started behind the plane too (spawned there): pushed out where it ends.
            let d0 = n.dot(from) - offset - r;
            let t = if d0 > 0.0 { d0 / (d0 - d1) } else { 0.0 };
            if best.is_none_or(|(bt, _, _)| t < bt) {
                let contact = from.lerp(to, t);
                let rest = contact - n * (n.dot(contact) - offset - r - SKIN);
                best = Some((t, rest, n));
            }
        }
        if let Some(colliders) = colliders.filter(|_| self.colliders) {
            let motion = to - from;
            let length = motion.length();
            if length > 1e-6 && length.is_finite() {
                let dir = motion / length;
                let hit = colliders
                    .cast(from, dir, length + r, self.layers)
                    // A ray starting inside a collider hits at 0 with no usable normal:
                    // let the particle leave instead of pinning it there.
                    .filter(|h| h.distance > 0.0 && h.point.is_finite())
                    .and_then(|h| Some((h, h.normal.try_normalize()?)));
                if let Some((hit, normal)) = hit {
                    let t = ((hit.distance - r) / length).clamp(0.0, 1.0);
                    if best.is_none_or(|(bt, _, _)| t < bt) {
                        // Facing the motion (a back face's normal points away from it).
                        let normal = if normal.dot(dir) > 0.0 {
                            -normal
                        } else {
                            normal
                        };
                        best = Some((t, hit.point + normal * (r + SKIN), normal));
                    }
                }
            }
        }
        best.map(|(_, rest, n)| (rest, n))
    }

    /// The velocity after hitting a surface with unit `normal`: the part into the surface
    /// reflected and scaled by the bounce, the part along it reduced by the friction.
    pub(crate) fn respond(&self, velocity: Vec3, normal: Vec3) -> Vec3 {
        let into = velocity.dot(normal);
        if into >= 0.0 {
            // Already leaving the surface.
            return velocity;
        }
        let normal_part = normal * into;
        let tangent = velocity - normal_part;
        tangent * (1.0 - self.friction) - normal_part * self.bounce
    }
}

#[cfg(test)]
mod tests {
    use ember_core::particles::CollisionPlane;

    use super::*;

    fn floor(bounce: f32, friction: f32) -> CollisionSetup {
        CollisionSetup::new(&ParticleCollision {
            enabled: true,
            colliders: true,
            planes: vec![CollisionPlane::default()],
            radius: 0.1,
            bounce,
            friction,
            ..ParticleCollision::default()
        })
        .unwrap()
    }

    /// A wall at x = 2 facing -X, as a stand-in for the physics world.
    struct Wall;

    impl ParticleColliders for Wall {
        fn cast(&self, origin: Vec3, dir: Vec3, max: f32, layers: u32) -> Option<ColliderHit> {
            if layers & 1 == 0 || dir.x <= 0.0 || origin.x >= 2.0 {
                return None;
            }
            let distance = (2.0 - origin.x) / dir.x;
            (distance <= max).then(|| ColliderHit {
                point: origin + dir * distance,
                normal: Vec3::NEG_X,
                distance,
            })
        }
    }

    #[test]
    fn planes_stop_crossing_particles_at_their_radius() {
        let c = floor(0.5, 0.0);
        let (rest, n) = c
            .first_hit(Vec3::new(0.0, 1.0, 0.0), Vec3::new(1.0, -1.0, 0.0), None)
            .unwrap();
        assert_eq!(n, Vec3::Y);
        assert!((rest.y - 0.1 - SKIN).abs() < 1e-5, "{rest}");
        assert!((rest.x - 0.45).abs() < 1e-5, "where it crossed: {rest}");
        // Staying in front: no hit. Starting behind (spawned below): pushed out.
        assert_eq!(c.first_hit(Vec3::Y, Vec3::new(0.0, 0.5, 0.0), None), None);
        let (rest, _) = c
            .first_hit(Vec3::new(0.0, -2.0, 0.0), Vec3::new(3.0, -3.0, 0.0), None)
            .unwrap();
        assert_eq!(rest.x, 0.0, "pushed out where it started");
        assert!(rest.y > 0.1);
    }

    #[test]
    fn colliders_are_hit_when_queried_and_the_earliest_surface_wins() {
        let c = floor(0.0, 0.0);
        let (from, to) = (Vec3::new(0.0, 1.0, 0.0), Vec3::new(4.0, 0.5, 0.0));
        assert_eq!(c.first_hit(from, to, None), None, "no plane crossed");
        let (rest, n) = c.first_hit(from, to, Some(&Wall)).unwrap();
        assert_eq!(n, Vec3::NEG_X);
        assert!((rest.x - (2.0 - 0.1 - SKIN)).abs() < 1e-5, "{rest}");
        // The floor comes first on a steep path.
        let (rest, n) = c
            .first_hit(from, Vec3::new(4.0, -3.0, 0.0), Some(&Wall))
            .unwrap();
        assert_eq!(n, Vec3::Y, "{rest}");
        // Layers filter the colliders; switching colliders off skips the query.
        let masked = CollisionSetup { layers: 2, ..c };
        assert_eq!(masked.first_hit(from, to, Some(&Wall)), None);
        let planes_only = CollisionSetup {
            colliders: false,
            ..c
        };
        assert_eq!(planes_only.first_hit(from, to, Some(&Wall)), None);
    }

    #[test]
    fn responses_bounce_and_slide() {
        let v = Vec3::new(2.0, -4.0, 0.0);
        assert_eq!(
            floor(0.5, 0.0).respond(v, Vec3::Y),
            Vec3::new(2.0, 2.0, 0.0)
        );
        assert_eq!(
            floor(0.0, 0.5).respond(v, Vec3::Y),
            Vec3::new(1.0, 0.0, 0.0)
        );
        assert_eq!(
            floor(1.0, 1.0).respond(v, Vec3::Y),
            Vec3::new(0.0, 4.0, 0.0)
        );
        // Leaving the surface already: untouched.
        assert_eq!(floor(0.5, 0.5).respond(Vec3::Y, Vec3::Y), Vec3::Y);
    }

    #[test]
    fn inactive_settings_give_no_setup() {
        assert!(CollisionSetup::new(&ParticleCollision::default()).is_none());
        let garbage = CollisionSetup::new(&ParticleCollision {
            enabled: true,
            colliders: false,
            planes: vec![CollisionPlane {
                point: Vec3::splat(f32::NAN),
                normal: Vec3::Y,
            }],
            ..ParticleCollision::default()
        });
        assert!(garbage.is_none(), "a non-finite plane is off");
    }
}
