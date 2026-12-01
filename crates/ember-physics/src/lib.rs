//! # ember-physics
//!
//! Rigid-body physics for Ember, built on `rapier3d`.
//!
//! The ECS is the source of truth for *authored* data ([`RigidBody`],
//! [`Collider`], [`Transform`], [`Velocity`]); the physics world is the source
//! of truth for *simulated* poses of dynamic bodies. Each fixed step the
//! runtime calls:
//!
//! 1. [`World::update_global_transforms`]
//! 2. [`Physics::sync_from_world`] — creates, updates and removes bodies and
//!    colliders; detects transform/velocity edits made by scripts or the
//!    editor and teleports bodies accordingly.
//! 3. [`Physics::step`]
//! 4. [`Physics::write_back`] — copies simulated poses and velocities into
//!    the ECS.
//! 5. [`Physics::drain_events`] — collision start/stop events for scripts.
//!
//! A [`Collider`] attaches to the nearest ancestor-or-self entity with a
//! [`RigidBody`]; colliders without any body become static geometry.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::mpsc::{Receiver, channel};

use ember_core::glam::{Affine3A, Quat, Vec3};
use ember_core::{
    BodyType, Collider, ColliderShape, CombineRule, EntityId, GlobalTransform, RigidBody,
    Transform, Velocity, World, world::Uid,
};
use rapier3d::prelude as rp;

/// Relative tolerance for collider scale changes: global scales are
/// decomposed from matrices, so a rotating parent adds rounding noise that
/// must not rebuild the collider every step.
const SCALE_EPSILON: f32 = 1e-5;

fn to_rp(v: Vec3) -> rp::Vector {
    rp::Vector::new(v.x, v.y, v.z)
}

fn from_rp(v: rp::Vector) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

fn quat_to_rp(q: Quat) -> rp::Rotation {
    rp::Rotation::from_xyzw(q.x, q.y, q.z, q.w)
}

fn quat_from_rp(q: &rp::Rotation) -> Quat {
    Quat::from_xyzw(q.x, q.y, q.z, q.w).normalize()
}

fn combine_rule(rule: CombineRule) -> rp::CoefficientCombineRule {
    match rule {
        CombineRule::Average => rp::CoefficientCombineRule::Average,
        CombineRule::Min => rp::CoefficientCombineRule::Min,
        CombineRule::Multiply => rp::CoefficientCombineRule::Multiply,
        CombineRule::Max => rp::CoefficientCombineRule::Max,
    }
}

/// World-space scale of a body's frame: its parent's world scale times its
/// own local scale. Unlike decomposing the body's world matrix, this does
/// not pick up rounding noise when the body rotates.
fn body_scale(world: &World, body: EntityId) -> Vec3 {
    let local = world
        .get::<Transform>(body)
        .map(|t| t.scale)
        .unwrap_or(Vec3::ONE);
    match world.parent(body) {
        Some(p) => {
            world
                .global_transform(p)
                .0
                .to_scale_rotation_translation()
                .0
                * local
        }
        None => local,
    }
}

/// The frame of a collider's shape: `(scale, rotation, translation)` where
/// the pose is relative to its body (or the world for static colliders) and
/// `scale` is the collider entity's world scale.
///
/// For attached colliders the pose is composed from the *local* transforms
/// between the body and the collider, so it stays bit-identical while the
/// body moves; deriving it from world matrices would add rounding noise
/// every step and re-upload unchanged colliders.
fn collider_frame(
    world: &World,
    id: EntityId,
    body: Option<EntityId>,
    offset: Vec3,
) -> (Vec3, Quat, Vec3) {
    let offset = Affine3A::from_translation(offset);
    let relative = match body {
        Some(b) => {
            let mut chain = Affine3A::IDENTITY;
            let mut cursor = Some(id);
            let mut guard = 0;
            while let Some(c) = cursor {
                if c == b || guard > 1024 {
                    break;
                }
                let local = world
                    .get::<Transform>(c)
                    .map(|t| t.to_affine())
                    .unwrap_or(Affine3A::IDENTITY);
                chain = local * chain;
                cursor = world.parent(c);
                guard += 1;
            }
            Affine3A::from_scale(body_scale(world, b)) * chain * offset
        }
        None => world.global_transform(id).0 * offset,
    };
    let (scale, rotation, translation) = relative.to_scale_rotation_translation();
    (scale, rotation.normalize(), translation)
}

