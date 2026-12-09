//! The raycast vehicle model: Godot's `VehicleBody3D` algorithm on rapier.
//!
//! [`Vehicle`](ember_core::Vehicle) promises that a car tuned in Godot
//! drives the same way in Ember, so its wheels follow Godot's
//! `VehicleBody3D` (itself a port of Bullet's `btRaycastVehicle`) rather
//! than rapier's `DynamicRayCastVehicleController`, a different descendant
//! of the same code. The two disagree in ways a tuned car feels at once:
//!
//! * **Side grip.** Godot resists a wheel's sideways sliding with the
//!   chassis' linear mass and a damping of `min(0.2, dt / roll_influence)`;
//!   rapier uses the full Jacobian and 0.2. At 120 Hz with Godot's usual
//!   roll influences that is ten times the grip per step: cars corner on
//!   rails, trip over their wheels and flip where Godot's slide.
//! * **The slip limit** (friction circle) only scales a wheel that has a
//!   side impulse in Godot; rapier scales every sliding wheel, so a car
//!   driving straight accelerates and brakes differently.
//! * **The wheel ray** starts one wheel radius above the mount in Godot, so
//!   a deeply compressed wheel still finds the ground, and Godot measures
//!   the hit along the ray from there.
//!
//! Everything else (spring and damper, the friction circle, roll
//! influence, wheel spin) is the same Bullet code in both. Ground bodies
//! are not pushed back by the tyres, as in both originals.
//!
//! One deliberate departure from Godot: a braking wheel stops its share of
//! the chassis (the impulse that would stop it, divided among the wheels on
//! the ground, as rapier does). Godot lets every wheel cancel the whole
//! speed, so a braked car overshoots and jitters back and forth; the free
//! rolling and engine behaviour, which tuned cars depend on, is unchanged.

use rapier3d::prelude as rp;

/// Godot's (and Bullet's) weight of the forward impulse in the friction
/// circle (the side impulse weighs 1).
const FORWARD_FACTOR: f32 = 0.5;

/// Godot's side-impulse damping before the roll-influence limit.
const CONTACT_DAMPING: f32 = 0.2;

/// The tuning of one wheel, in Godot's units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WheelParams {
    /// Mount point in the chassis' local space.
    pub(crate) mount: rp::Vector,
    /// Suspension direction (down) in the chassis' local space, unit.
    pub(crate) direction: rp::Vector,
    /// Axle direction in the chassis' local space, unit.
    pub(crate) axle: rp::Vector,
    pub(crate) radius: f32,
    pub(crate) rest_length: f32,
    pub(crate) travel: f32,
    pub(crate) stiffness: f32,
    pub(crate) compression: f32,
    pub(crate) relaxation: f32,
    pub(crate) max_force: f32,
    pub(crate) friction_slip: f32,
    pub(crate) roll_influence: f32,
}

/// One wheel: its tuning, controls and what the last update found.
#[derive(Clone, Debug)]
pub(crate) struct Wheel {
    pub(crate) params: WheelParams,
    /// Engine force (N), already zero on wheels without traction.
    pub(crate) engine_force: f32,
    /// Brake impulse limit (N·s).
    pub(crate) brake: f32,
    /// Steering angle (rad), already zero on wheels that do not steer.
    pub(crate) steering: f32,
    /// Spin angle (rad), growing while rolling forward.
    pub(crate) rotation: f32,
    delta_rotation: f32,
    pub(crate) in_contact: bool,
    pub(crate) suspension_length: f32,
    pub(crate) contact_point: rp::Vector,
    pub(crate) contact_normal: rp::Vector,
    ground: Option<rp::ColliderHandle>,
    suspension_force: f32,
    relative_velocity: f32,
    clipped_inv_contact_dot: f32,
    /// Grip after the friction circle: 1 when holding.
    pub(crate) skid: f32,
    hard_point: rp::Vector,
    direction_ws: rp::Vector,
    axle_ws: rp::Vector,
    /// This step's friction directions and impulses.
    friction_axle: rp::Vector,
    friction_forward: rp::Vector,
    side_impulse: f32,
    forward_impulse: f32,
}

