//! Spark bindings for raycast vehicles: building one from a script
//! (`add_vehicle`, `add_vehicle_wheel`, the wheel tuning setters), driving
//! it (`engine_force`, `brake`, `steering`) and reading it back
//! (`vehicle_speed`, `wheel_in_contact`, `wheel_skid`, `wheel_rpm`).
//!
//! The controls are plain fields of the [`Vehicle`] component, so the
//! physics picks them up at the next fixed step; the names and units are
//! Godot's `VehicleBody3D` ones, so a driving script ports line by line.
//! Every value is validated (alive entities, finite numbers in range).

use ember_core::vehicle::{MAX_STEERING, MAX_VEHICLE_FORCE};
use ember_core::{BodyType, EntityId, Parent, RigidBody, Transform, Vehicle, VehicleWheel};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{R, alive, boolean, entity, finite_f32, finite3, float, unit, vec3};
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// The vehicle of `id`, or an actionable error.
fn vehicle(s: &GameState, id: EntityId) -> Result<Vehicle, String> {
    s.world
        .get::<Vehicle>(id)
        .map(|v| *v)
        .ok_or_else(|| format!("entity {id} is not a vehicle (call add_vehicle() first)"))
}

/// Changes one control of `id`'s vehicle.
fn drive(s: &mut GameState, id: EntityId, f: impl FnOnce(&mut Vehicle)) -> R {
    alive(s, id)?;
    let mut v = vehicle(s, id)?;
    f(&mut v);
    s.world.insert(id, v).map_err(|e| e.to_string())?;
    unit()
}

/// Changes the tuning of the wheel entity `id`.
fn tune(s: &mut GameState, id: EntityId, f: impl FnOnce(&mut VehicleWheel)) -> R {
    alive(s, id)?;
    let mut w = s
        .world
        .get::<VehicleWheel>(id)
        .map(|w| *w)
        .ok_or_else(|| format!("entity {id} is not a vehicle wheel (see add_vehicle_wheel)"))?;
    f(&mut w);
    s.world.insert(id, w).map_err(|e| e.to_string())?;
    unit()
}

/// `v` as an f32 in `[min, max]`, or an error naming `what`.
fn ranged(v: f64, what: &str, min: f32, max: f32) -> Result<f32, String> {
    let v = finite_f32(v, what)?;
    if !(min..=max).contains(&v) {
        return Err(format!("{what} must be between {min} and {max}, got {v}"));
    }
    Ok(v)
}

/// A float property of the vehicle: `get` reads it, `set` validates and
/// stores it.
fn control(
    r: &mut HostRegistry<GameState>,
    name: &'static str,
    get: fn(&Vehicle) -> f32,
    set: fn(&mut Vehicle, f32),
    min: f32,
    max: f32,
) -> Result<(), String> {
    reg!(r.property(
        Type::Entity,
        name,
        Type::Float,
        move |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Float(f64::from(get(&vehicle(s, id)?))))
        },
        move |s: &mut GameState, a: &[Value]| {
            let v = ranged(float(a, 1)?, name, min, max)?;
            drive(s, entity(a, 0)?, |c| set(c, v))
        }
    ));
    Ok(())
}

/// A read-only number about a wheel entity, from the last physics step.
fn wheel_reading(
    r: &mut HostRegistry<GameState>,
    name: &'static str,
    ty: Type,
    read: fn(ember_physics::WheelReading) -> Value,
) -> Result<(), String> {
    reg!(r.readonly_property(
        Type::Entity,
        name,
        ty,
        move |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            if !s.world.has::<VehicleWheel>(id) {
                return Err(format!(
                    "entity {id} is not a vehicle wheel (see add_vehicle_wheel)"
                ));
            }
            // A wheel the physics has not simulated yet (added this frame)
            // reads as a wheel in the air.
            Ok(s.physics.vehicle_wheel(id).map_or_else(
                || {
                    read(ember_physics::WheelReading {
                        in_contact: false,
                        skid: 0.0,
                        rpm: 0.0,
                        suspension_length: 0.0,
                        contact_point: glam::Vec3::ZERO,
                        contact_normal: glam::Vec3::Y,
                    })
                },
                read,
            ))
        }
    ));
    Ok(())
}