/// Returns `true` if two collider scales are equal up to decomposition noise.
fn scale_matches(a: Vec3, b: Vec3) -> bool {
    (a - b).abs().max_element() <= SCALE_EPSILON * a.abs().max(b.abs()).max_element().max(1.0)
}

fn pose(translation: Vec3, rotation: Quat) -> rp::Pose {
    rp::Pose::from_parts(to_rp(translation), quat_to_rp(rotation))
}

/// A collision start/stop event between two entities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactEvent {
    /// Entity owning the first collider.
    pub collider_a: EntityId,
    /// Entity owning the second collider.
    pub collider_b: EntityId,
    /// Body entity of the first collider (equals `collider_a` for static colliders).
    pub body_a: EntityId,
    /// Body entity of the second collider.
    pub body_b: EntityId,
    /// `true` when contact began, `false` when it ended.
    pub started: bool,
    /// At least one of the colliders is a sensor.
    pub sensor: bool,
}

/// Result of a ray cast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    /// Entity owning the hit collider.
    pub entity: EntityId,
    /// Body entity of the hit collider (or the collider entity if static).
    pub body: EntityId,
    /// World-space hit point.
    pub point: Vec3,
    /// Surface normal at the hit point.
    pub normal: Vec3,
    /// Distance along the (normalized) ray.
    pub distance: f32,
}

/// The ECS pose of a body as physics last read or wrote it.
///
/// External edits are detected by comparing the ECS against this snapshot
/// *exactly*. Comparing against the simulated pose instead would need a
/// tolerance (the ECS stores the pose in parent space, so the round trip
/// through the parent matrix adds rounding noise), and any tolerance
/// silently swallows script motions smaller than it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct EcsPose {
    /// Local translation.
    translation: Vec3,
    /// Local rotation.
    rotation: Quat,
    /// World transform of the parent (identity for roots): moving a parent
    /// moves its child bodies.
    parent: Affine3A,
}

