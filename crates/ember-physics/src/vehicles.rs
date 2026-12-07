//! Raycast vehicles: [`Vehicle`] bodies and their [`VehicleWheel`]s,
//! simulated by rapier's `DynamicRayCastVehicleController`.
//!
//! Wheels are not bodies. Before each rapier step every vehicle casts one
//! ray per wheel and pushes its chassis with the suspension, engine, brake
//! and tyre forces; after the step the wheel entities are posed (suspension
//! travel, steering, spin) relative to the chassis, so a wheel mesh follows
//! the simulation.
//!
//! The controller is rebuilt only when the vehicle's wheel set or tuning
//! changes; the per-step controls (engine force, brake, steering) are read
//! from the component at every sync. A wheel's mount is its pose relative
//! to the chassis the first time the physics sees it: the simulation
//! rewrites the wheel's transform afterwards, so reading it again would
//! feed the suspension travel back into the mount.

use std::collections::BTreeMap;

use ember_core::glam::{Quat, Vec3};
use ember_core::{BodyType, EntityId, IdSet, Transform, Vehicle, VehicleWheel, World, world::Uid};
use rapier3d::control::{DynamicRayCastVehicleController, WheelTuning};
use rapier3d::prelude as rp;

use crate::{Physics, from_rp, quat_from_rp, to_rp};

/// What a wheel reports after the last step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelReading {
    /// The wheel's ray hits the ground.
    pub in_contact: bool,
    /// Grip: 1 when the tyre holds, towards 0 as it slides.
    pub skid: f32,
    /// Spin in revolutions per minute (positive rolling forward).
    pub rpm: f32,
    /// Current suspension length (m), from the mount to the wheel centre.
    pub suspension_length: f32,
    /// Where the wheel touches the ground (world space; the ray's end when
    /// it does not).
    pub contact_point: Vec3,
    /// The ground normal at the contact (world space).
    pub contact_normal: Vec3,
}

/// A wheel's mount (pose relative to the chassis body) and tuning.
#[derive(Clone, Copy, Debug, PartialEq)]
struct WheelSpec {
    entity: EntityId,
    mount_translation: Vec3,
    mount_rotation: Quat,
    tuning: VehicleWheel,
}

/// One simulated vehicle.
pub(crate) struct VehicleState {
    controller: DynamicRayCastVehicleController,
    chassis: rp::RigidBodyHandle,
    wheels: Vec<WheelSpec>,
    /// Spin per wheel at the previous update (for the rpm).
    previous_spin: Vec<f32>,
    /// The step length of the last update.
    last_dt: f32,
    /// Controls are non-zero: the chassis must stay awake.
    driven: bool,
    /// The local transforms last written into the wheel entities.
    written: Vec<Option<Transform>>,
}

impl std::fmt::Debug for VehicleState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VehicleState")
            .field("wheels", &self.wheels.len())
            .finish_non_exhaustive()
    }
}

/// Every vehicle and the mounts of the wheels seen so far.
#[derive(Debug, Default)]
pub(crate) struct Vehicles {
    states: BTreeMap<EntityId, VehicleState>,
    /// Mount pose (relative to the chassis) of every wheel entity, taken
    /// when the physics first saw it.
    mounts: BTreeMap<EntityId, (Vec3, Quat)>,
}

impl Vehicles {
    /// Number of simulated vehicles.
    pub(crate) fn len(&self) -> usize {
        self.states.len()
    }
}

