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
pub(crate) fn cast(
    wheels: &mut [Wheel],
    chassis: &rp::RigidBody,
    queries: &rapier3d::pipeline::QueryPipeline<'_>,
) {
    let pose = *chassis.position();
    for wheel in wheels.iter_mut() {
        wheel.hard_point = pose * wheel.params.mount;
        wheel.direction_ws = (pose.rotation * wheel.params.direction).normalize_or_zero();
        wheel.axle_ws = (pose.rotation * wheel.params.axle).normalize_or_zero();
        ray_cast(wheel, queries, chassis);
    }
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
fn ray_cast(
    wheel: &mut Wheel,
    queries: &rapier3d::pipeline::QueryPipeline<'_>,
    body: &rp::RigidBody,
) {
    let p = wheel.params;
    let ray_length = p.rest_length + p.radius;
    let target = wheel.hard_point + wheel.direction_ws * ray_length;
    let source = wheel.hard_point - wheel.direction_ws * p.radius;
    let ray = rp::Ray::new(source, target - source);
    wheel.contact_point = target;
    wheel.ground = None;
    let hit = queries.cast_ray_and_get_normal(&ray, 1.0, true);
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