impl Wheel {
    /// A wheel at rest with no controls.
    pub(crate) fn new(params: WheelParams) -> Self {
        Self {
            params,
            engine_force: 0.0,
            brake: 0.0,
            steering: 0.0,
            rotation: 0.0,
            delta_rotation: 0.0,
            in_contact: false,
            suspension_length: params.rest_length,
            contact_point: rp::Vector::ZERO,
            contact_normal: -params.direction,
            ground: None,
            suspension_force: 0.0,
            relative_velocity: 0.0,
            clipped_inv_contact_dot: 1.0,
            skid: 1.0,
            hard_point: rp::Vector::ZERO,
            direction_ws: params.direction,
            axle_ws: params.axle,
            friction_axle: rp::Vector::ZERO,
            friction_forward: rp::Vector::ZERO,
            side_impulse: 0.0,
            forward_impulse: 0.0,
        }
    }
}

/// The first half of one step of the vehicle model (Godot's
/// `VehicleBody3D::_body_state_changed`): places the wheels on the
/// `chassis` body and casts their rays. The query pipeline's filter must
/// exclude the chassis.
///
/// It reads the chassis and the scene only, and no vehicle's [`respond`]
/// moves a collider or changes another chassis, so the casts of many
/// vehicles can run in parallel and give exactly what one vehicle after
/// another would.
///
/// The wheels are cast together (see [`cast_rays`]): one scene query for
/// the box around all of their rays, and for a triangle mesh below it one
/// walk of the mesh's tree, instead of one of each per wheel.
pub(crate) fn cast(
    wheels: &mut [Wheel],
    chassis: &rp::RigidBody,
    queries: &rapier3d::pipeline::QueryPipeline<'_>,
    scratch: &mut CastScratch,
) {
    let pose = *chassis.position();
    scratch.rays.clear();
    for wheel in wheels.iter_mut() {
        wheel.hard_point = pose * wheel.params.mount;
        wheel.direction_ws = (pose.rotation * wheel.params.direction).normalize_or_zero();
        wheel.axle_ws = (pose.rotation * wheel.params.axle).normalize_or_zero();
        scratch.rays.push(wheel_ray(wheel));
    }
    cast_rays(queries, scratch);
    for (i, wheel) in wheels.iter_mut().enumerate() {
        let (Some(ray), Some(hit)) = (scratch.rays.get(i), scratch.hits.get(i)) else {
            continue;
        };
        apply_hit(wheel, ray, hit.map(|h| (h.collider, h.hit)), chassis);
    }
}

/// Reusable buffers of [`cast`] (one per vehicle, so parallel casts share
/// nothing and a step allocates nothing).
#[derive(Clone, Debug, Default)]
pub(crate) struct CastScratch {
    /// The wheels' rays in world space (input of [`cast_rays`]).
    rays: Vec<rp::Ray>,
    /// The rays in the space of the mesh being cast against.
    local_rays: Vec<rp::Ray>,
    /// The closest hit of each ray (output of [`cast_rays`]).
    hits: Vec<Option<RayHit>>,
    /// The triangles of a mesh near the rays.
    triangles: Vec<u32>,
}

/// A ray's closest hit so far.
#[derive(Clone, Copy, Debug)]
struct RayHit {
    collider: rp::ColliderHandle,
    /// The triangle of a mesh (0 for other shapes): with the collider, it
    /// orders hits at the same distance, so the result does not depend on
    /// the order in which the scene's tree lists the colliders.
    part: u32,
    hit: rp::RayIntersection,
}

impl RayHit {
    fn key(&self) -> (u32, u32, u32) {
        let (index, generation) = self.collider.into_raw_parts();
        (index, generation, self.part)
    }
}

/// Most triangles of one mesh near a vehicle's rays that are tested one by
/// one against every ray. Past it (a finely tessellated mesh), each ray
/// walks the mesh's tree instead.
const MAX_BATCHED_TRIANGLES: usize = 48;

