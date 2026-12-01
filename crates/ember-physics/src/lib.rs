//! # ember-physics
//!
//! Rigid-body physics for Ember, built on `rapier3d`.
//!
//! The ECS is the source of truth for *authored* data ([`RigidBody`],
//! [`Collider`], [`MeshCollider`], [`Joint`], [`Transform`], [`Velocity`]);
//! the physics world is the source of truth for *simulated* poses of dynamic
//! bodies. Each fixed step the runtime calls:
//!
//! 1. [`World::update_global_transforms`]
//! 2. [`Physics::sync_from_world`] — creates, updates and removes bodies,
//!    colliders and joints; detects transform/velocity edits made by scripts
//!    or the editor and teleports bodies accordingly.
//! 3. [`Physics::step`]
//! 4. [`Physics::write_back`] — copies simulated poses and velocities into
//!    the ECS (and removes broken joints).
//! 5. [`Physics::drain_events`], [`Physics::drain_impacts`] and
//!    [`Physics::drain_joint_breaks`] — events for scripts.
//!
//! Once per rendered frame, [`Physics::update_interpolation`] stores the
//! pose each body should be *drawn* at (interpolated between the last two
//! steps) without touching what scripts read.
//!
//! A [`Collider`] attaches to the nearest ancestor-or-self entity with a
//! [`RigidBody`]; colliders without any body become static geometry.
//!
//! ## Detecting edits
//!
//! Scripts move bodies by writing their [`Transform`]. After every
//! write-back the physics remembers the exact local pose (and parent frame)
//! it stored, and the next sync treats *any* difference as an edit. There is
//! deliberately no tolerance: a tolerance would silently drop slow scripted
//! motions, and the snapshot comparison never sees rounding noise because it
//! compares the ECS with itself.
//!
//! ## Problems in authored data
//!
//! Invalid mesh colliders, joints without bodies and similar problems never
//! panic or stop the game: the object is left out and a message is queued
//! for [`Physics::drain_diagnostics`] (once per problem, not every step).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ember_core::glam::{Affine3A, Quat, Vec3};
use ember_core::{
    BodyType, Collider, ColliderShape, CombineRule, EntityId, InterpolatedPose, MeshCollider,
    MeshColliderShape, RigidBody, Transform, Velocity, World, world::Uid,
};
use rapier3d::prelude as rp;

mod character;
mod convert;
mod error;
mod events;
mod joints;
mod queries;
mod shapes;

pub use character::{CharacterMove, MAX_CHARACTER_DT};
pub use error::PhysicsError;
pub use events::{ContactEvent, ContactImpact, JointBreak};
pub use queries::{QueryOptions, QueryShape, RayHit};
pub use shapes::{MAX_MESH_TRIANGLES, MAX_MESH_VERTICES, MeshGeometry, MeshProvider};

use character::CharacterState;
use convert::{from_rp, pose, quat_from_rp, rigid, to_rp};
use events::EventCollector;
use joints::JointState;
use shapes::{MeshShapeKey, ShapeCache};

/// Relative tolerance for collider scale changes: global scales are
/// decomposed from matrices, so a rotating parent adds rounding noise that
/// must not rebuild the collider every step.
const SCALE_EPSILON: f32 = 1e-5;

/// Most diagnostics kept while nobody drains them.
const MAX_PENDING_DIAGNOSTICS: usize = 256;

fn combine_rule(rule: CombineRule) -> rp::CoefficientCombineRule {
    match rule {
        CombineRule::Average => rp::CoefficientCombineRule::Average,
        CombineRule::Min => rp::CoefficientCombineRule::Min,
        CombineRule::Multiply => rp::CoefficientCombineRule::Multiply,
        CombineRule::Max => rp::CoefficientCombineRule::Max,
    }
}

/// The nearest ancestor-or-self entity with a [`RigidBody`].
pub(crate) fn body_entity_for(world: &World, id: EntityId) -> Option<EntityId> {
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
    collider: &Collider,
) -> (Vec3, Quat, Vec3) {
    let offset = Affine3A::from_translation(if collider.offset.is_finite() {
        collider.offset
    } else {
        Vec3::ZERO
    });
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
    let extra = sanitized_rotation(collider.rotation);
    (
        scale,
        (rotation.normalize() * extra).normalize(),
        translation,
    )
}

