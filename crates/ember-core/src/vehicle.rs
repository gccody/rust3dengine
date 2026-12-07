//! Raycast vehicles: a [`Vehicle`] body driven by [`VehicleWheel`]s.
//!
//! Cars, trucks and trailers in games are rarely simulated with wheel
//! bodies on hinge joints: that is expensive, jittery at speed and hard to
//! tune. The standard model (Bullet's `btRaycastVehicle`, which Godot's
//! `VehicleBody3D`, Unity's old `WheelCollider` and rapier's
//! `DynamicRayCastVehicleController` all follow) casts one ray per wheel
//! down from its mount, turns the hit into a spring-damper suspension force,
//! and applies engine, brake and tyre side forces at the contact point. The
//! wheels are not bodies; they are drawn where the rays say they are.
//!
//! Both components are plain data; `ember-physics` builds the controller.
//! The field names and defaults follow Godot's `VehicleBody3D` /
//! `VehicleWheel3D`, so a vehicle tuned there drives the same way here.

use serde::{Deserialize, Serialize};

/// Largest accepted engine force or brake (N): far above any real vehicle,
/// low enough that a script typo cannot launch a body to infinity.
pub const MAX_VEHICLE_FORCE: f32 = 1.0e7;

/// Largest steering angle in radians (a wheel turned sideways).
pub const MAX_STEERING: f32 = std::f32::consts::FRAC_PI_2;

/// Makes the entity's rigid body a raycast vehicle.
///
/// The entity needs a dynamic [`RigidBody`](crate::RigidBody) and
/// colliders for its chassis; its wheels are child entities with a
/// [`VehicleWheel`]. The vehicle drives along its local +Z axis with +Y up
/// (Godot's convention), and positive steering turns left.
///
/// Scripts set the three controls each step; they apply to every wheel
/// that has the matching role (`traction` for the engine, `steering` for
/// the steering angle, all wheels brake).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Vehicle {
    /// Force (N) each traction wheel pushes with; negative reverses.
    pub engine_force: f32,
    /// Braking impulse limit of every wheel (N·s per step, as in Godot).
    pub brake: f32,
    /// Steering angle of the steering wheels in radians (positive turns
    /// left).
    pub steering: f32,
}

impl Default for Vehicle {
    fn default() -> Self {
        Self {
            engine_force: 0.0,
            brake: 0.0,
            steering: 0.0,
        }
    }
}

impl Vehicle {
    /// The controls with non-finite values replaced by zero and every value
    /// clamped to its range.
    pub fn sanitized(self) -> Self {
        let clean = |v: f32, max: f32| {
            if v.is_finite() {
                v.clamp(-max, max)
            } else {
                0.0
            }
        };
        Self {
            engine_force: clean(self.engine_force, MAX_VEHICLE_FORCE),
            brake: clean(self.brake, MAX_VEHICLE_FORCE).max(0.0),
            steering: clean(self.steering, MAX_STEERING),
        }
    }
}

/// One wheel of the [`Vehicle`] on its parent entity.
///
/// The wheel's transform, when the vehicle is built, is the suspension
/// mount: the ray starts at its position and goes along its local −Y, and
/// the wheel spins about its local X. While the game runs the physics
/// poses the wheel entity (suspension travel, steering and spin), so a
/// wheel mesh on it or on a child turns and bounces with the simulation.
/// The wheel must be a direct child of the vehicle.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VehicleWheel {
    /// Wheel radius (m).
    pub radius: f32,
    /// Suspension length at rest (m), from the mount to the wheel centre.
    pub rest_length: f32,
    /// How far the suspension may compress or extend from rest (m).
    pub suspension_travel: f32,
    /// Spring stiffness, per kilogram of chassis (Godot's units: 50 is an
    /// off-road vehicle, 200 a race car).
    pub suspension_stiffness: f32,
    /// Strongest force the suspension can push with (N).
    pub max_suspension_force: f32,
    /// Damping while the spring compresses (0–1 of critical-ish damping).
    pub damping_compression: f32,
    /// Damping while the spring extends.
    pub damping_relaxation: f32,
    /// Tyre grip: the friction impulse limit relative to the load. Low
    /// values make the wheel slip (drifting); 10 or more grips hard.
    pub friction_slip: f32,
    /// How much of the side force rolls the chassis (0 = none, keeps the
    /// car upright; 1 = physical, rolls over easily).
    pub roll_influence: f32,
    /// The engine force drives this wheel.
    pub traction: bool,
    /// The steering angle turns this wheel.
    pub steering: bool,
}