impl EcsPose {
    fn read(world: &World, id: EntityId) -> Self {
        let local = world.get::<Transform>(id).map(|t| *t).unwrap_or_default();
        Self {
            translation: local.translation,
            rotation: local.rotation,
            parent: world
                .parent(id)
                .map(|p| world.global_transform(p).0)
                .unwrap_or(Affine3A::IDENTITY),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BodyState {
    handle: rp::RigidBodyHandle,
    authored: RigidBody,
    /// ECS pose at the last sync or write-back, used to detect external edits.
    synced_pose: EcsPose,
    /// [`Velocity`] at the last sync or write-back.
    synced_velocity: Velocity,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ColliderState {
    handle: rp::ColliderHandle,
    authored: Collider,
    scale: Vec3,
    body: Option<EntityId>,
    /// Pose relative to the body (or world pose for static colliders).
    relative_translation: Vec3,
    relative_rotation: Quat,
}

#[derive(Clone, Copy, Debug)]
enum Command {
    ForceAtPoint(Vec3, Vec3),
    ImpulseAtPoint(Vec3, Vec3),
    Force(Vec3),
    Impulse(Vec3),
    Torque(Vec3),
    TorqueImpulse(Vec3),
}

/// The physics simulation for one world.
pub struct Physics {
    world: rp::PhysicsWorld,
    bodies: BTreeMap<EntityId, BodyState>,
    colliders: BTreeMap<EntityId, ColliderState>,
    collider_entities: HashMap<rp::ColliderHandle, EntityId>,
    pending: Vec<(EntityId, Command)>,
    collision_rx: Receiver<rp::CollisionEvent>,
    collector: rp::ChannelEventCollector,
    _force_rx: Receiver<rp::ContactForceEvent>,
    _tear_rx: Receiver<rp::SoftBodyTearEvent>,
    events: Vec<ContactEvent>,
    needs_query_update: bool,
}

impl std::fmt::Debug for Physics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Physics")
            .field("bodies", &self.bodies.len())
            .field("colliders", &self.colliders.len())
            .field("gravity", &self.gravity())
            .finish()
    }
}

impl Default for Physics {
    fn default() -> Self {
        Self::new(Vec3::new(0.0, -9.81, 0.0))
    }
}

impl Physics {
    /// An empty simulation with the given gravity.
    pub fn new(gravity: Vec3) -> Self {
        let (ctx, collision_rx) = channel();
        let (ftx, force_rx) = channel();
        let (ttx, tear_rx) = channel();
        let mut world = rp::PhysicsWorld::new();
        world.gravity = to_rp(gravity);
        Self {
            world,
            bodies: BTreeMap::new(),
            colliders: BTreeMap::new(),
            collider_entities: HashMap::new(),
            pending: Vec::new(),
            collision_rx,
            collector: rp::ChannelEventCollector::new(ctx, ftx, ttx),
            _force_rx: force_rx,
            _tear_rx: tear_rx,
            events: Vec::new(),
            needs_query_update: false,
        }
    }

    /// Gravity acceleration.
    pub fn gravity(&self) -> Vec3 {
        from_rp(self.world.gravity)
    }

    /// Sets the gravity acceleration.
    pub fn set_gravity(&mut self, gravity: Vec3) {
        self.world.gravity = to_rp(gravity);
        self.world.wake_up_all(true);
    }

    /// Number of simulated rigid bodies.
    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    /// Number of colliders.
    pub fn collider_count(&self) -> usize {
        self.colliders.len()
    }

    /// Returns `true` if the entity has a simulated body.
    pub fn has_body(&self, id: EntityId) -> bool {
        self.bodies.contains_key(&id)
    }

    /// Removes every body and collider (gravity and solver substeps are
    /// kept).
    pub fn clear(&mut self) {
        let gravity = self.gravity();
        let substeps = self.solver_substeps();
        *self = Physics::new(gravity);
        self.set_solver_substeps(substeps);
    }

    /// Solver substeps per [`Physics::step`] (default 4).
    pub fn solver_substeps(&self) -> u32 {
        self.world.integration_parameters.num_solver_iterations as u32
    }

    /// Sets the solver substeps per step, clamped to `1..=16`.
    ///
    /// Rapier splits each step into this many substeps and integrates
    /// external forces in each, so a constant force `f` on a body of mass
    /// `m` advances it by `v*dt + (f/m)*dt*dt*(n+1)/(2n)` per step. With one
    /// substep the step is exactly symplectic Euler, which conserves the
    /// energy of orbits driven by position-dependent forces (script gravity)
    /// over long runs; more substeps make contacts and stacks stiffer.
    pub fn set_solver_substeps(&mut self, substeps: u32) {
        self.world.integration_parameters.num_solver_iterations = substeps.clamp(1, 16) as usize;
    }

    fn body_entity_for(world: &World, id: EntityId) -> Option<EntityId> {
        let mut cursor = Some(id);
        let mut guard = 0;
        while let Some(c) = cursor {
            if world.has::<RigidBody>(c) {
                return Some(c);
            }
            guard += 1;
            if guard > 1024 {
                return None;
            }
            cursor = world.parent(c);
        }
        None
    }

    fn remove_body(&mut self, id: EntityId) {
        if let Some(state) = self.bodies.remove(&id) {
            // Keep attached colliders alive only long enough to be rebuilt.
            self.world.remove_body_with_colliders(state.handle, false);
            let attached: Vec<EntityId> = self
                .colliders
                .iter()
                .filter(|(_, c)| c.body == Some(id))
                .map(|(e, _)| *e)
                .collect();
            for c in attached {
                self.remove_collider(c);
            }
        }
    }

    fn remove_collider(&mut self, id: EntityId) {
        if let Some(state) = self.colliders.remove(&id) {
            self.world.remove_collider(state.handle);
            // Keep the handle mapping until pending events are drained so
            // "stopped" events for removed colliders can still be resolved.
        }
    }

    fn build_body(
        authored: &RigidBody,
        translation: Vec3,
        rotation: Quat,
        velocity: Velocity,
    ) -> rp::RigidBody {
        let ty = match authored.body_type {
            BodyType::Dynamic => rp::RigidBodyType::Dynamic,
            BodyType::Fixed => rp::RigidBodyType::Fixed,
            BodyType::KinematicPosition => rp::RigidBodyType::KinematicPositionBased,
            BodyType::KinematicVelocity => rp::RigidBodyType::KinematicVelocityBased,
        };
        let mut b = rp::RigidBodyBuilder::new(ty)
            .pose(pose(translation, rotation))
            .linear_damping(authored.linear_damping.max(0.0))
            .angular_damping(authored.angular_damping.max(0.0))
            .gravity_scale(authored.gravity_scale)
            .ccd_enabled(authored.ccd)
            .can_sleep(authored.can_sleep)
            .linvel(to_rp(velocity.linear))
            .angvel(to_rp(velocity.angular));
        if authored.additional_mass > 0.0 {
            b = b.additional_mass(authored.additional_mass);
        }
        if authored.lock_rotations {
            b = b.lock_rotations();
        }
        b.build()
    }

    fn build_collider(authored: &Collider, scale: Vec3, id: EntityId) -> rp::Collider {
        let s = scale.abs().max(Vec3::splat(1e-4));
        let radial = s.x.max(s.z);
        let builder = match authored.shape {
            ColliderShape::Box { half_extents } => {
                let h = (half_extents * s).max(Vec3::splat(1e-4));
                rp::ColliderBuilder::cuboid(h.x, h.y, h.z)
            }
            ColliderShape::Sphere { radius } => {
                rp::ColliderBuilder::ball((radius * s.max_element()).max(1e-4))
            }
            ColliderShape::Capsule {
                half_height,
                radius,
            } => rp::ColliderBuilder::capsule_y(
                (half_height * s.y).max(0.0),
                (radius * radial).max(1e-4),
            ),
            ColliderShape::Cylinder {
                half_height,
                radius,
            } => rp::ColliderBuilder::cylinder(
                (half_height * s.y).max(1e-4),
                (radius * radial).max(1e-4),
            ),
        };
        builder
            .friction(authored.friction.max(0.0))
            .friction_combine_rule(combine_rule(authored.friction_combine))
            .restitution(authored.restitution.clamp(0.0, 1.0))
            .density(authored.density.max(1e-6))
            .sensor(authored.is_sensor)
            .active_events(rp::ActiveEvents::COLLISION_EVENTS)
            .active_collision_types(
                rp::ActiveCollisionTypes::default() | rp::ActiveCollisionTypes::KINEMATIC_FIXED,
            )
            .user_data(u128::from(id.0))
            .build()
    }

    /// Creates, updates and removes physics objects to match the ECS. Expects
    /// global transforms to be up to date.
    pub fn sync_from_world(&mut self, world: &World) {
        // ---- Bodies ---------------------------------------------------------
        let mut live_bodies = HashSet::new();
        let mut body_entities: Vec<(EntityId, RigidBody)> = world
            .ecs()
            .query::<(&Uid, &RigidBody)>()
            .iter()
            .map(|(u, rb)| (u.0, *rb))
            .collect();
        // Deterministic insertion order keeps the simulation reproducible.
        body_entities.sort_unstable_by_key(|(id, _)| *id);
        for (id, authored) in body_entities {
            live_bodies.insert(id);
            let global = world
                .get::<GlobalTransform>(id)
                .map(|g| g.to_transform())
                .unwrap_or_default();
            let velocity = world.get::<Velocity>(id).map(|v| *v).unwrap_or_default();
            let rebuild = self.bodies.get(&id).is_none_or(|s| s.authored != authored);
            if rebuild {
                // Keep the simulated velocity across the rebuild unless the
                // `Velocity` component was edited since the last sync.
                let previous_velocity = self.bodies.get(&id).and_then(|s| {
                    if velocity != s.synced_velocity {
                        return None;
                    }
                    self.world.bodies.get(s.handle).map(|b| Velocity {
                        linear: from_rp(b.linvel()),
                        angular: from_rp(b.angvel()),
                    })
                });
                self.remove_body(id);
                let v = previous_velocity.unwrap_or(velocity);
                let body = Self::build_body(&authored, global.translation, global.rotation, v);
                let handle = self.world.insert_body(body);
                self.bodies.insert(
                    id,
                    BodyState {
                        handle,
                        authored,
                        synced_pose: EcsPose::read(world, id),
                        synced_velocity: v,
                    },
                );
                self.needs_query_update = true;
                continue;
            }
            let Some(state) = self.bodies.get_mut(&id) else {
                continue;
            };
            let Some(body) = self.world.bodies.get_mut(state.handle) else {
                continue;
            };
            let ecs_pose = EcsPose::read(world, id);
            if ecs_pose != state.synced_pose {
                if authored.body_type == BodyType::KinematicPosition {
                    body.set_next_kinematic_position(pose(global.translation, global.rotation));
                } else {
                    body.set_position(pose(global.translation, global.rotation), true);
                    self.needs_query_update = true;
                }
                state.synced_pose = ecs_pose;
            }
            if velocity != state.synced_velocity {
                body.set_linvel(to_rp(velocity.linear), true);
                body.set_angvel(to_rp(velocity.angular), true);
                state.synced_velocity = velocity;
            }
        }
        let stale: Vec<EntityId> = self
            .bodies
            .keys()
            .filter(|id| !live_bodies.contains(id))
            .copied()
            .collect();
        for id in stale {
            self.remove_body(id);
            self.needs_query_update = true;
        }

        // ---- Colliders ------------------------------------------------------
        let mut live_colliders = HashSet::new();
        let mut collider_entities: Vec<(EntityId, Collider)> = world
            .ecs()
            .query::<(&Uid, &Collider)>()
            .iter()
            .map(|(u, c)| (u.0, *c))
            .collect();
        collider_entities.sort_unstable_by_key(|(id, _)| *id);
        for (id, authored) in collider_entities {
            live_colliders.insert(id);
            let body_entity = Self::body_entity_for(world, id);
            let (scale, rel_rot, rel_trans) =
                collider_frame(world, id, body_entity, authored.offset);

            let existing = self.colliders.get(&id).copied();
            let body_handle = body_entity
                .and_then(|b| self.bodies.get(&b))
                .map(|s| s.handle);
            let needs_rebuild = match existing {
                None => true,
                Some(s) => {
                    s.authored != authored
                        || s.body != body_entity
                        || !scale_matches(s.scale, scale)
                        || self.world.colliders.get(s.handle).is_none()
                }
            };
            if needs_rebuild {
                self.remove_collider(id);
                let mut collider = Self::build_collider(&authored, scale, id);
                collider.set_position(pose(rel_trans, rel_rot));
                let handle = self.world.insert_collider(collider, body_handle);
                if let Some(c) = self.world.colliders.get_mut(handle) {
                    if body_handle.is_some() {
                        c.set_position_wrt_parent(pose(rel_trans, rel_rot));
                    } else {
                        c.set_position(pose(rel_trans, rel_rot));
                    }
                }
                self.collider_entities.insert(handle, id);
                self.colliders.insert(
                    id,
                    ColliderState {
                        handle,
                        authored,
                        scale,
                        body: body_entity,
                        relative_translation: rel_trans,
                        relative_rotation: rel_rot,
                    },
                );
                self.needs_query_update = true;
            } else if let Some(state) = self.colliders.get_mut(&id) {
                let moved =
                    rel_trans != state.relative_translation || rel_rot != state.relative_rotation;
                if moved && let Some(c) = self.world.colliders.get_mut(state.handle) {
                    if state.body.is_some() {
                        c.set_position_wrt_parent(pose(rel_trans, rel_rot));
                    } else {
                        c.set_position(pose(rel_trans, rel_rot));
                    }
                    state.relative_translation = rel_trans;
                    state.relative_rotation = rel_rot;
                    self.needs_query_update = true;
                }
            }
        }
        let stale: Vec<EntityId> = self
            .colliders
            .keys()
            .filter(|id| !live_colliders.contains(id))
            .copied()
            .collect();
        for id in stale {
            self.remove_collider(id);
            self.needs_query_update = true;
        }

        // ---- Deferred commands ---------------------------------------------
        for (id, cmd) in std::mem::take(&mut self.pending) {
            self.apply_command(id, cmd);
        }

        if self.needs_query_update {
            self.refresh_query_aabbs();
            self.needs_query_update = false;
        }
    }

    /// Pushes up-to-date AABBs of every collider into the broad-phase BVH so
    /// that scene queries (ray casts, overlaps) see bodies created or
    /// teleported since the last step. The next step's broad-phase update
    /// accounts for these changes, so no contact events are lost.
    fn refresh_query_aabbs(&mut self) {
        for state in self.colliders.values() {
            let world_pose = match state.body.and_then(|b| self.bodies.get(&b)) {
                Some(body_state) => {
                    let Some(body) = self.world.bodies.get(body_state.handle) else {
                        continue;
                    };
                    let bt = from_rp(body.translation());
                    let br = quat_from_rp(body.rotation());
                    pose(
                        bt + br * state.relative_translation,
                        br * state.relative_rotation,
                    )
                }
                None => pose(state.relative_translation, state.relative_rotation),
            };
            let Some(collider) = self.world.colliders.get(state.handle) else {
                continue;
            };
            let aabb = collider.shape().compute_aabb(&world_pose);
            self.world
                .broad_phase
                .set_aabb(&self.world.integration_parameters, state.handle, aabb);
        }
    }

    fn apply_command(&mut self, id: EntityId, cmd: Command) -> bool {
        let Some(state) = self.bodies.get(&id) else {
            return false;
        };
        let Some(body) = self.world.bodies.get_mut(state.handle) else {
            return false;
        };
        match cmd {
            Command::ForceAtPoint(f, p) => body.add_force_at_point(to_rp(f), to_rp(p), true),
            Command::ImpulseAtPoint(i, p) => body.apply_impulse_at_point(to_rp(i), to_rp(p), true),
            Command::Force(f) => body.add_force(to_rp(f), true),
            Command::Impulse(i) => body.apply_impulse(to_rp(i), true),
            Command::Torque(t) => body.add_torque(to_rp(t), true),
            Command::TorqueImpulse(t) => body.apply_torque_impulse(to_rp(t), true),
        }
        true
    }

    fn command(&mut self, id: EntityId, cmd: Command) {
        if !self.apply_command(id, cmd) {
            self.pending.push((id, cmd));
        }
    }

    /// Adds a continuous force (cleared after each step). Applied on the next
    /// sync if the body does not exist yet.
    pub fn add_force(&mut self, id: EntityId, force: Vec3) {
        self.command(id, Command::Force(force));
    }

    /// Applies an instantaneous impulse.
    pub fn apply_impulse(&mut self, id: EntityId, impulse: Vec3) {
        self.command(id, Command::Impulse(impulse));
    }

    /// Adds a continuous force at a world-space point (produces torque),
    /// e.g. for wheel suspension. Cleared after each step.
    pub fn add_force_at_point(&mut self, id: EntityId, force: Vec3, point: Vec3) {
        self.command(id, Command::ForceAtPoint(force, point));
    }

    /// Applies an instantaneous impulse at a world-space point.
    pub fn apply_impulse_at_point(&mut self, id: EntityId, impulse: Vec3, point: Vec3) {
        self.command(id, Command::ImpulseAtPoint(impulse, point));
    }

    /// Velocity of the body's material point at `point` (world space).
    pub fn velocity_at_point(&self, id: EntityId, point: Vec3) -> Option<Vec3> {
        let s = self.bodies.get(&id)?;
        self.world
            .bodies
            .get(s.handle)
            .map(|b| from_rp(b.velocity_at_point(to_rp(point))))
    }

    /// Adds a continuous torque (cleared after each step).
    pub fn add_torque(&mut self, id: EntityId, torque: Vec3) {
        self.command(id, Command::Torque(torque));
    }

    /// Applies an instantaneous angular impulse.
    pub fn apply_torque_impulse(&mut self, id: EntityId, impulse: Vec3) {
        self.command(id, Command::TorqueImpulse(impulse));
    }

    /// Sets an entity's velocities (`None` keeps the current value): the
    /// [`Velocity`] component is updated and, if the body already exists,
    /// the simulated body changes immediately so reads in the same frame
    /// see the new value.
    pub fn set_velocity(
        &mut self,
        world: &mut World,
        id: EntityId,
        linear: Option<Vec3>,
        angular: Option<Vec3>,
    ) {
        let mut vel = world.get::<Velocity>(id).map(|v| *v).unwrap_or_default();
        if let Some(state) = self.bodies.get_mut(&id)
            && let Some(body) = self.world.bodies.get_mut(state.handle)
        {
            vel.linear = from_rp(body.linvel());
            vel.angular = from_rp(body.angvel());
            if let Some(l) = linear {
                body.set_linvel(to_rp(l), true);
            }
            if let Some(a) = angular {
                body.set_angvel(to_rp(a), true);
            }
            if let Some(l) = linear {
                vel.linear = l;
            }
            if let Some(a) = angular {
                vel.angular = a;
            }
            state.synced_velocity = vel;
        } else {
            if let Some(l) = linear {
                vel.linear = l;
            }
            if let Some(a) = angular {
                vel.angular = a;
            }
        }
        let _ = world.insert(id, vel);
    }

    /// Current linear velocity of a body.
    pub fn linear_velocity(&self, id: EntityId) -> Option<Vec3> {
        let s = self.bodies.get(&id)?;
        self.world.bodies.get(s.handle).map(|b| from_rp(b.linvel()))
    }

    /// Current angular velocity of a body.
    pub fn angular_velocity(&self, id: EntityId) -> Option<Vec3> {
        let s = self.bodies.get(&id)?;
        self.world.bodies.get(s.handle).map(|b| from_rp(b.angvel()))
    }

    /// Simulated world pose (translation, rotation) of a body.
    pub fn body_pose(&self, id: EntityId) -> Option<(Vec3, Quat)> {
        let s = self.bodies.get(&id)?;
        self.world
            .bodies
            .get(s.handle)
            .map(|b| (from_rp(b.translation()), quat_from_rp(b.rotation())))
    }

    /// Mass of a body in kilograms.
    pub fn mass(&self, id: EntityId) -> Option<f32> {
        let s = self.bodies.get(&id)?;
        self.world.bodies.get(s.handle).map(|b| b.mass())
    }

    /// Returns `true` if the body is asleep.
    pub fn is_sleeping(&self, id: EntityId) -> Option<bool> {
        let s = self.bodies.get(&id)?;
        self.world.bodies.get(s.handle).map(|b| b.is_sleeping())
    }

    /// Advances the simulation by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        if !(dt.is_finite() && dt > 0.0) {
            return;
        }
        self.world.integration_parameters.dt = dt;
        self.world.step_with_events(&(), &self.collector);
        self.collect_events();
        for state in self.bodies.values() {
            if let Some(b) = self.world.bodies.get_mut(state.handle) {
                b.reset_forces(false);
                b.reset_torques(false);
            }
        }
    }