/// A unit rotation from authored data (identity for NaN or zero
/// quaternions, which only invalid files contain).
pub(crate) fn sanitized_rotation(q: Quat) -> Quat {
    if q.is_finite() && q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        Quat::IDENTITY
    }
}

/// Bit-exact float equality. Authored data is compared with this so a NaN
/// (which only invalid files can contain) equals itself; with `==` such an
/// object would look edited, and be rebuilt, on every sync.
fn same_f32(a: f32, b: f32) -> bool {
    a.to_bits() == b.to_bits()
}

fn same_vec3(a: Vec3, b: Vec3) -> bool {
    same_f32(a.x, b.x) && same_f32(a.y, b.y) && same_f32(a.z, b.z)
}

fn same_quat(a: Quat, b: Quat) -> bool {
    same_f32(a.x, b.x) && same_f32(a.y, b.y) && same_f32(a.z, b.z) && same_f32(a.w, b.w)
}

/// Bit-exact equality of authored rigid bodies.
fn same_body(a: &RigidBody, b: &RigidBody) -> bool {
    a.body_type == b.body_type
        && same_f32(a.additional_mass, b.additional_mass)
        && same_f32(a.linear_damping, b.linear_damping)
        && same_f32(a.angular_damping, b.angular_damping)
        && same_f32(a.gravity_scale, b.gravity_scale)
        && a.lock_rotations == b.lock_rotations
        && a.ccd == b.ccd
        && a.can_sleep == b.can_sleep
        && a.lock_translation == b.lock_translation
        && a.lock_rotation == b.lock_rotation
        && same_f32(a.mass, b.mass)
        && match (a.center_of_mass, b.center_of_mass) {
            (Some(x), Some(y)) => same_vec3(x, y),
            (None, None) => true,
            _ => false,
        }
        && a.interpolate == b.interpolate
}

/// Bit-exact equality of authored colliders.
fn same_collider(a: &Collider, b: &Collider) -> bool {
    let shape = match (a.shape, b.shape) {
        (ColliderShape::Box { half_extents: x }, ColliderShape::Box { half_extents: y }) => {
            same_vec3(x, y)
        }
        (ColliderShape::Sphere { radius: x }, ColliderShape::Sphere { radius: y }) => {
            same_f32(x, y)
        }
        (
            ColliderShape::Capsule {
                half_height: h1,
                radius: r1,
            },
            ColliderShape::Capsule {
                half_height: h2,
                radius: r2,
            },
        )
        | (
            ColliderShape::Cylinder {
                half_height: h1,
                radius: r1,
            },
            ColliderShape::Cylinder {
                half_height: h2,
                radius: r2,
            },
        ) => same_f32(h1, h2) && same_f32(r1, r2),
        _ => false,
    };
    shape
        && same_vec3(a.offset, b.offset)
        && same_quat(a.rotation, b.rotation)
        && same_f32(a.friction, b.friction)
        && a.friction_combine == b.friction_combine
        && same_f32(a.restitution, b.restitution)
        && same_f32(a.density, b.density)
        && a.is_sensor == b.is_sensor
        && a.layers == b.layers
        && a.mask == b.mask
        && same_f32(a.contact_force_threshold, b.contact_force_threshold)
}

/// Bit-exact equality of mesh collider shapes.
fn same_mesh(a: Option<&MeshCollider>, b: Option<&MeshCollider>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return a.is_none() && b.is_none();
    };
    match (&a.shape, &b.shape) {
        (
            MeshColliderShape::Heightfield {
                rows: r1,
                cols: c1,
                heights: h1,
                size: s1,
            },
            MeshColliderShape::Heightfield {
                rows: r2,
                cols: c2,
                heights: h2,
                size: s2,
            },
        ) => {
            r1 == r2
                && c1 == c2
                && same_vec3(*s1, *s2)
                && h1.len() == h2.len()
                && h1.iter().zip(h2).all(|(x, y)| same_f32(*x, *y))
        }
        (x, y) => x == y,
    }
}

/// Returns `true` if two collider scales are equal up to decomposition noise.
fn scale_matches(a: Vec3, b: Vec3) -> bool {
    (a - b).abs().max_element() <= SCALE_EPSILON * a.abs().max(b.abs()).max_element().max(1.0)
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
    /// World pose before the last step (for render interpolation).
    previous: (Vec3, Quat),
    /// World pose after the last step.
    current: (Vec3, Quat),
}