impl Physics {
    /// Builds, rebuilds or drops the controllers of every [`Vehicle`] and
    /// copies their controls into the wheels.
    pub(crate) fn sync_vehicles(&mut self, world: &World, inactive: &IdSet) {
        let mut vehicles: Vec<(EntityId, Vehicle)> = world
            .ecs()
            .query::<(&Uid, &Vehicle)>()
            .iter()
            .map(|(u, v)| (u.0, *v))
            .collect();
        if vehicles.is_empty() && self.vehicles.states.is_empty() {
            self.vehicles.mounts.clear();
            return;
        }
        vehicles.sort_unstable_by_key(|(id, _)| *id);
        let live: IdSet = vehicles
            .iter()
            .filter(|(id, _)| !inactive.contains(id))
            .map(|(id, _)| *id)
            .collect();
        self.vehicles.states.retain(|id, _| live.contains(id));
        self.vehicles.mounts.retain(|w, _| world.contains(*w));
        for (id, vehicle) in vehicles {
            if !live.contains(&id) {
                self.diagnostics.clear(id, "vehicle");
                continue;
            }
            let Some(body) = self.bodies.get(&id) else {
                self.vehicles.states.remove(&id);
                self.diagnostics.report(
                    id,
                    "vehicle",
                    format!("entity {id}: vehicle ignored: it needs a dynamic rigid body on the same entity"),
                );
                continue;
            };
            if body.authored.body_type != BodyType::Dynamic {
                self.vehicles.states.remove(&id);
                self.diagnostics.report(
                    id,
                    "vehicle",
                    format!("entity {id}: vehicle ignored: its rigid body must be dynamic"),
                );
                continue;
            }
            self.diagnostics.clear(id, "vehicle");
            let chassis = body.handle;
            let Some(rb) = self.world.bodies.get(chassis) else {
                continue;
            };
            let body_pose = (from_rp(rb.translation()), quat_from_rp(rb.rotation()));
            let wheels = self.wheel_specs(world, id, inactive, body_pose);
            let vehicle = vehicle.sanitized();
            let rebuild = self
                .vehicles
                .states
                .get(&id)
                .is_none_or(|s| s.chassis != chassis || s.wheels != wheels);
            if rebuild {
                let state = build(chassis, wheels);
                self.vehicles.states.insert(id, state);
            }
            let Some(state) = self.vehicles.states.get_mut(&id) else {
                continue;
            };
            let driven =
                vehicle.engine_force != 0.0 || vehicle.brake != 0.0 || vehicle.steering != 0.0;
            state.driven = driven;
            for (wheel, spec) in state.controller.wheels_mut().iter_mut().zip(&state.wheels) {
                wheel.engine_force = if spec.tuning.traction {
                    vehicle.engine_force
                } else {
                    0.0
                };
                wheel.steering = if spec.tuning.steering {
                    vehicle.steering
                } else {
                    0.0
                };
                wheel.brake = vehicle.brake;
            }
            if driven
                && let Some(rb) = self.world.bodies.get_mut(chassis)
                && rb.is_sleeping()
            {
                rb.wake_up(true);
            }
        }
    }

    /// The active wheel children of `vehicle` (ascending), with their
    /// mounts relative to the chassis pose `body`.
    fn wheel_specs(
        &mut self,
        world: &World,
        vehicle: EntityId,
        inactive: &IdSet,
        body: (Vec3, Quat),
    ) -> Vec<WheelSpec> {
        let mut children = world.children(vehicle);
        children.sort_unstable();
        let mut specs = Vec::new();
        for w in children {
            if inactive.contains(&w) {
                continue;
            }
            let Some(tuning) = world.get::<VehicleWheel>(w).map(|t| *t) else {
                continue;
            };
            let (translation, rotation) = *self.vehicles.mounts.entry(w).or_insert_with(|| {
                let global = world.global_transform(w).0;
                let (_, r, t) = global.to_scale_rotation_translation();
                let inv = body.1.inverse();
                let rel_t = inv * (t - body.0);
                let rel_r = (inv * r).normalize();
                if rel_t.is_finite() && rel_r.is_finite() {
                    (rel_t, rel_r)
                } else {
                    (Vec3::ZERO, Quat::IDENTITY)
                }
            });
            specs.push(WheelSpec {
                entity: w,
                mount_translation: translation,
                mount_rotation: rotation,
                tuning: tuning.sanitized(),
            });
        }
        specs
    }

    /// Runs every vehicle's suspension and tyre model for a step of `dt`
    /// seconds (before rapier integrates). Parked, sleeping vehicles are
    /// skipped: nothing about them can change.
    pub(crate) fn update_vehicles(&mut self, dt: f32) {
        if self.vehicles.states.is_empty() {
            return;
        }
        let rp::PhysicsWorld {
            broad_phase,
            narrow_phase,
            bodies,
            colliders,
            ..
        } = &mut self.world;
        for state in self.vehicles.states.values_mut() {
            let Some(rb) = bodies.get(state.chassis) else {
                continue;
            };
            if rb.is_sleeping() && !state.driven {
                continue;
            }
            for (spin, wheel) in state
                .previous_spin
                .iter_mut()
                .zip(state.controller.wheels())
            {
                *spin = wheel.rotation;
            }
            let filter = rp::QueryFilter::default()
                .exclude_sensors()
                .exclude_rigid_body(state.chassis);
            let queries = broad_phase.as_query_pipeline_mut(
                narrow_phase.query_dispatcher(),
                bodies,
                colliders,
                filter,
            );
            state.controller.update_vehicle(dt, queries);
            state.last_dt = dt;
        }
    }