    fn collect_events(&mut self) {
        while let Ok(ev) = self.collision_rx.try_recv() {
            let (h1, h2, flags, started) = match ev {
                rp::CollisionEvent::Started(a, b, f) => (a, b, f, true),
                rp::CollisionEvent::Stopped(a, b, f) => (a, b, f, false),
            };
            let (Some(&a), Some(&b)) = (
                self.collider_entities.get(&h1),
                self.collider_entities.get(&h2),
            ) else {
                continue;
            };
            let body_of = |e: EntityId, colliders: &BTreeMap<EntityId, ColliderState>| {
                colliders.get(&e).and_then(|c| c.body).unwrap_or(e)
            };
            self.events.push(ContactEvent {
                collider_a: a,
                collider_b: b,
                body_a: body_of(a, &self.colliders),
                body_b: body_of(b, &self.colliders),
                started,
                sensor: flags.contains(rp::CollisionEventFlags::SENSOR),
            });
        }
        // Drop mappings of colliders that no longer exist.
        let colliders = &self.world.colliders;
        self.collider_entities
            .retain(|h, _| colliders.get(*h).is_some());
    }

    /// Takes the collision events produced since the last call.
    pub fn drain_events(&mut self) -> Vec<ContactEvent> {
        std::mem::take(&mut self.events)
    }

