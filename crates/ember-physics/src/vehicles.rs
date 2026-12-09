//! Raycast vehicles: [`Vehicle`] bodies and their [`VehicleWheel`]s,
//! simulated by Godot's `VehicleBody3D` model (`vehicle_model`).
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
use ember_core::world::{HandleCache, Uid};
use ember_core::{BodyType, EntityId, IdSet, Transform, Vehicle, VehicleWheel, World};
use rapier3d::prelude as rp;

use crate::vehicle_model::{self, Wheel, WheelParams};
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
    /// The simulated wheels, in the order of `wheels`.
    model: Vec<Wheel>,
    chassis: rp::RigidBodyHandle,
    wheels: Vec<WheelSpec>,
    /// Spin per wheel at the previous update (for the rpm).
    previous_spin: Vec<f32>,
    /// The step length of the last update.
    last_dt: f32,
    /// Controls are non-zero: the chassis must stay awake.
    driven: bool,
    /// The local poses last written into the wheel entities.
    written: Vec<Option<(Vec3, Quat)>>,
    /// The wheel entities' ECS handles, for writing their poses.
    handles: Vec<HandleCache>,
    /// The buffers of this vehicle's wheel casts.
    scratch: vehicle_model::CastScratch,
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
    /// Casts the wheel rays one vehicle after another even when there are
    /// many (tests compare it with the parallel casts).
    #[cfg(test)]
    pub(crate) sequential: bool,
}

/// Vehicles per parallel batch of wheel casts (and the fewest that are
/// cast in parallel): about 30 µs of casts, more than handing a batch to
/// another thread costs.
const PARALLEL_VEHICLES_MIN: usize = 8;

impl Vehicles {
    /// Number of simulated vehicles.
    pub(crate) fn len(&self) -> usize {
        self.states.len()
    }

    /// Runs every vehicle's suspension and tyre model for a step of `dt`
    /// seconds (before rapier integrates). Parked, sleeping vehicles are
    /// skipped: nothing about them can change.
    ///
    /// The wheel rays of many vehicles are cast in parallel on the current
    /// thread pool ([`vehicle_model::cast`] only reads the scene); the
    /// impulses follow one vehicle after another in ascending entity order,
    /// so the result is the same as a fully sequential update.
    pub(crate) fn update(&mut self, world: &mut rp::PhysicsWorld, dt: f32) {
        if self.states.is_empty() {
            return;
        }
        let rp::PhysicsWorld {
            broad_phase,
            narrow_phase,
            bodies,
            colliders,
            ..
        } = world;
        let mut active: Vec<&mut VehicleState> = Vec::with_capacity(self.states.len());
        for state in self.states.values_mut() {
            let Some(rb) = bodies.get(state.chassis) else {
                continue;
            };
            if rb.is_sleeping() && !state.driven {
                continue;
            }
            for (spin, wheel) in state.previous_spin.iter_mut().zip(&state.model) {
                *spin = wheel.rotation;
            }
            state.last_dt = dt;
            active.push(state);
        }
        if dt.is_nan() || dt <= 0.0 {
            return;
        }
        {
            let (bodies, colliders) = (&*bodies, &*colliders);
            let dispatcher = narrow_phase.query_dispatcher();
            let cast = |state: &mut &mut VehicleState| {
                let Some(rb) = bodies.get(state.chassis) else {
                    return;
                };
                let filter = rp::QueryFilter::default()
                    .exclude_sensors()
                    .exclude_rigid_body(state.chassis);
                let queries = broad_phase.as_query_pipeline(dispatcher, bodies, colliders, filter);
                vehicle_model::cast(&mut state.model, rb, &queries, &mut state.scratch);
            };
            #[cfg(test)]
            let parallel = !self.sequential;
            #[cfg(not(test))]
            let parallel = true;
            if parallel && active.len() >= PARALLEL_VEHICLES_MIN {
                use rayon::prelude::*;
                active
                    .par_iter_mut()
                    .with_min_len(PARALLEL_VEHICLES_MIN)
                    .for_each(cast);
            } else {
                active.iter_mut().for_each(cast);
            }
        }
        for state in active {
            vehicle_model::respond(&mut state.model, state.chassis, dt, bodies, colliders);
        }
    }
}