/// Casts every ray of `scratch.rays` (segments: time of impact 0 to 1) into
/// the scene and keeps the closest hit of each in `scratch.hits`, as
/// `QueryPipeline::cast_ray_and_get_normal(ray, 1.0, true)` would, except
/// that hits at the same distance are ordered by collider and triangle.
///
/// The colliders are found by one query for the box around all the rays.
/// For a triangle mesh among them, the triangles inside the box (in the
/// mesh's space) are collected with one walk of the mesh's tree and every
/// ray is tested against each of them: a car's wheels sit over a handful
/// of a road's triangles, and four walks of a deep tree cost more than the
/// few extra ray–triangle tests. Every ray–triangle test is parry's own, so
/// the hits are the ones a ray-by-ray cast finds.
fn cast_rays(queries: &rapier3d::pipeline::QueryPipeline<'_>, scratch: &mut CastScratch) {
    use rapier3d::parry::bounding_volume::Aabb;
    use rapier3d::parry::query::RayCast;

    let CastScratch {
        rays,
        local_rays,
        hits,
        triangles,
    } = scratch;
    hits.clear();
    hits.resize(rays.len(), None);
    if rays.is_empty() {
        return;
    }
    let bounds = |rays: &[rp::Ray]| {
        let mut aabb = Aabb::new_invalid();
        for ray in rays {
            aabb.take_point(ray.origin);
            aabb.take_point(ray.point_at(1.0));
        }
        aabb
    };
    let world_bounds = bounds(rays);
    if !(world_bounds.mins.is_finite() && world_bounds.maxs.is_finite()) {
        return;
    }
    let keep = |slot: &mut Option<RayHit>, candidate: RayHit| {
        let better = slot.as_ref().is_none_or(|best| {
            let (toi, best_toi) = (candidate.hit.time_of_impact, best.hit.time_of_impact);
            toi < best_toi || (toi == best_toi && candidate.key() < best.key())
        });
        if better {
            *slot = Some(candidate);
        }
    };
    for (collider, co) in queries.intersect_aabb_conservative(world_bounds) {
        let pose = co.position();
        let Some(mesh) = co.shape().as_trimesh() else {
            for (ray, slot) in rays.iter().zip(hits.iter_mut()) {
                if let Some(hit) = co.shape().cast_ray_and_get_normal(pose, ray, 1.0, true) {
                    keep(
                        slot,
                        RayHit {
                            collider,
                            part: 0,
                            hit,
                        },
                    );
                }
            }
            continue;
        };
        local_rays.clear();
        local_rays.extend(rays.iter().map(|ray| ray.inverse_transform_by(pose)));
        let local_bounds = bounds(local_rays);
        triangles.clear();
        triangles.extend(mesh.bvh().intersect_aabb(&local_bounds));
        if triangles.len() > MAX_BATCHED_TRIANGLES {
            for (ray, slot) in local_rays.iter().zip(hits.iter_mut()) {
                if let Some(hit) = mesh.cast_local_ray_and_get_normal(ray, 1.0, true) {
                    let part = match hit.feature {
                        rapier3d::parry::shape::FeatureId::Face(f) => f,
                        _ => 0,
                    };
                    let hit = hit.transform_by(pose);
                    keep(
                        slot,
                        RayHit {
                            collider,
                            part,
                            hit,
                        },
                    );
                }
            }
            continue;
        }
        // Ascending, so equal hits resolve the same way whatever order the
        // tree lists the triangles in.
        triangles.sort_unstable();
        for (ray, slot) in local_rays.iter().zip(hits.iter_mut()) {
            for &part in triangles.iter() {
                if let Some(hit) = mesh
                    .triangle(part)
                    .cast_local_ray_and_get_normal(ray, 1.0, true)
                {
                    let hit = hit.transform_by(pose);
                    keep(
                        slot,
                        RayHit {
                            collider,
                            part,
                            hit,
                        },
                    );
                }
            }
        }
    }
}

/// The wheel's ray: from one radius above the mount through the rest
/// length to one radius below it, as in Godot (time of impact 0 to 1).
fn wheel_ray(wheel: &Wheel) -> rp::Ray {
    let p = wheel.params;
    let ray_length = p.rest_length + p.radius;
    let target = wheel.hard_point + wheel.direction_ws * ray_length;
    let source = wheel.hard_point - wheel.direction_ws * p.radius;
    rp::Ray::new(source, target - source)
}

/// The second half of one step, after [`cast`]: suspension, tyre friction
/// and wheel spin, as impulses on the chassis. Ground bodies are read, not
/// pushed.
pub(crate) fn respond(
    wheels: &mut [Wheel],
    chassis: rp::RigidBodyHandle,
    dt: f32,
    bodies: &mut rp::RigidBodySet,
    colliders: &rp::ColliderSet,
) {
    if wheels.is_empty() || dt.is_nan() || dt <= 0.0 {
        return;
    }
    let Some(body) = bodies.get_mut(chassis) else {
        return;
    };
    let mass = body.mass();
    for wheel in wheels.iter_mut() {
        suspension(wheel, mass);
    }
    for wheel in wheels.iter() {
        let force = wheel.suspension_force.min(wheel.params.max_force);
        if force != 0.0 {
            body.apply_impulse_at_point(
                wheel.contact_normal * force * dt,
                wheel.contact_point,
                false,
            );
        }
    }
    friction(wheels, chassis, bodies, colliders, dt);
    let Some(body) = bodies.get(chassis) else {
        return;
    };
    let forward = body.position().rotation * rp::Vector::Z;
    for wheel in wheels.iter_mut() {
        if wheel.in_contact {
            let fwd = forward - wheel.contact_normal * forward.dot(wheel.contact_normal);
            let velocity = body.velocity_at_point(wheel.hard_point);
            wheel.delta_rotation = fwd.dot(velocity) * dt / wheel.params.radius;
        }
        wheel.rotation += wheel.delta_rotation;
        // Spin decays while the wheel is in the air.
        wheel.delta_rotation *= 0.99;
    }
}