    /// Writes simulated poses and velocities of dynamic and kinematic bodies
    /// back into the ECS ([`Transform`] relative to the parent, [`Velocity`]).
    pub fn write_back(&mut self, world: &mut World) {
        // Parents before children so each child is converted against its
        // parent's already-updated world transform.
        let mut ids: Vec<(usize, EntityId)> = self
            .bodies
            .keys()
            .map(|id| {
                let mut depth = 0;
                let mut cursor = world.parent(*id);
                while let Some(p) = cursor {
                    depth += 1;
                    if depth > 1024 {
                        break;
                    }
                    cursor = world.parent(p);
                }
                (depth, *id)
            })
            .collect();
        ids.sort_unstable();
        let mut written = Vec::with_capacity(ids.len());
        let mut synced_depth = 0;
        for (depth, id) in ids {
            if depth > synced_depth {
                // Parents at shallower depths were written; refresh globals
                // once per level instead of once per body.
                world.update_global_transforms();
                synced_depth = depth;
            }
            let Some(state) = self.bodies.get(&id).copied() else {
                continue;
            };
            if state.authored.body_type == BodyType::Fixed {
                continue;
            }
            let Some(body) = self.world.bodies.get(state.handle) else {
                continue;
            };
            let translation = from_rp(body.translation());
            let rotation = quat_from_rp(body.rotation());
            let velocity = Velocity {
                linear: from_rp(body.linvel()),
                angular: from_rp(body.angvel()),
            };
            let mut t = world.get::<Transform>(id).map(|t| *t).unwrap_or_default();
            // Only the pose is simulated: convert it into parent space and
            // keep the authored local scale untouched.
            match world.parent(id) {
                Some(p) => {
                    let parent = world.global_transform(p).0;
                    if parent.matrix3.determinant().abs() < 1e-12 {
                        continue;
                    }
                    let (_, parent_rot, _) = parent.to_scale_rotation_translation();
                    t.translation = parent.inverse().transform_point3(translation);
                    t.rotation = (parent_rot.normalize().inverse() * rotation).normalize();
                }
                None => {
                    t.translation = translation;
                    t.rotation = rotation;
                }
            }
            let _ = world.insert(id, t);
            let _ = world.insert(id, velocity);
            if let Some(s) = self.bodies.get_mut(&id) {
                s.synced_velocity = velocity;
            }
            written.push(id);
        }
        world.update_global_transforms();
        // Snapshot the poses exactly as the ECS now stores them (after the
        // parents were written too), so the next sync recognizes them as
        // untouched.
        for id in written {
            let pose = EcsPose::read(world, id);
            if let Some(s) = self.bodies.get_mut(&id) {
                s.synced_pose = pose;
            }
        }
    }