    /// Poses the wheel entities after a step (local transforms under the
    /// vehicle entity). Unchanged wheels are not rewritten.
    pub(crate) fn write_wheel_poses(&mut self, world: &mut World) {
        for (&vehicle, state) in self.vehicles.states.iter_mut() {
            let parent_scale = world
                .global_transform(vehicle)
                .0
                .to_scale_rotation_translation()
                .0;
            if !(parent_scale.is_finite() && parent_scale.min_element().abs() > 1e-9) {
                continue;
            }
            for (i, (spec, wheel)) in state
                .wheels
                .iter()
                .zip(state.controller.wheels())
                .enumerate()
            {
                let down = spec.mount_rotation * Vec3::NEG_Y;
                let length = wheel.raycast_info().suspension_length;
                let translation = spec.mount_translation + down * length;
                let rotation = spec.mount_rotation
                    * Quat::from_rotation_y(wheel.steering)
                    * Quat::from_rotation_x(wheel.rotation % std::f32::consts::TAU);
                let Some(mut t) = world.get::<Transform>(spec.entity).map(|t| *t) else {
                    continue;
                };
                t.translation = translation / parent_scale;
                t.rotation = rotation.normalize();
                if !(t.translation.is_finite() && t.rotation.is_finite()) {
                    continue;
                }
                if state.written.get(i).copied().flatten() == Some(t) {
                    continue;
                }
                let _ = world.insert(spec.entity, t);
                if let Some(slot) = state.written.get_mut(i) {
                    *slot = Some(t);
                }
            }
        }
    }

    /// Number of simulated vehicles.
    pub fn vehicle_count(&self) -> usize {
        self.vehicles.len()
    }

    /// What the wheel entity `wheel` reports after the last step, or `None`
    /// when it is not a wheel of a simulated vehicle.
    pub fn vehicle_wheel(&self, wheel: EntityId) -> Option<WheelReading> {
        self.vehicles.states.values().find_map(|state| {
            let i = state.wheels.iter().position(|s| s.entity == wheel)?;
            let w = state.controller.wheels().get(i)?;
            let info = w.raycast_info();
            let previous = state.previous_spin.get(i).copied().unwrap_or(w.rotation);
            let rpm = if state.last_dt > 0.0 {
                (w.rotation - previous) / state.last_dt * 60.0 / std::f32::consts::TAU
            } else {
                0.0
            };
            Some(WheelReading {
                in_contact: info.is_in_contact,
                skid: if info.is_in_contact { w.skid_info } else { 0.0 },
                rpm: if rpm.is_finite() { rpm } else { 0.0 },
                suspension_length: info.suspension_length,
                contact_point: from_rp(info.contact_point_ws),
                contact_normal: from_rp(info.contact_normal_ws),
            })
        })
    }

    /// The signed speed of `vehicle` along its forward axis (m/s), or
    /// `None` when it is not a simulated vehicle.
    pub fn vehicle_speed(&self, vehicle: EntityId) -> Option<f32> {
        let state = self.vehicles.states.get(&vehicle)?;
        let rb = self.world.bodies.get(state.chassis)?;
        let forward = quat_from_rp(rb.rotation()) * Vec3::Z;
        Some(forward.dot(from_rp(rb.linvel())))
    }
}

/// A controller for `chassis` with `wheels`. The chassis drives along +Z
/// with +Y up; the axle is −X so that a positive engine force pushes
/// forward and a positive steering angle turns left (Godot's convention).
fn build(chassis: rp::RigidBodyHandle, wheels: Vec<WheelSpec>) -> VehicleState {
    let mut controller = DynamicRayCastVehicleController::new(chassis);
    controller.index_up_axis = 1;
    controller.index_forward_axis = 2;
    for spec in &wheels {
        let w = spec.tuning;
        let tuning = WheelTuning {
            suspension_stiffness: w.suspension_stiffness,
            suspension_compression: w.damping_compression,
            suspension_damping: w.damping_relaxation,
            max_suspension_travel: w.suspension_travel,
            side_friction_stiffness: 1.0,
            friction_slip: w.friction_slip,
            max_suspension_force: w.max_suspension_force,
        };
        let wheel = controller.add_wheel(
            to_rp(spec.mount_translation),
            to_rp(spec.mount_rotation * Vec3::NEG_Y),
            to_rp(spec.mount_rotation * Vec3::NEG_X),
            w.rest_length,
            w.radius,
            &tuning,
        );
        wheel.roll_influence = w.roll_influence;
    }
    let n = wheels.len();
    VehicleState {
        controller,
        chassis,
        wheels,
        previous_spin: vec![0.0; n],
        last_dt: 0.0,
        driven: false,
        written: vec![None; n],
    }
}