/// Godot's `_ray_cast`: from one radius above the mount to the wheel's
/// lowest point at rest.
/// Updates the wheel from its ray's closest hit (`None`: in the air).
fn apply_hit(
    wheel: &mut Wheel,
    ray: &rp::Ray,
    hit: Option<(rp::ColliderHandle, rp::RayIntersection)>,
    body: &rp::RigidBody,
) {
    let p = wheel.params;
    let ray_length = p.rest_length + p.radius;
    wheel.contact_point = wheel.hard_point + wheel.direction_ws * ray_length;
    wheel.ground = None;
    let Some((collider, hit)) = hit else {
        wheel.in_contact = false;
        wheel.suspension_length = p.rest_length;
        wheel.relative_velocity = 0.0;
        wheel.contact_normal = -wheel.direction_ws;
        wheel.clipped_inv_contact_dot = 1.0;
        return;
    };
    // A ray starting inside a solid has no surface normal: push straight up.
    let normal = if hit.time_of_impact > 0.0 && hit.normal.length_squared() > 0.5 {
        hit.normal
    } else {
        -wheel.direction_ws
    };
    wheel.in_contact = true;
    wheel.ground = Some(collider);
    wheel.contact_normal = normal;
    // Godot scales the fraction of the longer ray by the rest ray's length.
    let hit_distance = hit.time_of_impact * ray_length;
    wheel.suspension_length =
        (hit_distance - p.radius).clamp(p.rest_length - p.travel, p.rest_length + p.travel);
    wheel.contact_point = ray.point_at(hit.time_of_impact);
    let denominator = normal.dot(wheel.direction_ws);
    let projected = normal.dot(body.velocity_at_point(wheel.contact_point));
    if denominator >= -0.1 {
        wheel.relative_velocity = 0.0;
        wheel.clipped_inv_contact_dot = 1.0 / 0.1;
    } else {
        let inv = -1.0 / denominator;
        wheel.relative_velocity = projected * inv;
        wheel.clipped_inv_contact_dot = inv;
    }
}

/// Spring and damper force (per kilogram of chassis, times its mass).
fn suspension(wheel: &mut Wheel, mass: f32) {
    if !wheel.in_contact {
        wheel.suspension_force = 0.0;
        return;
    }
    let p = wheel.params;
    let mut force =
        p.stiffness * (p.rest_length - wheel.suspension_length) * wheel.clipped_inv_contact_dot;
    let damping = if wheel.relative_velocity < 0.0 {
        p.compression
    } else {
        p.relaxation
    };
    force -= damping * wheel.relative_velocity;
    wheel.suspension_force = (force * mass).max(0.0);
}

/// The body under a ground collider and the inverse mass it lends to
/// the side constraint (fixed and kinematic bodies lend none).
fn ground_body<'a>(
    bodies: &'a rp::RigidBodySet,
    colliders: &rp::ColliderSet,
    ground: Option<rp::ColliderHandle>,
) -> Option<(&'a rp::RigidBody, f32)> {
    let parent = colliders.get(ground?)?.parent()?;
    let body = bodies.get(parent)?;
    let inv_mass = if body.is_dynamic() {
        body.mass_properties().local_mprops.inv_mass
    } else {
        0.0
    };
    Some((body, inv_mass))
}