    fn hit_from(
        &self,
        handle: rp::ColliderHandle,
        origin: Vec3,
        dir: Vec3,
        toi: f32,
        normal: Vec3,
    ) -> Option<RayHit> {
        let entity = *self.collider_entities.get(&handle)?;
        let body = self
            .colliders
            .get(&entity)
            .and_then(|c| c.body)
            .unwrap_or(entity);
        Some(RayHit {
            entity,
            body,
            point: origin + dir * toi,
            normal,
            distance: toi,
        })
    }

    /// Casts a ray and returns the closest hit. `exclude` ignores one entity's
    /// body (e.g. the caster itself). Sensors are ignored.
    pub fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        exclude: Option<EntityId>,
    ) -> Option<RayHit> {
        let dir = direction.normalize_or_zero();
        if dir == Vec3::ZERO
            || !max_distance.is_finite()
            || max_distance <= 0.0
            || !origin.is_finite()
        {
            return None;
        }
        let ray = rp::Ray::new(to_rp(origin), to_rp(dir));
        let mut filter = rp::QueryFilter::default().exclude_sensors();
        if let Some(ex) = exclude {
            if let Some(b) = self.bodies.get(&ex) {
                filter = filter.exclude_rigid_body(b.handle);
            }
            if let Some(c) = self.colliders.get(&ex) {
                filter = filter.exclude_collider(c.handle);
            }
        }
        let (handle, hit) = self
            .world
            .cast_ray_and_get_normal(&ray, max_distance, true, filter)?;
        self.hit_from(handle, origin, dir, hit.time_of_impact, from_rp(hit.normal))
    }

    /// Casts a ray and returns every hit sorted by distance.
    pub fn raycast_all(&self, origin: Vec3, direction: Vec3, max_distance: f32) -> Vec<RayHit> {
        let dir = direction.normalize_or_zero();
        if dir == Vec3::ZERO
            || !max_distance.is_finite()
            || max_distance <= 0.0
            || !origin.is_finite()
        {
            return Vec::new();
        }
        let ray = rp::Ray::new(to_rp(origin), to_rp(dir));
        let mut hits: Vec<RayHit> = self
            .world
            .intersect_ray(
                ray,
                max_distance,
                true,
                rp::QueryFilter::default().exclude_sensors(),
            )
            .filter_map(|(h, _, i)| {
                self.hit_from(h, origin, dir, i.time_of_impact, from_rp(i.normal))
            })
            .collect();
        hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        hits
    }

    /// Entities whose colliders overlap a sphere.
    pub fn overlap_sphere(&self, center: Vec3, radius: f32) -> Vec<EntityId> {
        if !(radius.is_finite() && radius > 0.0 && center.is_finite()) {
            return Vec::new();
        }
        let shape = rp::Ball::new(radius);
        let mut out: Vec<EntityId> = self
            .world
            .intersect_shape(
                pose(center, Quat::IDENTITY),
                &shape,
                rp::QueryFilter::default(),
            )
            .filter_map(|(h, _)| self.collider_entities.get(&h).copied())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod tests;