/// `velocity` with the components along locked axes removed. Rapier stops
/// forces from acting on a locked axis but keeps any velocity a body already
/// has along it, so a locked body given an initial or scripted velocity
/// would still drift.
fn without_locked(rb: &RigidBody, velocity: Velocity) -> Velocity {
    let keep = |locked: [bool; 3], all: bool| {
        Vec3::new(
            if all || locked[0] { 0.0 } else { 1.0 },
            if all || locked[1] { 0.0 } else { 1.0 },
            if all || locked[2] { 0.0 } else { 1.0 },
        )
    };
    Velocity {
        linear: velocity.linear * keep(rb.lock_translation, false),
        angular: velocity.angular * keep(rb.lock_rotation, rb.lock_rotations),
    }
}

/// `true` if the authored body overrides the mass properties its colliders
/// would give it.
fn explicit_mass(rb: &RigidBody) -> bool {
    (rb.mass.is_finite() && rb.mass > 0.0) || rb.center_of_mass.is_some_and(|c| c.is_finite())
}

#[derive(Clone, Debug, PartialEq)]
struct ColliderState {
    /// `None` when the shape could not be built (see the diagnostics).
    handle: Option<rp::ColliderHandle>,
    authored: Collider,
    /// The mesh shape replacing `authored.shape`, if any.
    mesh: Option<MeshCollider>,
    scale: Vec3,
    body: Option<EntityId>,
    /// Built without density because the body sets its mass explicitly.
    massless: bool,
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

/// Problems with authored data, reported once each.
#[derive(Debug, Default)]
struct Diagnostics {
    reported: BTreeMap<(EntityId, &'static str), String>,
    pending: Vec<String>,
}

impl Diagnostics {
    /// Queues `message` unless the same message was already reported for
    /// this entity and area.
    fn report(&mut self, id: EntityId, area: &'static str, message: String) {
        if self.reported.get(&(id, area)) == Some(&message) {
            return;
        }
        log::warn!("{message}");
        if self.pending.len() < MAX_PENDING_DIAGNOSTICS {
            self.pending.push(message.clone());
        }
        self.reported.insert((id, area), message);
    }

    /// Forgets a resolved problem so it is reported again if it returns.
    fn clear(&mut self, id: EntityId, area: &'static str) {
        self.reported.remove(&(id, area));
    }
}

/// The physics simulation for one world.
pub struct Physics {
    world: rp::PhysicsWorld,
    bodies: BTreeMap<EntityId, BodyState>,
    colliders: BTreeMap<EntityId, ColliderState>,
    collider_entities: HashMap<rp::ColliderHandle, EntityId>,
    joints: BTreeMap<EntityId, JointState>,
    characters: BTreeMap<EntityId, CharacterState>,
    world_anchor: Option<rp::RigidBodyHandle>,
    pending: Vec<(EntityId, Command)>,
    collector: EventCollector,
    events: Vec<ContactEvent>,
    impacts: Vec<ContactImpact>,
    joint_breaks: Vec<JointBreak>,
    broken_joints: Vec<EntityId>,
    diagnostics: Diagnostics,
    mesh_provider: Option<Box<dyn MeshProvider>>,
    shape_cache: ShapeCache,
    needs_query_update: bool,
}

impl std::fmt::Debug for Physics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Physics")
            .field("bodies", &self.bodies.len())
            .field("colliders", &self.colliders.len())
            .field("joints", &self.joints.len())
            .field("gravity", &self.gravity())
            .field("mesh_shapes", &self.shape_cache.len())
            .finish_non_exhaustive()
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
        let mut world = rp::PhysicsWorld::new();
        world.gravity = to_rp(gravity);
        Self {
            world,
            bodies: BTreeMap::new(),
            colliders: BTreeMap::new(),
            collider_entities: HashMap::new(),
            joints: BTreeMap::new(),
            characters: BTreeMap::new(),
            world_anchor: None,
            pending: Vec::new(),
            collector: EventCollector::default(),
            events: Vec::new(),
            impacts: Vec::new(),
            joint_breaks: Vec::new(),
            broken_joints: Vec::new(),
            diagnostics: Diagnostics::default(),
            mesh_provider: None,
            shape_cache: ShapeCache::new(),
            needs_query_update: false,
        }
    }

    /// Sets the source of mesh geometry for [`MeshCollider`]s. Without one,
    /// triangle-mesh and convex-hull colliders report an error (heightfields
    /// carry their data and always work).
    pub fn set_mesh_provider(&mut self, provider: Box<dyn MeshProvider>) {
        self.mesh_provider = Some(provider);
    }