impl Physics {
    /// Builds, rebuilds or drops the controllers of every [`Vehicle`] and
    /// copies their controls into the wheels.
    ///
    /// `dirty` (when the sync knows what changed) holds every entity moved,
    /// (de)activated, added, removed or retuned since the last sync, and
    /// their parents: a vehicle whose entity and wheels are not in it keeps
    /// its wheels, and only its controls are copied (scripts set them every
    /// tick).
    pub(crate) fn sync_vehicles(&mut self, world: &World, inactive: &IdSet, dirty: Option<&IdSet>) {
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
            let unchanged = self.vehicles.states.get(&id).is_some_and(|s| {
                s.chassis == chassis
                    && dirty.is_some_and(|dirty| {
                        !dirty.contains(&id) && s.wheels.iter().all(|w| !dirty.contains(&w.entity))
                    })
            });
            if !unchanged {
                let body_pose = (from_rp(rb.translation()), quat_from_rp(rb.rotation()));
                let wheels = self.wheel_specs(world, id, inactive, body_pose);
                let rebuild = self
                    .vehicles
                    .states
                    .get(&id)
                    .is_none_or(|s| s.chassis != chassis || s.wheels != wheels);
                if rebuild {
                    let state = build(chassis, wheels);
                    self.vehicles.states.insert(id, state);
                }
            }
            let vehicle = vehicle.sanitized();
            let Some(state) = self.vehicles.states.get_mut(&id) else {
                continue;
            };
            let driven =
                vehicle.engine_force != 0.0 || vehicle.brake != 0.0 || vehicle.steering != 0.0;
            state.driven = driven;
            for (wheel, spec) in state.model.iter_mut().zip(&state.wheels) {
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

    /// Poses the wheel entities after a step (local transforms under the
    /// vehicle entity). Unchanged wheels are not rewritten.
    pub(crate) fn write_wheel_poses(&mut self, world: &mut World) {
        // The vehicles' world scales first: the writer below borrows the
        // world.
        let scales: Vec<Option<Vec3>> = self
            .vehicles
            .states
            .keys()
            .map(|&vehicle| {
                let scale = world
                    .global_transform(vehicle)
                    .0
                    .to_scale_rotation_translation()
                    .0;
                (scale.is_finite() && scale.min_element().abs() > 1e-9).then_some(scale)
            })
            .collect();
        // One writer with each wheel's cached ECS handle: a few hundred
        // wheel writes a step without an id lookup each.
        let mut writer = world.writer::<Transform>();
        for (state, scale) in self.vehicles.states.values_mut().zip(scales) {
            let Some(parent_scale) = scale else {
                continue;
            };
            for (i, (spec, wheel)) in state.wheels.iter().zip(&state.model).enumerate() {
                let down = spec.mount_rotation * Vec3::NEG_Y;
                let length = wheel.suspension_length;
                let translation = (spec.mount_translation + down * length) / parent_scale;
                let rotation = (spec.mount_rotation
                    * Quat::from_rotation_y(wheel.steering)
                    * Quat::from_rotation_x(wheel.rotation % std::f32::consts::TAU))
                .normalize();
                if !(translation.is_finite() && rotation.is_finite()) {
                    continue;
                }
                if state.written.get(i).copied().flatten() == Some((translation, rotation)) {
                    continue;
                }
                let Some(handle) = state.handles.get_mut(i) else {
                    continue;
                };
                let Some(t) = writer.get_mut_cached(spec.entity, handle) else {
                    continue;
                };
                t.translation = translation;
                t.rotation = rotation;
                if let Some(slot) = state.written.get_mut(i) {
                    *slot = Some((translation, rotation));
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
            let w = state.model.get(i)?;
            let previous = state.previous_spin.get(i).copied().unwrap_or(w.rotation);
            let rpm = if state.last_dt > 0.0 {
                (w.rotation - previous) / state.last_dt * 60.0 / std::f32::consts::TAU
            } else {
                0.0
            };
            Some(WheelReading {
                in_contact: w.in_contact,
                skid: if w.in_contact { w.skid } else { 0.0 },
                rpm: if rpm.is_finite() { rpm } else { 0.0 },
                suspension_length: w.suspension_length,
                contact_point: from_rp(w.contact_point),
                contact_normal: from_rp(w.contact_normal),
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

/// The simulation of `chassis` with `wheels`. The chassis drives along +Z
/// with +Y up; the axle is +X, so a positive engine force pushes forward
/// and a positive steering angle turns left (Godot's convention).
fn build(chassis: rp::RigidBodyHandle, wheels: Vec<WheelSpec>) -> VehicleState {
    let model = wheels
        .iter()
        .map(|spec| {
            let w = spec.tuning;
            Wheel::new(WheelParams {
                mount: to_rp(spec.mount_translation),
                direction: to_rp(spec.mount_rotation * Vec3::NEG_Y),
                axle: to_rp(spec.mount_rotation * Vec3::X),
                radius: w.radius,
                rest_length: w.rest_length,
                travel: w.suspension_travel,
                stiffness: w.suspension_stiffness,
                compression: w.damping_compression,
                relaxation: w.damping_relaxation,
                max_force: w.max_suspension_force,
                friction_slip: w.friction_slip,
                roll_influence: w.roll_influence,
            })
        })
        .collect();
    let n = wheels.len();
    VehicleState {
        model,
        chassis,
        wheels,
        previous_spin: vec![0.0; n],
        last_dt: 0.0,
        driven: false,
        written: vec![None; n],
        handles: vec![HandleCache::default(); n],
        scratch: vehicle_model::CastScratch::default(),
    }
}