impl Default for VehicleWheel {
    fn default() -> Self {
        // Godot's VehicleWheel3D defaults.
        Self {
            radius: 0.5,
            rest_length: 0.15,
            suspension_travel: 0.2,
            suspension_stiffness: 5.88,
            max_suspension_force: 6000.0,
            damping_compression: 0.83,
            damping_relaxation: 0.88,
            friction_slip: 10.5,
            roll_influence: 0.1,
            traction: false,
            steering: false,
        }
    }
}

impl VehicleWheel {
    /// The wheel with every value finite and in its valid range (lengths
    /// positive, factors non-negative); invalid values fall back to the
    /// defaults.
    pub fn sanitized(self) -> Self {
        let d = Self::default();
        let pick = |v: f32, fallback: f32, min: f32, max: f32| {
            if v.is_finite() {
                v.clamp(min, max)
            } else {
                fallback
            }
        };
        Self {
            radius: pick(self.radius, d.radius, 0.01, 100.0),
            rest_length: pick(self.rest_length, d.rest_length, 0.0, 100.0),
            suspension_travel: pick(self.suspension_travel, d.suspension_travel, 0.0, 100.0),
            suspension_stiffness: pick(
                self.suspension_stiffness,
                d.suspension_stiffness,
                0.0,
                1.0e5,
            ),
            max_suspension_force: pick(
                self.max_suspension_force,
                d.max_suspension_force,
                0.0,
                1.0e9,
            ),
            damping_compression: pick(self.damping_compression, d.damping_compression, 0.0, 1.0e3),
            damping_relaxation: pick(self.damping_relaxation, d.damping_relaxation, 0.0, 1.0e3),
            friction_slip: pick(self.friction_slip, d.friction_slip, 0.0, 1.0e4),
            roll_influence: pick(self.roll_influence, d.roll_influence, 0.0, 1.0),
            traction: self.traction,
            steering: self.steering,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_are_clamped_and_cleaned() {
        let v = Vehicle {
            engine_force: f32::NAN,
            brake: -5.0,
            steering: 10.0,
        }
        .sanitized();
        assert_eq!(v.engine_force, 0.0);
        assert_eq!(v.brake, 0.0);
        assert_eq!(v.steering, MAX_STEERING);
        let ok = Vehicle {
            engine_force: 40.0,
            brake: 2.0,
            steering: -0.4,
        };
        assert_eq!(ok.sanitized(), ok);
    }

    #[test]
    fn wheels_fall_back_to_defaults_on_garbage() {
        let w = VehicleWheel {
            radius: f32::INFINITY,
            rest_length: -1.0,
            roll_influence: 7.0,
            friction_slip: f32::NAN,
            ..VehicleWheel::default()
        }
        .sanitized();
        let d = VehicleWheel::default();
        assert_eq!(w.radius, d.radius);
        assert_eq!(w.rest_length, 0.0);
        assert_eq!(w.roll_influence, 1.0);
        assert_eq!(w.friction_slip, d.friction_slip);
        assert_eq!(d.sanitized(), d);
    }

    #[test]
    fn missing_fields_take_godot_defaults() {
        let w: VehicleWheel = ron::from_str("(radius: 0.25, traction: true)").unwrap();
        assert_eq!(w.radius, 0.25);
        assert!(w.traction);
        assert_eq!(w.suspension_stiffness, 5.88);
        let v: Vehicle = ron::from_str("()").unwrap();
        assert_eq!(v, Vehicle::default());
    }
}