    /// Forgets cached mesh shapes (e.g. after a mesh asset changed on
    /// disk). Colliders keep their current shapes until rebuilt.
    pub fn clear_mesh_cache(&mut self) {
        self.shape_cache.clear();
    }

    /// Number of distinct mesh shapes built (shared by every collider using
    /// the same mesh, kind and scale).
    pub fn mesh_shape_count(&self) -> usize {
        self.shape_cache.len()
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

    /// Number of colliders in the simulation (colliders whose shape could
    /// not be built are not counted).
    pub fn collider_count(&self) -> usize {
        self.colliders
            .values()
            .filter(|c| c.handle.is_some())
            .count()
    }

    /// Number of joints in the simulation.
    pub fn joint_count(&self) -> usize {
        self.joints.len()
    }

    /// Returns `true` if the entity has a simulated body.
    pub fn has_body(&self, id: EntityId) -> bool {
        self.bodies.contains_key(&id)
    }

    /// Returns `true` if the entity has a collider in the simulation.
    pub fn has_collider(&self, id: EntityId) -> bool {
        self.colliders.get(&id).is_some_and(|c| c.handle.is_some())
    }

    /// Removes every body, collider and joint (gravity, solver substeps, the
    /// mesh provider and cached mesh shapes are kept).
    pub fn clear(&mut self) {
        let gravity = self.gravity();
        let substeps = self.solver_substeps();
        let provider = self.mesh_provider.take();
        let cache = std::mem::take(&mut self.shape_cache);
        *self = Physics::new(gravity);
        self.set_solver_substeps(substeps);
        self.mesh_provider = provider;
        self.shape_cache = cache;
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

    /// Problems found in authored physics data since the last call (each
    /// reported once): invalid mesh colliders, joints without bodies, etc.
    pub fn drain_diagnostics(&mut self) -> Vec<String> {
        std::mem::take(&mut self.diagnostics.pending)
    }

    fn remove_body(&mut self, id: EntityId) {
        if let Some(state) = self.bodies.remove(&id) {
            // Rapier drops the body's joints with it; their states notice
            // the missing handle on the next joint sync.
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
        if let Some(state) = self.colliders.remove(&id)
            && let Some(handle) = state.handle
        {
            self.world.remove_collider(handle);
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
        let finite_or = |v: f32, d: f32| if v.is_finite() { v } else { d };
        let finite_vec = |v: Vec3| if v.is_finite() { v } else { Vec3::ZERO };
        let rot_lock = |axis: usize| authored.lock_rotations || authored.lock_rotation[axis];
        let mut b = rp::RigidBodyBuilder::new(ty)
            .pose(pose(translation, rotation))
            .linear_damping(finite_or(authored.linear_damping, 0.0).max(0.0))
            .angular_damping(finite_or(authored.angular_damping, 0.0).max(0.0))
            .gravity_scale(finite_or(authored.gravity_scale, 1.0))
            .ccd_enabled(authored.ccd)
            .can_sleep(authored.can_sleep)
            .linvel(to_rp(finite_vec(velocity.linear)))
            .angvel(to_rp(finite_vec(velocity.angular)))
            .enabled_translations(
                !authored.lock_translation[0],
                !authored.lock_translation[1],
                !authored.lock_translation[2],
            )
            .enabled_rotations(!rot_lock(0), !rot_lock(1), !rot_lock(2));
        if !explicit_mass(authored) && authored.additional_mass > 0.0 {
            b = b.additional_mass(authored.additional_mass);
        }
        b.build()
    }

    /// Builds the shape of a collider: its mesh shape when it has a
    /// [`MeshCollider`], else its primitive.
    fn collider_shape(
        &mut self,
        authored: &Collider,
        mesh: Option<&MeshCollider>,
        scale: Vec3,
        body_type: Option<BodyType>,
    ) -> Result<rp::SharedShape, String> {
        let Some(mesh) = mesh else {
            return Ok(shapes::primitive_shape(&authored.shape, scale));
        };
        let needs_static = !matches!(mesh.shape, MeshColliderShape::ConvexHull { .. });
        if needs_static && body_type == Some(BodyType::Dynamic) {
            return Err(
                "triangle-mesh and heightfield colliders only work on fixed or kinematic bodies \
                 (use a convex hull for dynamic bodies)"
                    .into(),
            );
        }
        match &mesh.shape {
            MeshColliderShape::Heightfield {
                rows,
                cols,
                heights,
                size,
            } => shapes::heightfield_shape(*rows, *cols, heights, *size, scale),
            MeshColliderShape::TriMesh { mesh: source }
            | MeshColliderShape::ConvexHull { mesh: source } => {
                let convex = matches!(mesh.shape, MeshColliderShape::ConvexHull { .. });
                let key = MeshShapeKey::new(convex, source, scale);
                if let Some(shape) = self.shape_cache.get(&key) {
                    return Ok(shape.clone());
                }
                let provider = self
                    .mesh_provider
                    .as_ref()
                    .ok_or_else(|| "no mesh source is available to load the mesh".to_string())?;
                let geometry = provider.mesh(source)?;
                let shape = if convex {
                    shapes::convex_shape(&geometry, scale)?
                } else {
                    shapes::trimesh_shape(&geometry, scale)?
                };
                self.shape_cache.insert(key, shape.clone());
                Ok(shape)
            }
        }
    }

    fn build_collider(
        authored: &Collider,
        shape: rp::SharedShape,
        id: EntityId,
        massless: bool,
    ) -> rp::Collider {
        let finite_or = |v: f32, d: f32| if v.is_finite() { v } else { d };
        let density = if massless {
            0.0
        } else {
            finite_or(authored.density, 1.0).max(1e-6)
        };
        rp::ColliderBuilder::new(shape)
            .friction(finite_or(authored.friction, 0.5).max(0.0))
            .friction_combine_rule(combine_rule(authored.friction_combine))
            .restitution(finite_or(authored.restitution, 0.0).clamp(0.0, 1.0))
            .density(density)
            .sensor(authored.is_sensor)
            .collision_groups(rp::InteractionGroups::new(
                rp::Group::from(authored.layers),
                rp::Group::from(authored.mask),
                rp::InteractionTestMode::And,
            ))
            .active_events(
                rp::ActiveEvents::COLLISION_EVENTS | rp::ActiveEvents::CONTACT_FORCE_EVENTS,
            )
            .contact_force_event_threshold(
                finite_or(authored.contact_force_threshold, 0.0).max(0.0),
            )
            .active_collision_types(
                rp::ActiveCollisionTypes::default() | rp::ActiveCollisionTypes::KINEMATIC_FIXED,
            )
            .user_data(u128::from(id.0))
            .build()
    }

    /// Creates, updates and removes physics objects to match the ECS. Expects
    /// global transforms to be up to date.
    pub fn sync_from_world(&mut self, world: &World) {
        let mut mass_dirty: BTreeSet<EntityId> = BTreeSet::new();
        self.sync_bodies(world, &mut mass_dirty);
        self.sync_colliders(world, &mut mass_dirty);
        self.update_mass_properties(&mass_dirty);
        self.sync_joints(world);
        self.characters.retain(|id, _| world.contains(*id));

        // ---- Deferred commands ---------------------------------------------
        for (id, cmd) in std::mem::take(&mut self.pending) {
            self.apply_command(id, cmd);
        }

        if self.needs_query_update {
            self.refresh_query_aabbs();
            self.needs_query_update = false;
        }
    }

    fn sync_bodies(&mut self, world: &World, mass_dirty: &mut BTreeSet<EntityId>) {
        let mut body_entities: Vec<(EntityId, RigidBody)> = world
            .ecs()
            .query::<(&Uid, &RigidBody)>()
            .iter()
            .map(|(u, rb)| (u.0, *rb))
            .collect();
        // Deterministic insertion order keeps the simulation reproducible.
        body_entities.sort_unstable_by_key(|(id, _)| *id);
        let live: BTreeSet<EntityId> = body_entities.iter().map(|(id, _)| *id).collect();
        for (id, authored) in body_entities {
            let global = world.global_transform(id).to_transform();
            let velocity = world.get::<Velocity>(id).map(|v| *v).unwrap_or_default();
            let rebuild = self
                .bodies
                .get(&id)
                .is_none_or(|s| !same_body(&s.authored, &authored));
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
                let v = without_locked(&authored, previous_velocity.unwrap_or(velocity));
                let body = Self::build_body(&authored, global.translation, global.rotation, v);
                let handle = self.world.insert_body(body);
                let at = (global.translation, global.rotation);
                self.bodies.insert(
                    id,
                    BodyState {
                        handle,
                        authored,
                        synced_pose: EcsPose::read(world, id),
                        synced_velocity: v,
                        previous: at,
                        current: at,
                    },
                );
                mass_dirty.insert(id);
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
                let target = pose(global.translation, global.rotation);
                if authored.body_type == BodyType::KinematicPosition {
                    body.set_next_kinematic_position(target);
                } else {
                    body.set_position(target, true);
                    // A teleport is not motion: never interpolate across it.
                    state.previous = (global.translation, global.rotation);
                    state.current = state.previous;
                    self.needs_query_update = true;
                }
                state.synced_pose = ecs_pose;
            }
            if velocity != state.synced_velocity {
                let allowed = without_locked(&authored, velocity);
                body.set_linvel(to_rp(allowed.linear), true);
                body.set_angvel(to_rp(allowed.angular), true);
                state.synced_velocity = velocity;
            }
        }
        let stale: Vec<EntityId> = self
            .bodies
            .keys()
            .filter(|id| !live.contains(id))
            .copied()
            .collect();
        for id in stale {
            self.remove_body(id);
            self.needs_query_update = true;
        }
    }

    fn sync_colliders(&mut self, world: &World, mass_dirty: &mut BTreeSet<EntityId>) {
        let mut entities: Vec<(EntityId, Collider)> = world
            .ecs()
            .query::<(&Uid, Option<&Collider>, Option<&MeshCollider>)>()
            .iter()
            .filter(|(_, c, m)| c.is_some() || m.is_some())
            .map(|(u, c, _)| (u.0, c.copied().unwrap_or_default()))
            .collect();
        entities.sort_unstable_by_key(|(id, _)| *id);
        let live: BTreeSet<EntityId> = entities.iter().map(|(id, _)| *id).collect();
        let stale: Vec<EntityId> = self
            .colliders
            .keys()
            .filter(|id| !live.contains(id))
            .copied()
            .collect();
        for id in stale {
            if let Some(b) = self.colliders.get(&id).and_then(|c| c.body) {
                mass_dirty.insert(b);
            }
            self.remove_collider(id);
            self.diagnostics.clear(id, "collider");
            self.needs_query_update = true;
        }

        for (id, authored) in entities {
            let body_entity = body_entity_for(world, id).filter(|b| self.bodies.contains_key(b));
            let (scale, rel_rot, rel_trans) = collider_frame(world, id, body_entity, &authored);
            let body_state = body_entity.and_then(|b| self.bodies.get(&b));
            let body_handle = body_state.map(|s| s.handle);
            let body_type = body_state.map(|s| s.authored.body_type);
            let massless = body_state.is_some_and(|s| explicit_mass(&s.authored));
            let mesh_ref = world.get::<MeshCollider>(id);
            let mesh = mesh_ref.as_deref();

            let needs_rebuild = match self.colliders.get(&id) {
                None => true,
                Some(s) => {
                    !same_collider(&s.authored, &authored)
                        || !same_mesh(s.mesh.as_ref(), mesh)
                        || s.body != body_entity
                        || s.massless != massless
                        || !scale_matches(s.scale, scale)
                        || s.handle
                            .is_some_and(|h| self.world.colliders.get(h).is_none())
                }
            };
            if needs_rebuild {
                let mesh_owned = mesh.cloned();
                drop(mesh_ref);
                if let Some(b) = self.colliders.get(&id).and_then(|c| c.body) {
                    mass_dirty.insert(b);
                }
                if let Some(b) = body_entity {
                    mass_dirty.insert(b);
                }
                self.remove_collider(id);
                let handle =
                    match self.collider_shape(&authored, mesh_owned.as_ref(), scale, body_type) {
                        Ok(shape) => {
                            self.diagnostics.clear(id, "collider");
                            let mut collider = Self::build_collider(&authored, shape, id, massless);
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
                            Some(handle)
                        }
                        Err(message) => {
                            self.diagnostics.report(
                                id,
                                "collider",
                                format!("entity {id}: collider not created: {message}"),
                            );
                            None
                        }
                    };
                self.colliders.insert(
                    id,
                    ColliderState {
                        handle,
                        authored,
                        mesh: mesh_owned,
                        scale,
                        body: body_entity,
                        massless,
                        relative_translation: rel_trans,
                        relative_rotation: rel_rot,
                    },
                );
                self.needs_query_update = true;
            } else if let Some(state) = self.colliders.get_mut(&id) {
                let moved =
                    rel_trans != state.relative_translation || rel_rot != state.relative_rotation;
                if moved && let Some(c) = state.handle.and_then(|h| self.world.colliders.get_mut(h))
                {
                    if state.body.is_some() {
                        c.set_position_wrt_parent(pose(rel_trans, rel_rot));
                    } else {
                        c.set_position(pose(rel_trans, rel_rot));
                    }
                    state.relative_translation = rel_trans;
                    state.relative_rotation = rel_rot;
                    self.needs_query_update = true;
                    if let Some(b) = state.body {
                        mass_dirty.insert(b);
                    }
                }
            }
        }
    }

    /// Applies explicit masses and centres of mass. Colliders of such bodies
    /// are built without density; the body instead gets the mass properties
    /// the colliders would have had (keeping their inertia shape), scaled to
    /// the requested mass and moved to the requested centre.
    fn update_mass_properties(&mut self, dirty: &BTreeSet<EntityId>) {
        for id in dirty {
            let Some(state) = self.bodies.get(id) else {
                continue;
            };
            let authored = state.authored;
            if !explicit_mass(&authored) {
                continue;
            }
            let mut props = rp::MassProperties::default();
            for c in self.colliders.values().filter(|c| c.body == Some(*id)) {
                let Some(co) = c.handle.and_then(|h| self.world.colliders.get(h)) else {
                    continue;
                };
                let density = if c.authored.density.is_finite() {
                    c.authored.density.max(1e-6)
                } else {
                    1.0
                };
                let local = co
                    .position_wrt_parent()
                    .copied()
                    .unwrap_or(rp::Pose::IDENTITY);
                props += co.shape().mass_properties(density).transform_by(&local);
            }
            let derived = props.mass();
            let target = if authored.mass.is_finite() && authored.mass > 0.0 {
                authored.mass
            } else {
                derived + authored.additional_mass.max(0.0)
            };
            if !(derived > 0.0 && derived.is_finite()) {
                // No collider mass to take the inertia shape from: use a
                // solid sphere of radius 0.5.
                props = rp::SharedShape::ball(0.5).mass_properties(1.0);
            }
            if target > 0.0 && target.is_finite() {
                props.set_mass(target, true);
            }
            if let Some(com) = authored.center_of_mass.filter(|c| c.is_finite()) {
                props.local_com = to_rp(com);
            }
            if let Some(body) = self.world.bodies.get_mut(state.handle) {
                body.set_additional_mass_properties(props, true);
            }
        }
    }

    /// Pushes up-to-date AABBs of every collider into the broad-phase BVH so
    /// that scene queries (ray casts, overlaps) see bodies created or
    /// teleported since the last step. The next step's broad-phase update
    /// accounts for these changes, so no contact events are lost.
    fn refresh_query_aabbs(&mut self) {
        for state in self.colliders.values() {
            let Some(handle) = state.handle else {
                continue;
            };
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
            let Some(collider) = self.world.colliders.get(handle) else {
                continue;
            };
            let aabb = collider.shape().compute_aabb(&world_pose);
            self.world
                .broad_phase
                .set_aabb(&self.world.integration_parameters, handle, aabb);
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
                vel.linear = l;
            }
            if let Some(a) = angular {
                vel.angular = a;
            }
            vel = without_locked(&state.authored, vel);
            body.set_linvel(to_rp(vel.linear), true);
            body.set_angvel(to_rp(vel.angular), true);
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

    /// World-space centre of mass of a body.
    pub fn center_of_mass(&self, id: EntityId) -> Option<Vec3> {
        let s = self.bodies.get(&id)?;
        self.world
            .bodies
            .get(s.handle)
            .map(|b| from_rp(b.center_of_mass()))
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
        for state in self.bodies.values_mut() {
            if let Some(b) = self.world.bodies.get(state.handle) {
                state.previous = (from_rp(b.translation()), quat_from_rp(b.rotation()));
            }
        }
        self.world.integration_parameters.dt = dt;
        self.world.step_with_events(&(), &self.collector);
        self.collect_events();
        self.check_joint_breaks(dt);
        for state in self.bodies.values_mut() {
            if let Some(b) = self.world.bodies.get_mut(state.handle) {
                b.reset_forces(false);
                b.reset_torques(false);
                state.current = (from_rp(b.translation()), quat_from_rp(b.rotation()));
            }
        }
    }

    fn body_of(&self, collider: EntityId) -> EntityId {
        self.colliders
            .get(&collider)
            .and_then(|c| c.body)
            .unwrap_or(collider)
    }

    fn collect_events(&mut self) {
        for ev in self.collector.take_collisions() {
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
            self.events.push(ContactEvent {
                collider_a: a,
                collider_b: b,
                body_a: self.body_of(a),
                body_b: self.body_of(b),
                started,
                sensor: flags.contains(rp::CollisionEventFlags::SENSOR),
            });
        }
        for raw in self.collector.take_impacts() {
            let (Some(&a), Some(&b)) = (
                self.collider_entities.get(&raw.collider1),
                self.collider_entities.get(&raw.collider2),
            ) else {
                continue;
            };
            self.impacts.push(ContactImpact {
                collider_a: a,
                collider_b: b,
                body_a: self.body_of(a),
                body_b: self.body_of(b),
                point: raw.point,
                normal: raw.normal,
                impulse: raw.impulse,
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

    /// Takes the contact impacts (point, normal, impulse) produced since the
    /// last call.
    pub fn drain_impacts(&mut self) -> Vec<ContactImpact> {
        std::mem::take(&mut self.impacts)
    }

    /// Takes the joints broken since the last call.
    pub fn drain_joint_breaks(&mut self) -> Vec<JointBreak> {
        std::mem::take(&mut self.joint_breaks)
    }

    /// Writes simulated poses and velocities of dynamic and kinematic bodies
    /// back into the ECS ([`Transform`] relative to the parent, [`Velocity`])
    /// and removes the [`Joint`](ember_core::Joint) component of broken
    /// joints.
    pub fn write_back(&mut self, world: &mut World) {
        for id in std::mem::take(&mut self.broken_joints) {
            let _ = world.remove::<ember_core::Joint>(id);
        }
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

    /// The pose of a body interpolated between the last two steps: `alpha`
    /// 0 is the pose before the last step, 1 the pose after it. A teleport
    /// resets both, so it is never interpolated.
    pub fn interpolated_pose(&self, id: EntityId, alpha: f32) -> Option<(Vec3, Quat)> {
        let s = self.bodies.get(&id)?;
        let a = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let (p0, r0) = s.previous;
        let (p1, r1) = s.current;
        Some((p0.lerp(p1, a), r0.slerp(r1, a).normalize()))
    }

    /// Stores the render pose ([`InterpolatedPose`]) of every interpolated
    /// dynamic or kinematic body, `alpha` of the way from the previous step
    /// to the last one (the runtime passes the fixed-step accumulator
    /// fraction). Call once per rendered frame with up-to-date global
    /// transforms.
    ///
    /// Bodies whose transform was edited since the last write-back (a
    /// teleport, or a kinematic body moved by a script) get no interpolated
    /// pose and are drawn where the ECS has them. The [`Transform`] and
    /// [`GlobalTransform`](ember_core::GlobalTransform) that scripts read
    /// are never modified.
    pub fn update_interpolation(&self, world: &mut World, alpha: f32) {
        let mut wanted: Vec<(EntityId, InterpolatedPose)> = Vec::new();
        for (id, state) in &self.bodies {
            if !state.authored.interpolate || state.authored.body_type == BodyType::Fixed {
                continue;
            }
            if EcsPose::read(world, *id) != state.synced_pose {
                continue;
            }
            let Some((t, r)) = self.interpolated_pose(*id, alpha) else {
                continue;
            };
            let simulated = world.global_transform(*id).0;
            let (ct, cr) = state.current;
            let correction = rigid(t, r) * rigid(ct, cr).inverse();
            let rendered = correction * simulated;
            if rendered.is_finite() {
                wanted.push((
                    *id,
                    InterpolatedPose {
                        simulated,
                        rendered,
                    },
                ));
            }
        }
        let keep: BTreeSet<EntityId> = wanted.iter().map(|(id, _)| *id).collect();
        let stale: Vec<EntityId> = world
            .ecs()
            .query::<(&Uid, &InterpolatedPose)>()
            .iter()
            .map(|(u, _)| u.0)
            .filter(|id| !keep.contains(id))
            .collect();
        for id in stale {
            let _ = world.remove::<InterpolatedPose>(id);
        }
        for (id, pose) in wanted {
            // Update in place: inserting would move the entity between
            // archetypes every frame.
            if let Some(mut existing) = world.get_mut::<InterpolatedPose>(id) {
                *existing = pose;
                continue;
            }
            let _ = world.insert(id, pose);
        }
    }
}

#[cfg(test)]
mod tests;