/// Godot's `_update_friction`: side grip, engine or rolling friction and
/// brakes, limited by the friction circle, applied at the contacts.
fn friction(
    wheels: &mut [Wheel],
    chassis: rp::RigidBodyHandle,
    bodies: &mut rp::RigidBodySet,
    colliders: &rp::ColliderSet,
    dt: f32,
) {
    let Some(body) = bodies.get(chassis) else {
        return;
    };
    let inv_mass = body.mass_properties().local_mprops.inv_mass;
    let inv_inertia = body.mass_properties().effective_world_inv_inertia;
    let com = body.center_of_mass();
    let grounded = wheels.iter().filter(|w| w.in_contact).count().max(1) as f32;
    for wheel in wheels.iter_mut() {
        wheel.skid = 1.0;
        wheel.side_impulse = 0.0;
        wheel.forward_impulse = 0.0;
        if !wheel.in_contact {
            continue;
        }
        // The steered axle (Godot turns the wheel basis about the
        // suspension's up), flattened onto the ground.
        let up = -wheel.direction_ws;
        let steered = rp::Rotation::from_axis_angle(up, wheel.steering) * wheel.axle_ws;
        let normal = wheel.contact_normal;
        let axle = (steered - normal * steered.dot(normal)).normalize_or_zero();
        let forward = normal.cross(axle).normalize_or_zero();
        wheel.friction_axle = axle;
        wheel.friction_forward = forward;
        let ground = ground_body(bodies, colliders, wheel.ground);
        let ground_velocity = ground.map_or(rp::Vector::ZERO, |(g, _)| {
            g.velocity_at_point(wheel.contact_point)
        });
        let ground_inv_mass = ground.map_or(0.0, |(_, m)| m);
        let velocity = body.velocity_at_point(wheel.contact_point) - ground_velocity;
        // Side grip: Godot's bilateral constraint on the linear mass only.
        let mut damping = CONTACT_DAMPING;
        if wheel.params.roll_influence > 0.0 {
            damping = damping.min(dt / wheel.params.roll_influence);
        }
        let denominator = inv_mass + ground_inv_mass;
        if denominator > 0.0 {
            wheel.side_impulse = -damping * axle.dot(velocity) / denominator;
        }
        // Engine, or rolling friction and brakes towards zero speed.
        wheel.forward_impulse = if wheel.engine_force != 0.0 {
            -wheel.engine_force * dt
        } else {
            let r = wheel.contact_point - com;
            let k = inv_mass + forward.dot((inv_inertia * r.cross(forward)).cross(r));
            let j = if k > 0.0 {
                -forward.dot(velocity) / k / grounded
            } else {
                0.0
            };
            j.clamp(-wheel.brake, wheel.brake)
        };
        // The friction circle.
        let max = wheel.suspension_force * dt * wheel.params.friction_slip;
        let x = wheel.forward_impulse * FORWARD_FACTOR;
        let y = wheel.side_impulse;
        let squared = x * x + y * y;
        if squared > max * max {
            wheel.skid *= max / squared.sqrt();
        }
    }
    for wheel in wheels.iter_mut() {
        if wheel.side_impulse != 0.0 && wheel.skid < 1.0 {
            wheel.forward_impulse *= wheel.skid;
            wheel.side_impulse *= wheel.skid;
        }
    }
    let Some(body) = bodies.get_mut(chassis) else {
        return;
    };
    let chassis_up = body.position().rotation * rp::Vector::Y;
    for wheel in wheels.iter() {
        if wheel.forward_impulse != 0.0 {
            body.apply_impulse_at_point(
                wheel.friction_forward * wheel.forward_impulse,
                wheel.contact_point,
                false,
            );
        }
        if wheel.side_impulse != 0.0 {
            // Roll influence: the side force acts nearer the centre of
            // mass's height, rolling the chassis less.
            let mut r = wheel.contact_point - com;
            r -= chassis_up * (chassis_up.dot(r) * (1.0 - wheel.params.roll_influence));
            body.apply_impulse_at_point(wheel.friction_axle * wheel.side_impulse, com + r, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bumpy grid of `n` x `n` cells (2 triangles each) over 20 m.
    fn terrain(n: u32) -> rp::SharedShape {
        let step = 20.0 / n as f32;
        let mut vertices = Vec::new();
        for z in 0..=n {
            for x in 0..=n {
                let (fx, fz) = (x as f32 * step - 10.0, z as f32 * step - 10.0);
                vertices.push(rp::Vector::new(
                    fx,
                    (fx * 0.7).sin() * 0.3 + (fz * 0.4).cos() * 0.2,
                    fz,
                ));
            }
        }
        let mut indices = Vec::new();
        for z in 0..n {
            for x in 0..n {
                let i = z * (n + 1) + x;
                indices.push([i, i + n + 1, i + 1]);
                indices.push([i + 1, i + n + 1, i + n + 2]);
            }
        }
        rp::SharedShape::trimesh(vertices, indices).unwrap()
    }

    #[test]
    fn batched_casts_find_what_ray_by_ray_casts_find() {
        let mut bodies = rp::RigidBodySet::new();
        let mut colliders = rp::ColliderSet::new();
        // A coarse mesh (triangles tested one by one), a fine one offset
        // below it (past the batching limit: rays walk its tree), a box, a
        // ball, a sensor (ignored) and the chassis itself (excluded).
        for (shape, y) in [(terrain(4), 0.0), (terrain(64), -0.4)] {
            colliders
                .insert(rp::ColliderBuilder::new(shape).translation(rp::Vector::new(0.0, y, 0.0)));
        }
        let crate_body = bodies.insert(
            rp::RigidBodyBuilder::dynamic()
                .translation(rp::Vector::new(2.0, 0.6, 1.0))
                .rotation(rp::Vector::new(0.3, 0.5, 0.1)),
        );
        colliders.insert_with_parent(
            rp::ColliderBuilder::cuboid(0.6, 0.4, 0.8),
            crate_body,
            &mut bodies,
        );
        colliders
            .insert(rp::ColliderBuilder::ball(0.5).translation(rp::Vector::new(-3.0, 0.5, -2.0)));
        colliders.insert(
            rp::ColliderBuilder::cuboid(2.0, 2.0, 2.0)
                .sensor(true)
                .translation(rp::Vector::new(-6.0, 0.0, 5.0)),
        );
        let chassis = bodies.insert(rp::RigidBodyBuilder::dynamic());
        colliders.insert_with_parent(
            rp::ColliderBuilder::cuboid(5.0, 5.0, 5.0),
            chassis,
            &mut bodies,
        );
        let mut broad_phase = rp::BroadPhaseBvh::new();
        let modified: Vec<_> = colliders.iter().map(|(h, _)| h).collect();
        broad_phase.update(
            &rp::IntegrationParameters::default(),
            &colliders,
            &bodies,
            &modified,
            &[],
            &mut Vec::new(),
        );
        let narrow_phase = rp::NarrowPhase::new();
        let filter = rp::QueryFilter::default()
            .exclude_sensors()
            .exclude_rigid_body(chassis);
        let queries = broad_phase.as_query_pipeline(
            narrow_phase.query_dispatcher(),
            &bodies,
            &colliders,
            filter,
        );

        let mut scratch = CastScratch::default();
        let mut hits = 0;
        let mut seed = 12345u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        for _ in 0..400 {
            // A "car": four rays around a random spot, tilted a little,
            // some long enough to reach the lower mesh.
            let centre =
                rp::Vector::new(random() * 16.0 - 8.0, 1.0 + random(), random() * 16.0 - 8.0);
            let down = rp::Vector::new(random() * 0.4 - 0.2, -1.0, random() * 0.4 - 0.2)
                * (1.0 + random() * 1.5);
            scratch.rays.clear();
            for (dx, dz) in [(-0.8, -1.3), (0.8, -1.3), (-0.8, 1.3), (0.8, 1.3)] {
                scratch
                    .rays
                    .push(rp::Ray::new(centre + rp::Vector::new(dx, 0.0, dz), down));
            }
            cast_rays(&queries, &mut scratch);
            for (ray, hit) in scratch.rays.iter().zip(&scratch.hits) {
                let expected = queries.cast_ray_and_get_normal(ray, 1.0, true);
                match (hit, expected) {
                    (None, None) => {}
                    (Some(hit), Some((collider, expected))) => {
                        hits += 1;
                        assert_eq!(hit.collider, collider, "{ray:?}");
                        assert_eq!(hit.hit.time_of_impact, expected.time_of_impact, "{ray:?}");
                        assert!(
                            (hit.hit.normal - expected.normal).length() < 1e-5,
                            "{ray:?}"
                        );
                    }
                    (hit, expected) => panic!("{ray:?}: batched {hit:?}, ray by ray {expected:?}"),
                }
            }
        }
        assert!(hits > 1000, "most rays hit something ({hits})");
        // Rays that start inside nothing and reach nothing miss.
        scratch.rays.clear();
        scratch.rays.push(rp::Ray::new(
            rp::Vector::new(50.0, 5.0, 50.0),
            -rp::Vector::Y,
        ));
        cast_rays(&queries, &mut scratch);
        assert!(scratch.hits[0].is_none());
        // Non-finite rays find nothing (rather than everything).
        scratch.rays[0] = rp::Ray::new(rp::Vector::splat(f32::NAN), -rp::Vector::Y);
        cast_rays(&queries, &mut scratch);
        assert!(scratch.hits[0].is_none());
    }
}