/// Registers every binding of this module.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "add_vehicle",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            // A vehicle is pushed by its wheels: its body must be dynamic.
            let body = s.world.get::<RigidBody>(id).map(|b| *b);
            if body.is_none_or(|b| b.body_type != BodyType::Dynamic) {
                s.world
                    .insert(
                        id,
                        RigidBody {
                            body_type: BodyType::Dynamic,
                            ..body.unwrap_or_default()
                        },
                    )
                    .map_err(|e| e.to_string())?;
            }
            if !s.world.has::<Vehicle>(id) {
                s.world
                    .insert(id, Vehicle::default())
                    .map_err(|e| e.to_string())?;
            }
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_vehicle_wheel",
        &[Type::Vec3, Type::Float, Type::Bool, Type::Bool],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            vehicle(s, id)?;
            let at = finite3(vec3(a, 1)?, "wheel position")?;
            if at.length() > 1.0e4 {
                return Err(format!("wheel position must be within 10000 m, got {at}"));
            }
            let radius = ranged(float(a, 2)?, "wheel radius", 0.01, 100.0)?;
            let wheel = s.world.spawn_named("Wheel");
            s.world
                .insert(wheel, Parent(id))
                .map_err(|e| e.to_string())?;
            s.world
                .insert(wheel, Transform::from_translation(at))
                .map_err(|e| e.to_string())?;
            s.world
                .insert(
                    wheel,
                    VehicleWheel {
                        radius,
                        traction: boolean(a, 3)?,
                        steering: boolean(a, 4)?,
                        ..VehicleWheel::default()
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(Value::Entity(wheel.0))
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_wheel_suspension",
        &[Type::Float, Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let stiffness = ranged(float(a, 1)?, "suspension stiffness", 0.0, 1.0e5)?;
            let travel = ranged(float(a, 2)?, "suspension travel", 0.0, 100.0)?;
            let rest = ranged(float(a, 3)?, "suspension rest length", 0.0, 100.0)?;
            tune(s, entity(a, 0)?, |w| {
                w.suspension_stiffness = stiffness;
                w.suspension_travel = travel;
                w.rest_length = rest;
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_wheel_damping",
        &[Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let compression = ranged(float(a, 1)?, "compression damping", 0.0, 1.0e3)?;
            let relaxation = ranged(float(a, 2)?, "relaxation damping", 0.0, 1.0e3)?;
            tune(s, entity(a, 0)?, |w| {
                w.damping_compression = compression;
                w.damping_relaxation = relaxation;
            })
        }
    ));
    reg!(r.method(
        e,
        "set_wheel_friction",
        &[Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let slip = ranged(float(a, 1)?, "friction slip", 0.0, 1.0e4)?;
            let roll = ranged(float(a, 2)?, "roll influence", 0.0, 1.0)?;
            tune(s, entity(a, 0)?, |w| {
                w.friction_slip = slip;
                w.roll_influence = roll;
            })
        }
    ));
    control(
        r,
        "engine_force",
        |v| v.engine_force,
        |v, x| v.engine_force = x,
        -MAX_VEHICLE_FORCE,
        MAX_VEHICLE_FORCE,
    )?;
    control(
        r,
        "brake",
        |v| v.brake,
        |v, x| v.brake = x,
        0.0,
        MAX_VEHICLE_FORCE,
    )?;
    control(
        r,
        "steering",
        |v| v.steering,
        |v, x| v.steering = x,
        -MAX_STEERING,
        MAX_STEERING,
    )?;
    reg!(r.readonly_property(
        Type::Entity,
        "vehicle_speed",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            vehicle(s, id)?;
            Ok(Value::Float(f64::from(
                s.physics.vehicle_speed(id).unwrap_or(0.0),
            )))
        }
    ));
    wheel_reading(r, "wheel_in_contact", Type::Bool, |w| {
        Value::Bool(w.in_contact)
    })?;
    wheel_reading(r, "wheel_skid", Type::Float, |w| {
        Value::Float(f64::from(w.skid))
    })?;
    wheel_reading(r, "wheel_rpm", Type::Float, |w| {
        Value::Float(f64::from(w.rpm))
    })?;
    Ok(())
}
