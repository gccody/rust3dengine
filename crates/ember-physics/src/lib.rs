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
//! ## Cost follows what changes
//!
//! A scene of thousands of resting bodies must cost nothing per step. The
//! sync therefore only compares the entities edited since the last one,
//! read from the world's change log ([`ember_core::changes`]) without the
//! simulation's own writes (its write-backs and render poses would otherwise
//! make every awake body look edited at each step), and the
//! step, write-back and interpolation only visit the bodies rapier keeps
//! awake, the ones the sync moved and the ones that moved in the last step.
//! A sleeping body is never read back, rewritten or re-interpolated.
//!
//! ## Problems in authored data
//!
//! Invalid mesh colliders, joints without bodies and similar problems never
//! panic or stop the game: the object is left out and a message is queued
//! for [`Physics::drain_diagnostics`] (once per problem, not every step).
//! Entities that are not active in the hierarchy (see
//! [`ember_core::activation`]) have no physics presence: their bodies and
//! colliders are removed while inactive (no contacts, no query hits) and
//! rebuilt from the current transform and [`Velocity`] when they become
//! active again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use ember_core::glam::{Affine3A, Quat, Vec3};
use ember_core::{
    BodyType, ChangeCursor, Changes, Collider, ColliderShape, CombineRule, EntityId, IdSet,
    InterpolatedPose, MeshCollider, MeshColliderShape, Parent, RigidBody, Transform, Velocity,
    World, WriteTargets, world::Uid,
};
use rapier3d::prelude as rp;

mod character;
mod character_motor;
mod character_touch;
mod convert;
mod error;
mod events;
mod joints;
mod queries;
mod shapes;
mod vehicle_model;
mod vehicles;

pub use character::{CharacterDebug, CharacterMove, MAX_CHARACTER_DT, MAX_CHARACTER_MOTION};
pub use character_motor::MAX_JUMP_HEIGHT;
pub use character_touch::TOUCH_GRACE;
pub use error::PhysicsError;
pub use events::{ContactEvent, ContactImpact, JointBreak};
pub use queries::{QueryOptions, QueryShape, RayHit};
pub use shapes::{
    MAX_CACHED_MESH_ELEMENTS, MAX_MESH_TRIANGLES, MAX_MESH_VERTICES, MESH_SCALE_STEP, MeshGeometry,
    MeshProvider, collider_geometry, convex_hull_mesh,
};
pub use vehicles::WheelReading;

use character::CharacterState;
use character_motor::MotorState;
use character_touch::Touches;
use convert::{from_rp, pose, quat_from_rp, rigid, to_rp};
use events::EventCollector;
use joints::JointState;
use shapes::{MeshShapeKey, ShapeCache};

/// Position iterations per step (rapier's `num_position_iterations`, a pass
/// patched in for Ember: see `third_party/README.md`).
///
/// Bodies spawned into each other (a pile dropped into one spot, a prefab
/// instanced inside another) penetrate deeply. The velocity solve alone
/// separates them at its 3 m/s corrective-velocity cap, which kept the
/// 300,000 contacts of `projects/physics_tests`' pile-ups alive for a dozen
/// steps, and throws the bodies out at that speed once they are apart. The
/// pass moves deeply penetrating bodies apart directly (no velocity is
/// added) and runs only in steps where some contact is deeper than 2 cm, so
/// resting stacks and ordinary contacts are simulated exactly as without
/// it. Two iterations at [`POSITION_CORRECTION_FACTOR`] remove about 90% of
/// those contacts in the first step; more iterations cost more than the
/// contacts they save.
const POSITION_ITERATIONS: usize = 2;

/// The share of the remaining penetration each position iteration removes.
/// Jolt uses 0.2; 0.5 separated the physics_tests pile-ups 10-20% sooner
/// without stacks or piles on a floor moving differently.
const POSITION_CORRECTION_FACTOR: f32 = 0.5;

/// Most awake bodies a step may have to run on [`small_step_pool`].
const SMALL_STEP_BODIES: usize = 256;

/// Threads of [`small_step_pool`].
const SMALL_STEP_THREADS: usize = 4;

/// The thread pool for steps of a few hundred awake bodies or fewer.
///
/// Rapier's parallel solver synchronises its workers several times per
/// step. With a few cars or a few dozen boxes there is little work between
/// those barriers, and on a machine with many hardware threads (twenty on
/// ten cores here) waiting for every worker of the global pool costs more
/// than the work:
/// the 64-car traffic of `projects/truck_town` steps in 0.25 ms on 20
/// threads (worst steps 2 ms) and in 0.20 ms on 4 (worst 1 ms), and its
/// wheel casts only win in parallel on a pool that is already awake.
/// Results are the same on any number of threads (`tests/parallel.rs`).
fn small_step_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(SMALL_STEP_THREADS)
            .thread_name(|i| format!("ember-physics-{i}"))
            .build()
            .ok()
    })
    .as_ref()
}

/// Set while a step runs on [`small_step_pool`]. One step at a time: a
/// step blocks a worker on work it handed to the pool (rapier's deferred
/// tree optimisation), so steps of several simulations at once (parallel
/// tests, several worlds) could take every worker and wait forever. The
/// others step on their own pool, as before.
static SMALL_STEP_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Runs `step` on [`small_step_pool`] when the step is small, the caller's
/// pool is larger and no other step is using it; otherwise in place.
fn run_step<R: Send>(small: bool, step: impl FnOnce() -> R + Send) -> R {
    use std::sync::atomic::Ordering;
    let pool = small
        .then(small_step_pool)
        .flatten()
        .filter(|_| rayon::current_num_threads() > SMALL_STEP_THREADS);
    let Some(pool) = pool else {
        return step();
    };
    if SMALL_STEP_BUSY
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return step();
    }
    /// Frees the pool even if the step panics.
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            SMALL_STEP_BUSY.store(false, Ordering::Release);
        }
    }
    let _release = Release;
    pool.install(step)
}

/// Fewest awake root bodies the write-back writes with parallel passes over
/// the ECS (see `Physics::write_back_roots`); below it, a few lookups per
/// body cost less than visiting every entity.
const PARALLEL_WRITE_BACK_MIN: usize = 512;

/// Most change-log spans of its own writes the simulation remembers between
/// two syncs (see `Physics::note_own_writes`).
const MAX_OWN_WRITE_SPANS: usize = 32;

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
/// every step and re-upload unchanged colliders. A collider on the body
/// entity itself (the common case) needs no matrix decomposition at all.
fn collider_frame(
    world: &World,
    id: EntityId,
    body: Option<EntityId>,
    collider: &Collider,
) -> (Vec3, Quat, Vec3) {
    let offset = if collider.offset.is_finite() {
        collider.offset
    } else {
        Vec3::ZERO
    };
    let extra = sanitized_rotation(collider.rotation);
    if body == Some(id) {
        return own_body_frame(body_scale(world, id), collider);
    }
    let offset_m = Affine3A::from_translation(offset);
    let (relative, fallback) = match body {
        Some(b) => {
            let mut chain = Affine3A::IDENTITY;
            let mut chain_rot = Quat::IDENTITY;
            let mut cursor = Some(id);
            let mut guard = 0;
            while let Some(c) = cursor {
                if c == b || guard > 1024 {
                    break;
                }
                let local = world.get::<Transform>(c).map(|t| *t).unwrap_or_default();
                chain = local.to_affine() * chain;
                chain_rot = sanitized_rotation(local.rotation) * chain_rot;
                cursor = world.parent(c);
                guard += 1;
            }
            (
                Affine3A::from_scale(body_scale(world, b)) * chain * offset_m,
                chain_rot,
            )
        }
        None => (
            world.global_transform(id).0 * offset_m,
            chain_rotation(world, id),
        ),
    };
    let (scale, _, translation) = relative.to_scale_rotation_translation();
    // A zero scale makes the matrix degenerate: take the rotation from the
    // local rotations instead of producing NaN.
    let rotation = rotation_of(&relative).unwrap_or(fallback.normalize());
    let translation = if translation.is_finite() {
        translation
    } else {
        Vec3::ZERO
    };
    (scale, (rotation * extra).normalize(), translation)
}

/// What a collider's sync compares against its [`ColliderState`], computed
/// once per collider and step.
#[derive(Clone, Copy)]
struct ColliderInputs<'a> {
    id: EntityId,
    authored: Collider,
    mesh: Option<&'a MeshCollider>,
    body_entity: Option<EntityId>,
    scale: Vec3,
    rel_rot: Quat,
    rel_trans: Vec3,
    /// The mesh shape cache's scale bucket (mesh colliders only).
    bucket: Option<[i32; 3]>,
    body_handle: Option<rp::RigidBodyHandle>,
    body_type: Option<BodyType>,
    kinematic: bool,
    massless: bool,
}

impl<'a> ColliderInputs<'a> {
    /// `body_state` is the state of `body_entity` (`None` when that body
    /// is not simulated, which leaves the collider static);
    /// `root_body_scale` is the entity's scale when it is a root body.
    fn new(
        world: &World,
        id: EntityId,
        authored: Collider,
        mesh: Option<&'a MeshCollider>,
        root_body_scale: Option<Vec3>,
        body_entity: Option<EntityId>,
        body_state: Option<&BodyState>,
    ) -> Self {
        let body_entity = body_entity.filter(|_| body_state.is_some());
        let (scale, rel_rot, rel_trans) = match root_body_scale {
            Some(scale) if body_entity == Some(id) => own_body_frame(scale, &authored),
            _ => collider_frame(world, id, body_entity, &authored),
        };
        let body_type = body_state.map(|s| s.authored.body_type);
        Self {
            id,
            authored,
            mesh,
            body_entity,
            scale,
            rel_rot,
            rel_trans,
            bucket: mesh.map(|_| shapes::scale_bucket(scale)),
            body_handle: body_state.map(|s| s.handle),
            body_type,
            kinematic: matches!(
                body_type,
                Some(BodyType::KinematicPosition | BodyType::KinematicVelocity)
            ),
            massless: body_state.is_some_and(|s| explicit_mass(&s.authored)),
        }
    }

    /// Triangle meshes and heightfields only collide as static geometry.
    fn static_only(&self) -> bool {
        self.mesh.is_some_and(|m| !m.shape.is_convex())
    }
}

/// What a collider's sync does with its rapier collider.
enum ColliderAction {
    /// (Re)build it.
    Create,
    /// Change its shape and/or its settings in place.
    Update { reshape: bool, settings: bool },
    /// Leave it (its pose may still be updated).
    Keep,
}

fn collider_action(
    state: Option<&ColliderState>,
    i: &ColliderInputs<'_>,
    colliders: &rp::ColliderSet,
) -> ColliderAction {
    let Some(s) = state else {
        return ColliderAction::Create;
    };
    let reshape = !same_shape(&s.authored.shape, &i.authored.shape)
        || !same_mesh(s.mesh.as_ref(), i.mesh)
        || match i.bucket {
            Some(bucket) => s.bucket != bucket,
            None => !scale_matches(s.scale, i.scale),
        }
        || (i.static_only() && s.body_type != i.body_type);
    let settings = !same_collider(&s.authored, &i.authored)
        || s.massless != i.massless
        || s.body_type != i.body_type;
    let detached = s.body != i.body_entity || s.handle.is_some_and(|h| colliders.get(h).is_none());
    if detached || (s.handle.is_none() && (reshape || settings)) {
        ColliderAction::Create
    } else if s.handle.is_some() && (reshape || settings) {
        ColliderAction::Update { reshape, settings }
    } else {
        ColliderAction::Keep
    }
}

/// [`collider_frame`] of a collider on its body's own entity, whose frame's
/// world scale is `scale`.
fn own_body_frame(scale: Vec3, collider: &Collider) -> (Vec3, Quat, Vec3) {
    let offset = if collider.offset.is_finite() {
        collider.offset
    } else {
        Vec3::ZERO
    };
    (scale, sanitized_rotation(collider.rotation), scale * offset)
}

/// Whether one of `id`'s ancestors (at most 1024 levels up) is in `set`.
fn has_ancestor_in(world: &World, id: EntityId, set: &BTreeSet<EntityId>) -> bool {
    let mut cursor = world.parent(id);
    let mut depth = 0;
    while let Some(p) = cursor {
        if set.contains(&p) {
            return true;
        }
        depth += 1;
        if depth > 1024 {
            return false;
        }
        cursor = world.parent(p);
    }
    false
}

/// The rotation of a matrix, or `None` when it is degenerate (zero scale).
fn rotation_of(m: &Affine3A) -> Option<Quat> {
    let det = m.matrix3.determinant();
    if det.is_nan() || det.abs() <= 1e-12 {
        return None;
    }
    let (_, r, _) = m.to_scale_rotation_translation();
    let r = r.normalize();
    r.is_finite().then_some(r)
}

/// The product of the local rotations from the root down to `id` (its world
/// rotation, ignoring scale and shear).
fn chain_rotation(world: &World, id: EntityId) -> Quat {
    let mut q = Quat::IDENTITY;
    let mut cursor = Some(id);
    let mut guard = 0;
    while let Some(c) = cursor {
        let local = world
            .get::<Transform>(c)
            .map(|t| t.rotation)
            .unwrap_or(Quat::IDENTITY);
        q = sanitized_rotation(local) * q;
        guard += 1;
        if guard > 1024 {
            break;
        }
        cursor = world.parent(c);
    }
    q.normalize()
}

/// World rotation of an entity: decomposed from its world matrix, or
/// composed from its ancestors' local rotations when that matrix is
/// degenerate (a zero scale, e.g. during a pop-in animation). Never NaN.
pub(crate) fn world_rotation(world: &World, id: EntityId) -> Quat {
    rotation_of(&world.global_transform(id).0).unwrap_or_else(|| chain_rotation(world, id))
}

/// World pose (translation, rotation) of an entity; finite for finite input
/// even with a zero scale.
pub(crate) fn world_pose(world: &World, id: EntityId) -> (Vec3, Quat) {
    let t = world.global_transform(id).translation();
    (
        if t.is_finite() { t } else { Vec3::ZERO },
        world_rotation(world, id),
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

/// Bit-exact equality of primitive collider shapes.
fn same_shape(a: &ColliderShape, b: &ColliderShape) -> bool {
    match (*a, *b) {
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
    }
}

/// Bit-exact equality of authored colliders.
fn same_collider(a: &Collider, b: &Collider) -> bool {
    same_shape(&a.shape, &b.shape)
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
                // The samples are shared: an untouched terrain is the same
                // allocation, so only a replaced one is compared in full.
                && (Arc::ptr_eq(h1, h2)
                    || (h1.len() == h2.len()
                        && h1.iter().zip(h2.iter()).all(|(x, y)| same_f32(*x, *y))))
        }
        (
            MeshColliderShape::ConvexPoints { points: p1 },
            MeshColliderShape::ConvexPoints { points: p2 },
        ) => same_points(p1, p2),
        (
            MeshColliderShape::TriangleList {
                vertices: v1,
                triangles: t1,
            },
            MeshColliderShape::TriangleList {
                vertices: v2,
                triangles: t2,
            },
        ) => same_points(v1, v2) && (Arc::ptr_eq(t1, t2) || t1 == t2),
        (x, y) => x == y,
    }
}

/// Bit-exact equality of inline point lists: an untouched component shares
/// its allocation, so only a replaced list is compared in full.
fn same_points(a: &Arc<[Vec3]>, b: &Arc<[Vec3]>) -> bool {
    Arc::ptr_eq(a, b)
        || (a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| same_vec3(*x, *y)))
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
#[derive(Clone, Copy, Debug)]
struct EcsPose {
    /// Local translation.
    translation: Vec3,
    /// Local rotation.
    rotation: Quat,
    /// World transform of the parent (identity for roots): moving a parent
    /// moves its child bodies.
    parent: Affine3A,
}

/// Bit-exact: a NaN (from a broken file or a degenerate matrix) equals
/// itself, so it can never make a body look edited on every sync.
impl PartialEq for EcsPose {
    fn eq(&self, other: &Self) -> bool {
        same_vec3(self.translation, other.translation)
            && same_quat(self.rotation, other.rotation)
            && self
                .parent
                .to_cols_array()
                .iter()
                .zip(other.parent.to_cols_array().iter())
                .all(|(a, b)| same_f32(*a, *b))
    }
}

impl EcsPose {
    fn read(world: &World, id: EntityId) -> Self {
        let local = world.get::<Transform>(id).map(|t| *t).unwrap_or_default();
        Self::from_parts(world, &local, world.get::<Parent>(id).map(|p| p.0))
    }

    /// The pose from an entity's local transform and `Parent` component
    /// (a parent that does not exist counts as none, as in
    /// [`World::parent`]).
    fn from_parts(world: &World, local: &Transform, parent: Option<EntityId>) -> Self {
        Self {
            translation: local.translation,
            rotation: local.rotation,
            parent: parent
                .filter(|p| world.contains(*p))
                .map(|p| world.global_transform(p).0)
                .unwrap_or(Affine3A::IDENTITY),
        }
    }
}

/// The most logged edits the sync follows one by one in a world of
/// `entities` entities holding `objects` bodies and colliders; past it, one
/// pass compares every object. Following an edit walks the entity's subtree
/// and looks it up, so it is worth it only while the edits do not outnumber
/// (a few times) the objects that pass would compare.
fn sync_edit_cap(entities: usize, objects: usize) -> usize {
    entities.min(objects.saturating_mul(4).saturating_add(256))
}

/// The ids of the ascending sequence `have` that are missing from the
/// ascending sequence `keep`, by one merge walk (no set is built).
fn sorted_difference(
    have: impl IntoIterator<Item = EntityId>,
    keep: impl IntoIterator<Item = EntityId>,
) -> Vec<EntityId> {
    let mut keep = keep.into_iter().peekable();
    let mut out = Vec::new();
    for id in have {
        while keep.next_if(|k| *k < id).is_some() {}
        if keep.next_if_eq(&id).is_none() {
            out.push(id);
        }
    }
    out
}

/// Finds map values for ascending keys: by walking the map alongside them
/// when most keys are visited (no lookups), by lookup when only a few are.
enum OrderedLookup<'a, V> {
    Walk(std::iter::Peekable<std::collections::btree_map::Iter<'a, EntityId, V>>),
    Get(&'a BTreeMap<EntityId, V>),
}

impl<'a, V> OrderedLookup<'a, V> {
    fn new(map: &'a BTreeMap<EntityId, V>, walk: bool) -> Self {
        if walk {
            Self::Walk(map.iter().peekable())
        } else {
            Self::Get(map)
        }
    }

    /// The value of `id`. Successive calls must pass ascending ids.
    fn find(&mut self, id: EntityId) -> Option<&'a V> {
        match self {
            Self::Walk(states) => {
                while states.next_if(|(k, _)| **k < id).is_some() {}
                states.peek().filter(|(k, _)| **k == id).map(|(_, v)| *v)
            }
            Self::Get(map) => map.get(&id),
        }
    }
}

/// Visiting `n` of `total` map entries: walking the whole map beats
/// looking each one up once they are more than an eighth of it.
fn dense(n: usize, total: usize) -> bool {
    n.saturating_mul(8) >= total
}

/// Runs `f` on the states of `ids` (ascending, without duplicates) that
/// exist, walking the map alongside them when they are many.
fn visit_bodies(
    bodies: &mut BTreeMap<EntityId, BodyState>,
    ids: &[EntityId],
    mut f: impl FnMut(EntityId, &mut BodyState),
) {
    if dense(ids.len(), bodies.len()) {
        let mut wanted = ids.iter().peekable();
        for (id, state) in bodies.iter_mut() {
            if wanted.peek().is_none() {
                break;
            }
            while wanted.next_if(|w| **w < *id).is_some() {}
            if wanted.next_if(|w| **w == *id).is_some() {
                f(*id, state);
            }
        }
    } else {
        for id in ids {
            if let Some(state) = bodies.get_mut(id) {
                f(*id, state);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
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
    /// Has [`Physics::write_back`] written this body into the ECS yet?
    written: bool,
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

#[derive(Clone, Debug)]
struct ColliderState {
    /// `None` when the shape could not be built (see the diagnostics).
    handle: Option<rp::ColliderHandle>,
    authored: Collider,
    /// The mesh shape replacing `authored.shape`, if any (heightfield
    /// samples are shared, not copied).
    mesh: Option<MeshCollider>,
    /// World scale the primitive shape was built for.
    scale: Vec3,
    /// Scale bucket a mesh shape was built for (see `shapes::scale_bucket`).
    bucket: [i32; 3],
    body: Option<EntityId>,
    /// Type of that body (decides kinematic collision types and whether
    /// static-only mesh shapes are allowed).
    body_type: Option<BodyType>,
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

/// Most entries [`Physics::take_moved_fixed`] keeps between calls.
const MAX_MOVED_FIXED: usize = 4096;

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
    /// The colliders attached to each body (`ColliderState::body`), so
    /// removing a body or recomputing its mass visits only its own
    /// colliders instead of every collider in the world.
    body_colliders: BTreeMap<EntityId, BTreeSet<EntityId>>,
    collider_entities: HashMap<rp::ColliderHandle, EntityId>,
    /// Handles of colliders removed since the last step: their
    /// `collider_entities` entries are dropped once that step's events
    /// were resolved (without scanning every collider each step).
    retired: Vec<rp::ColliderHandle>,
    joints: BTreeMap<EntityId, JointState>,
    characters: BTreeMap<EntityId, CharacterState>,
    /// Raycast vehicles (see `vehicles`).
    vehicles: vehicles::Vehicles,
    motors: BTreeMap<EntityId, MotorState>,
    /// What characters touch (their collision events).
    touches: Touches,
    world_anchor: Option<rp::RigidBodyHandle>,
    pending: Vec<(EntityId, Command)>,
    collector: EventCollector,
    events: Vec<ContactEvent>,
    impacts: Vec<ContactImpact>,
    joint_breaks: Vec<JointBreak>,
    broken_joints: Vec<EntityId>,
    diagnostics: Diagnostics,
    /// Static (fixed) bodies the syncs since the last
    /// [`Physics::take_moved_fixed`] teleported to a pose a script or the
    /// editor wrote, in sync order (an entity may repeat).
    moved_fixed: Vec<EntityId>,
    mesh_provider: Option<Box<dyn MeshProvider>>,
    shape_cache: ShapeCache,
    /// Bodies teleported or created since the last query refresh.
    dirty_bodies: Vec<rp::RigidBodyHandle>,
    /// Colliders created, reshaped or moved since the last query refresh.
    dirty_colliders: Vec<rp::ColliderHandle>,
    /// Bodies given a force or torque since the last step, which clears
    /// them.
    forced: Vec<rp::RigidBodyHandle>,
    /// Where the last sync read the world's change log (`None`: compare
    /// everything next time). Syncs only look at the entities edited since,
    /// so resting bodies cost nothing (see `ember_core::changes`).
    change_cursor: Option<ChangeCursor>,
    /// Spans of the change log since the last sync that hold only this
    /// simulation's own writes (write-backs, render poses), which the sync
    /// leaves out.
    own_writes: Vec<(ChangeCursor, ChangeCursor)>,
    /// The bodies of the last parallel write-back with their ECS handles,
    /// for its pose and velocity writes (see `Physics::write_back_roots`).
    pose_targets: WriteTargets,
    velocity_targets: WriteTargets,
    /// Test hook: always take the sequential write-back.
    #[cfg(test)]
    sequential_write_back: bool,
    /// The entities the last sync was told to treat as gone: synced again
    /// once they are no longer excluded.
    excluded: IdSet,
    /// Bodies the sync created, moved or gave a velocity since the last
    /// write-back (unordered, may repeat).
    touched: Vec<EntityId>,
    /// Bodies whose pose changed in the last step (`previous != current`),
    /// ascending.
    moving: Vec<EntityId>,
    /// Bodies that were awake in a step since the last write-back
    /// (unordered, may repeat): with `touched`, the only bodies whose ECS
    /// pose or velocity can be stale.
    stepped: Vec<EntityId>,
    /// The last step visited every body (most were awake): `write_back`
    /// considers them all instead of `stepped`.
    stepped_all: bool,
    /// Bodies whose entity has a parent: the only ones that must follow a
    /// written parent body (see `write_back`).
    parented: BTreeSet<EntityId>,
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
    /// Whether the next step is small enough for [`small_step_pool`]. Bodies
    /// the sync created, moved or woke since the last step join rapier's
    /// awake set only during the step, so they count too: the first step of
    /// a pile spawned at once is one of the heaviest a game has, and ran on
    /// four threads when only the awake bodies were counted.
    fn small_step(&self) -> bool {
        self.world.islands.num_active_bodies() + self.touched.len() <= SMALL_STEP_BODIES
    }

    /// An empty simulation with the given gravity.
    pub fn new(gravity: Vec3) -> Self {
        let mut world = rp::PhysicsWorld::new();
        world.gravity = to_rp(gravity);
        world.integration_parameters.num_position_iterations = POSITION_ITERATIONS;
        world.integration_parameters.position_correction_factor = POSITION_CORRECTION_FACTOR;
        Self {
            world,
            bodies: BTreeMap::new(),
            colliders: BTreeMap::new(),
            body_colliders: BTreeMap::new(),
            collider_entities: HashMap::new(),
            retired: Vec::new(),
            joints: BTreeMap::new(),
            characters: BTreeMap::new(),
            vehicles: vehicles::Vehicles::default(),
            motors: BTreeMap::new(),
            touches: Touches::default(),
            world_anchor: None,
            pending: Vec::new(),
            collector: EventCollector::default(),
            events: Vec::new(),
            impacts: Vec::new(),
            joint_breaks: Vec::new(),
            broken_joints: Vec::new(),
            diagnostics: Diagnostics::default(),
            moved_fixed: Vec::new(),
            mesh_provider: None,
            shape_cache: ShapeCache::default(),
            dirty_bodies: Vec::new(),
            forced: Vec::new(),
            dirty_colliders: Vec::new(),
            change_cursor: None,
            own_writes: Vec::new(),
            pose_targets: WriteTargets::default(),
            velocity_targets: WriteTargets::default(),
            #[cfg(test)]
            sequential_write_back: false,
            excluded: IdSet::default(),
            touched: Vec::new(),
            moving: Vec::new(),
            stepped: Vec::new(),
            stepped_all: false,
            parented: BTreeSet::new(),
        }
    }

    /// Sets the source of mesh geometry for [`MeshCollider`]s. Without one,
    /// triangle-mesh and convex-hull colliders report an error (heightfields
    /// carry their data and always work).
    pub fn set_mesh_provider(&mut self, provider: Box<dyn MeshProvider>) {
        self.mesh_provider = Some(provider);
    }

    /// Forgets cached mesh shapes and the provider's cached geometry (e.g.
    /// after a mesh asset changed on disk). Colliders keep their current
    /// shapes until rebuilt.
    pub fn clear_mesh_cache(&mut self) {
        self.shape_cache.clear();
        if let Some(provider) = &self.mesh_provider {
            provider.clear();
        }
    }

    /// Number of cached mesh shapes (each shared by every collider using the
    /// same mesh, kind and scale bucket).
    pub fn mesh_shape_count(&self) -> usize {
        self.shape_cache.len()
    }

    /// Triangles (and hull points) held by the mesh shape cache; bounded by
    /// [`MAX_CACHED_MESH_ELEMENTS`] plus the shapes colliders still use.
    pub fn mesh_cache_elements(&self) -> usize {
        self.shape_cache.elements()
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

    /// Number of dynamic and kinematic bodies that are awake: the bodies the
    /// solver integrated in the last step (sleeping bodies cost nothing).
    /// The counterpart of Godot's "active objects" physics monitor.
    pub fn awake_body_count(&self) -> usize {
        self.world.islands.active_bodies().count()
    }

    /// Number of collider pairs that touched (had at least one active
    /// contact point) in the last step, sensors not included. The
    /// counterpart of Godot's "collision pairs" physics monitor.
    pub fn contact_pair_count(&self) -> usize {
        self.world
            .narrow_phase
            .contact_pairs()
            .filter(|p| p.has_any_active_contact())
            .count()
    }

    /// Number of colliders in the simulation (colliders whose shape could
    /// not be built are not counted).
    pub fn collider_count(&self) -> usize {
        self.colliders
            .values()
            .filter(|c| c.handle.is_some())
            .count()
    }

    /// Number of joints active in the simulation.
    pub fn joint_count(&self) -> usize {
        self.joints.values().filter(|j| j.handle.is_some()).count()
    }

    /// Returns `true` if the entity has a simulated body.
    pub fn has_body(&self, id: EntityId) -> bool {
        self.bodies.contains_key(&id)
    }

    /// Returns `true` if the entity has a collider in the simulation.
    pub fn has_collider(&self, id: EntityId) -> bool {
        self.colliders.get(&id).is_some_and(|c| c.handle.is_some())
    }

    /// Removes every body, collider and joint and forgets cached mesh shapes
    /// and geometry (a new scene starts clean, and picks up mesh files that
    /// changed). Gravity, solver substeps and the mesh provider are kept.
    pub fn clear(&mut self) {
        let gravity = self.gravity();
        let substeps = self.solver_substeps();
        let provider = self.mesh_provider.take();
        *self = Physics::new(gravity);
        self.set_solver_substeps(substeps);
        self.mesh_provider = provider;
        self.clear_mesh_cache();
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

    /// The Static (fixed) bodies teleported since the last call because a
    /// script (or the editor) wrote their transform, in sync order (an
    /// entity moved in several syncs appears once per sync). A fixed body is
    /// meant to stay put: moved this way it has no velocity, so it carries
    /// nothing standing on it — the runtime warns when one moves step after
    /// step (a moving platform left Static). Bounded per call.
    pub fn take_moved_fixed(&mut self) -> Vec<EntityId> {
        std::mem::take(&mut self.moved_fixed)
    }

    fn remove_body(&mut self, id: EntityId) {
        self.parented.remove(&id);
        if let Some(state) = self.bodies.remove(&id) {
            // Rapier drops the body's joints with it; their states notice
            // the missing handle on the next joint sync and re-create them
            // with their stored frames.
            if let Some(body) = self.world.bodies.get(state.handle) {
                self.retired.extend_from_slice(body.colliders());
            }
            self.world.remove_body_with_colliders(state.handle, false);
            let attached: Vec<EntityId> = self
                .body_colliders
                .get(&id)
                .map(|set| set.iter().copied().collect())
                .unwrap_or_default();
            for c in attached {
                self.remove_collider(c);
            }
        }
    }

    fn remove_collider(&mut self, id: EntityId) {
        let Some(state) = self.colliders.remove(&id) else {
            return;
        };
        if let Some(body) = state.body
            && let Some(set) = self.body_colliders.get_mut(&body)
        {
            set.remove(&id);
            if set.is_empty() {
                self.body_colliders.remove(&body);
            }
        }
        if let Some(handle) = state.handle {
            self.world.remove_collider(handle);
            // Keep the handle mapping until pending events are drained so
            // "stopped" events for removed colliders can still be resolved.
            self.retired.push(handle);
        }
    }

    fn rapier_body_type(ty: BodyType) -> rp::RigidBodyType {
        match ty {
            BodyType::Dynamic => rp::RigidBodyType::Dynamic,
            BodyType::Fixed => rp::RigidBodyType::Fixed,
            BodyType::KinematicPosition => rp::RigidBodyType::KinematicPositionBased,
            BodyType::KinematicVelocity => rp::RigidBodyType::KinematicVelocityBased,
        }
    }

    fn build_body(
        id: EntityId,
        authored: &RigidBody,
        translation: Vec3,
        rotation: Quat,
        velocity: Velocity,
    ) -> rp::RigidBody {
        let finite_vec = |v: Vec3| if v.is_finite() { v } else { Vec3::ZERO };
        let mut body = rp::RigidBodyBuilder::new(Self::rapier_body_type(authored.body_type))
            // Maps rapier's awake bodies back to entities (see `step`).
            .user_data(u128::from(id.0))
            .pose(pose(translation, rotation))
            .linvel(to_rp(finite_vec(velocity.linear)))
            .angvel(to_rp(finite_vec(velocity.angular)))
            .build();
        Self::update_body(&mut body, None, authored);
        body
    }

    /// Applies the authored settings that differ from `old` (all of them for
    /// a new body) to a rapier body in place. Editing a body therefore never
    /// re-creates it: contacts, sensor overlaps and joints carry on without
    /// spurious exit/enter events.
    fn update_body(body: &mut rp::RigidBody, old: Option<&RigidBody>, new: &RigidBody) {
        let finite_or = |v: f32, d: f32| if v.is_finite() { v } else { d };
        let changed = |f: &dyn Fn(&RigidBody) -> bool| old.is_none_or(|o| f(o) != f(new));
        let changed_f32 =
            |f: &dyn Fn(&RigidBody) -> f32| old.is_none_or(|o| !same_f32(f(o), f(new)));
        if old.is_some_and(|o| o.body_type != new.body_type) {
            body.set_body_type(Self::rapier_body_type(new.body_type), true);
        }
        if changed_f32(&|b| b.linear_damping) {
            body.set_linear_damping(finite_or(new.linear_damping, 0.0).max(0.0));
        }
        if changed_f32(&|b| b.angular_damping) {
            body.set_angular_damping(finite_or(new.angular_damping, 0.0).max(0.0));
        }
        if changed_f32(&|b| b.gravity_scale) {
            body.set_gravity_scale(finite_or(new.gravity_scale, 1.0), true);
        }
        if changed(&|b| b.ccd) {
            body.enable_ccd(new.ccd);
        }
        if changed(&|b| b.can_sleep) {
            let a = body.activation_mut();
            if new.can_sleep {
                a.normalized_linear_threshold =
                    rp::RigidBodyActivation::default_normalized_linear_threshold();
                a.angular_threshold = rp::RigidBodyActivation::default_angular_threshold();
            } else {
                a.normalized_linear_threshold = -1.0;
                a.angular_threshold = -1.0;
            }
            if old.is_some() {
                body.wake_up(true);
            }
        }
        let locks = |b: &RigidBody| (b.lock_translation, b.lock_rotation, b.lock_rotations);
        if old.is_none_or(|o| locks(o) != locks(new)) {
            let rot_lock = |axis: usize| new.lock_rotations || new.lock_rotation[axis];
            body.set_enabled_translations(
                !new.lock_translation[0],
                !new.lock_translation[1],
                !new.lock_translation[2],
                true,
            );
            body.set_enabled_rotations(!rot_lock(0), !rot_lock(1), !rot_lock(2), true);
            // Locks stop forces, not existing motion along the axis.
            let v = without_locked(
                new,
                Velocity {
                    linear: from_rp(body.linvel()),
                    angular: from_rp(body.angvel()),
                },
            );
            body.set_linvel(to_rp(v.linear), false);
            body.set_angvel(to_rp(v.angular), false);
        }
        if !explicit_mass(new)
            && (old.is_none_or(explicit_mass) || changed_f32(&|b| b.additional_mass))
        {
            // Explicit mass properties are applied by
            // `update_mass_properties`; otherwise only the extra mass.
            let extra = finite_or(new.additional_mass, 0.0).max(0.0);
            body.set_additional_mass(extra, old.is_some());
        }
    }

    /// `true` if a change between two authored bodies affects the mass
    /// properties `update_mass_properties` computes.
    fn mass_changed(old: &RigidBody, new: &RigidBody) -> bool {
        explicit_mass(old) != explicit_mass(new)
            || !same_f32(old.mass, new.mass)
            || !same_f32(old.additional_mass, new.additional_mass)
            || match (old.center_of_mass, new.center_of_mass) {
                (Some(a), Some(b)) => !same_vec3(a, b),
                (None, None) => false,
                _ => true,
            }
    }

    /// Builds the shape of a collider: its mesh shape when it has a
    /// [`MeshCollider`] (at the scale of `bucket`), else its primitive (at
    /// `scale`).
    fn collider_shape(
        &mut self,
        authored: &Collider,
        mesh: Option<&MeshCollider>,
        scale: Vec3,
        bucket: [i32; 3],
        body_type: Option<BodyType>,
    ) -> Result<rp::SharedShape, String> {
        let Some(mesh) = mesh else {
            return Ok(shapes::primitive_shape(&authored.shape, scale));
        };
        if !mesh.shape.is_convex() && body_type == Some(BodyType::Dynamic) {
            return Err(
                "triangle-mesh and heightfield colliders only work on fixed or kinematic bodies \
                 (use a convex hull for dynamic bodies)"
                    .into(),
            );
        }
        let scale = shapes::bucket_scale(bucket);
        if let MeshColliderShape::Heightfield {
            rows,
            cols,
            heights,
            size,
        } = &mesh.shape
        {
            return shapes::heightfield_shape(*rows, *cols, heights, *size, scale);
        }
        let Some(key) = MeshShapeKey::of(&mesh.shape, bucket) else {
            return Err("unsupported mesh collider shape".into());
        };
        if let Some(shape) = self.shape_cache.get(&key) {
            return Ok(shape);
        }
        let convex = key.convex;
        let build = |vertices: &[Vec3], triangles: &[[u32; 3]]| {
            if convex {
                shapes::convex_from(vertices, scale).map(|s| (s, vertices.len()))
            } else {
                shapes::trimesh_from(vertices, triangles, scale).map(|s| (s, triangles.len()))
            }
        };
        let (shape, elements) = match &mesh.shape {
            MeshColliderShape::ConvexPoints { points } => {
                mesh.shape.validate().map_err(|e| e.to_string())?;
                build(points, &[])?
            }
            MeshColliderShape::TriangleList {
                vertices,
                triangles,
            } => {
                mesh.shape.validate().map_err(|e| e.to_string())?;
                build(vertices, triangles)?
            }
            _ => {
                let provider = self
                    .mesh_provider
                    .as_ref()
                    .ok_or_else(|| "no mesh source is available to load the mesh".to_string())?;
                let geometry = match &mesh.shape {
                    MeshColliderShape::GltfMesh { path, mesh, .. } => {
                        provider.gltf_mesh(path, *mesh)?
                    }
                    MeshColliderShape::TriMesh { mesh: source }
                    | MeshColliderShape::ConvexHull { mesh: source } => provider.mesh(source)?,
                    _ => return Err("unsupported mesh collider shape".into()),
                };
                build(&geometry.vertices, &geometry.triangles)?
            }
        };
        self.shape_cache.insert(key, shape.clone(), elements);
        Ok(shape)
    }

    /// A new rapier collider with every authored setting applied.
    fn new_collider(
        authored: &Collider,
        shape: rp::SharedShape,
        id: EntityId,
        massless: bool,
        kinematic: bool,
    ) -> rp::Collider {
        let mut c = rp::ColliderBuilder::new(shape)
            .active_events(
                rp::ActiveEvents::COLLISION_EVENTS | rp::ActiveEvents::CONTACT_FORCE_EVENTS,
            )
            .user_data(u128::from(id.0))
            .build();
        Self::update_collider_settings(&mut c, None, (authored, massless, kinematic));
        c
    }

    /// Applies the material, layer, sensor and density settings that differ
    /// from `old` (all of them for a new collider) in place. Calling a rapier
    /// setter re-evaluates the collider's pairs, so unchanged values are
    /// left alone: an edit that keeps two colliders touching produces no
    /// collision events, and one that separates them produces exactly one
    /// exit.
    fn update_collider_settings(
        c: &mut rp::Collider,
        old: Option<(&Collider, bool, bool)>,
        new: (&Collider, bool, bool),
    ) {
        let (a, massless, kinematic) = new;
        let finite_or = |v: f32, d: f32| if v.is_finite() { v } else { d };
        let differs_f32 =
            |f: &dyn Fn(&Collider) -> f32| old.is_none_or(|(o, _, _)| !same_f32(f(o), f(a)));
        if differs_f32(&|c| c.friction) {
            c.set_friction(finite_or(a.friction, 0.5).max(0.0));
        }
        if old.is_none_or(|(o, _, _)| o.friction_combine != a.friction_combine) {
            c.set_friction_combine_rule(combine_rule(a.friction_combine));
        }
        if differs_f32(&|c| c.restitution) {
            c.set_restitution(finite_or(a.restitution, 0.0).clamp(0.0, 1.0));
        }
        if differs_f32(&|c| c.density) || old.is_none_or(|(_, m, _)| m != massless) {
            c.set_density(if massless {
                0.0
            } else {
                finite_or(a.density, 1.0).max(1e-6)
            });
        }
        if old.is_none_or(|(o, _, _)| o.is_sensor != a.is_sensor) {
            c.set_sensor(a.is_sensor);
        }
        if old.is_none_or(|(o, _, _)| o.layers != a.layers || o.mask != a.mask) {
            c.set_collision_groups(rp::InteractionGroups::new(
                rp::Group::from(a.layers),
                rp::Group::from(a.mask),
                rp::InteractionTestMode::And,
            ));
        }
        if differs_f32(&|c| c.contact_force_threshold) {
            c.set_contact_force_event_threshold(finite_or(a.contact_force_threshold, 0.0).max(0.0));
        }
        if old.is_none_or(|(_, _, k)| k != kinematic) {
            // Kinematic-vs-fixed contacts (characters and platforms against
            // the level) are only computed for colliders of kinematic
            // bodies; a pair is active if either collider enables it.
            let mut types = rp::ActiveCollisionTypes::default();
            if kinematic {
                types |= rp::ActiveCollisionTypes::KINEMATIC_FIXED;
            }
            c.set_active_collision_types(types);
        }
    }

    /// Creates, updates and removes physics objects to match the ECS. Expects
    /// global transforms to be up to date.
    pub fn sync_from_world(&mut self, world: &World) {
        self.sync_from_world_except(world, &IdSet::default());
    }

    /// [`Physics::sync_from_world`], treating the entities in `gone` as if
    /// they were already removed: their bodies, colliders and joints are
    /// dropped (and come back if they are synced again later). The runtime
    /// passes the entities scripts destroyed, which stay in the world until
    /// the frame ends but must not collide in the fixed steps left in it.
    /// `gone` must hold whole subtrees (a destroyed entity and its
    /// descendants).
    pub fn sync_from_world_except(&mut self, world: &World, gone: &IdSet) {
        let _scope = ember_core::profiler::scope("physics: sync");
        let mut mass_dirty: BTreeSet<EntityId> = BTreeSet::new();
        let mut inactive = world.inactive_entities();
        inactive.extend(gone.iter().copied());
        // Only the entities edited since the last sync (with their subtrees:
        // a parent's edit moves its children's bodies and colliders) can
        // differ from the simulation; `None` compares everything. An edit
        // of local components only (a vehicle's controls or a velocity set
        // by a script every tick) concerns the entity's own body, so the
        // colliders and the subtrees follow the moves alone.
        // Past one logged edit per entity (every body moving), one pass over
        // everything beats looking each edited entity up. The log counts an
        // entity edited between two readers' looks more than once, so a
        // tighter cap would give up on a few hundred script edits a tick.
        // The full pass costs what the physics objects cost, so a world with
        // few of them takes it as soon as the edits outnumber them: an
        // animated crowd writes 100,000 bones a frame, and following each
        // into its subtree cost 45 ms where the full pass costs 0.2.
        let max = sync_edit_cap(world.len(), self.bodies.len() + self.colliders.len());
        let mut vehicles_dirty: Option<IdSet> = None;
        let mut collider_scope: Option<Vec<EntityId>> = None;
        let (changes, now) =
            world.changes_since_skipping(self.change_cursor, &self.own_writes, max);
        let (moves, _) = world.moves_since_skipping(self.change_cursor, &self.own_writes, max);
        self.change_cursor = Some(now);
        self.own_writes.clear();
        let scope = match (changes, moves) {
            (Changes::Entities(edited), Changes::Entities(mut moved)) => {
                // Entities entering or leaving `gone` change without an edit.
                moved.extend(gone.iter().copied());
                moved.extend(self.excluded.iter().copied());
                moved.sort_unstable();
                moved.dedup();
                let moved = world.with_subtrees(&moved);
                // What a vehicle's wheels depend on: the moved entities and
                // their parents (a wheel added, removed or retuned).
                let mut dirty: IdSet = moved.iter().copied().collect();
                dirty.extend(moved.iter().filter_map(|&id| world.parent(id)));
                vehicles_dirty = Some(dirty);
                let mut scope = moved.clone();
                collider_scope = Some(moved);
                scope.extend(edited);
                scope.sort_unstable();
                scope.dedup();
                Some(scope)
            }
            _ => None,
        };
        if self.excluded != *gone {
            self.excluded = gone.clone();
        }
        {
            let _s = ember_core::profiler::scope("physics sync: bodies");
            self.sync_bodies(world, &inactive, scope.as_deref(), &mut mass_dirty);
        }
        {
            let _s = ember_core::profiler::scope("physics sync: colliders");
            self.sync_colliders(world, &inactive, collider_scope.as_deref(), &mut mass_dirty);
        }
        self.update_mass_properties(&mass_dirty);
        {
            let _s = ember_core::profiler::scope("physics sync: joints");
            self.sync_joints(world, &inactive);
        }
        {
            let _s = ember_core::profiler::scope("physics sync: vehicles");
            self.sync_vehicles(world, &inactive, vehicles_dirty.as_ref());
        }
        self.characters.retain(|id, _| world.contains(*id));
        self.motors.retain(|id, _| world.contains(*id));
        self.retain_character_touches(world);
        self.diagnostics
            .reported
            .retain(|(id, _), _| world.contains(*id));

        // ---- Deferred commands ---------------------------------------------
        // Commands for bodies that do not exist (yet) are dropped.
        for (id, cmd) in std::mem::take(&mut self.pending) {
            self.apply_command(id, cmd);
        }

        let _s = ember_core::profiler::scope("physics sync: query bounds");
        self.refresh_query_aabbs();
    }

    /// Syncs the bodies of every entity (`scope` `None`) or of the entities
    /// in `scope` (ascending) only.
    fn sync_bodies(
        &mut self,
        world: &World,
        inactive: &IdSet,
        scope: Option<&[EntityId]>,
        mass_dirty: &mut BTreeSet<EntityId>,
    ) {
        type Row<'a> = (
            &'a Uid,
            &'a RigidBody,
            Option<&'a Velocity>,
            Option<&'a Transform>,
            Option<&'a Parent>,
        );
        let read = |(u, rb, v, t, p): Row<'_>| {
            (
                u.0,
                *rb,
                v.copied().unwrap_or_default(),
                t.copied().unwrap_or_default(),
                p.map(|p| p.0),
            )
        };
        // One query (or view) reads everything the sync compares, instead
        // of a few lookups per body.
        let mut body_entities: Vec<(EntityId, RigidBody, Velocity, Transform, Option<EntityId>)> =
            match scope {
                None => world
                    .ecs()
                    .query::<Row<'_>>()
                    .iter()
                    .filter(|(u, ..)| !inactive.contains(&u.0))
                    .map(read)
                    .collect(),
                Some(ids) => {
                    let view = world.ecs().view::<Row<'_>>();
                    ids.iter()
                        .filter(|id| !inactive.contains(id))
                        .filter_map(|id| world.handle(*id))
                        .filter_map(|e| view.get(e).map(read))
                        .collect()
                }
            };
        // Deterministic insertion order keeps the simulation reproducible.
        body_entities.sort_unstable_by_key(|(id, ..)| *id);
        let stale = match scope {
            None => sorted_difference(
                self.bodies.keys().copied(),
                body_entities.iter().map(|(id, ..)| *id),
            ),
            Some(ids) => sorted_difference(
                ids.iter()
                    .copied()
                    .filter(|id| self.bodies.contains_key(id)),
                body_entities.iter().map(|(id, ..)| *id),
            ),
        };
        let mut create = Vec::new();
        let mut resync = |state: Option<&mut BodyState>,
                          (id, authored, velocity, local, parent): (
            EntityId,
            RigidBody,
            Velocity,
            Transform,
            Option<EntityId>,
        )| {
            let ecs_pose = EcsPose::from_parts(world, &local, parent);
            if parent.is_some() {
                self.parented.insert(id);
            } else if !self.parented.is_empty() {
                self.parented.remove(&id);
            }
            match state {
                Some(state) if self.world.bodies.contains(state.handle) => {
                    Self::resync_body(
                        world,
                        &mut self.world.bodies,
                        &mut self.dirty_bodies,
                        &mut self.touched,
                        &mut self.moved_fixed,
                        mass_dirty,
                        (id, state),
                        authored,
                        velocity,
                        ecs_pose,
                    );
                }
                _ => create.push((id, authored, velocity, ecs_pose)),
            }
        };
        match scope {
            // Both sequences ascend: walk the states alongside the entities
            // instead of looking each one up.
            None => {
                let mut states = self.bodies.iter_mut().peekable();
                for entry in body_entities {
                    let id = entry.0;
                    while states.next_if(|(k, _)| **k < id).is_some() {}
                    resync(states.next_if(|(k, _)| **k == id).map(|(_, s)| s), entry);
                }
            }
            Some(_) => {
                for entry in body_entities {
                    resync(self.bodies.get_mut(&entry.0), entry);
                }
            }
        }
        // Bodies to (re)create are built afterwards, still in ascending order.
        for (id, authored, velocity, ecs_pose) in create {
            self.remove_body(id);
            // `remove_body` forgot whether it has a parent.
            if world.parent(id).is_some() {
                self.parented.insert(id);
            }
            let (translation, rotation) = world_pose(world, id);
            let v = without_locked(&authored, velocity);
            let body = Self::build_body(id, &authored, translation, rotation, v);
            let handle = self.world.insert_body(body);
            let at = (translation, rotation);
            self.bodies.insert(
                id,
                BodyState {
                    handle,
                    authored,
                    synced_pose: ecs_pose,
                    synced_velocity: velocity,
                    previous: at,
                    current: at,
                    written: false,
                },
            );
            mass_dirty.insert(id);
            self.dirty_bodies.push(handle);
            self.touched.push(id);
        }
        for id in stale {
            self.remove_body(id);
        }
    }

    /// Applies the ECS state of one simulated body that may have been
    /// edited. Rapier's `get_mut` marks a body as modified (rapier then
    /// re-processes it in the next step), so it is only called for what
    /// actually changed.
    #[allow(clippy::too_many_arguments)]
    fn resync_body(
        world: &World,
        bodies: &mut rp::RigidBodySet,
        dirty_bodies: &mut Vec<rp::RigidBodyHandle>,
        touched: &mut Vec<EntityId>,
        moved_fixed: &mut Vec<EntityId>,
        mass_dirty: &mut BTreeSet<EntityId>,
        (id, state): (EntityId, &mut BodyState),
        authored: RigidBody,
        velocity: Velocity,
        ecs_pose: EcsPose,
    ) {
        if !same_body(&state.authored, &authored)
            && let Some(body) = bodies.get_mut(state.handle)
        {
            Self::update_body(body, Some(&state.authored), &authored);
            if Self::mass_changed(&state.authored, &authored) {
                mass_dirty.insert(id);
            }
            state.authored = authored;
            touched.push(id);
        }
        if ecs_pose != state.synced_pose
            && let Some(body) = bodies.get_mut(state.handle)
        {
            let (translation, rotation) = world_pose(world, id);
            let target = pose(translation, rotation);
            if authored.body_type == BodyType::KinematicPosition {
                body.set_next_kinematic_position(target);
            } else {
                body.set_position(target, true);
                // A trigger may jump around: it carries nothing, and overlaps
                // follow it all the same.
                let trigger = world.get::<Collider>(id).is_some_and(|c| c.is_sensor);
                if authored.body_type == BodyType::Fixed
                    && !trigger
                    && moved_fixed.len() < MAX_MOVED_FIXED
                {
                    moved_fixed.push(id);
                }
                // A teleport is not motion: never interpolate across it.
                state.previous = (translation, rotation);
                state.current = state.previous;
                dirty_bodies.push(state.handle);
            }
            state.synced_pose = ecs_pose;
            touched.push(id);
        }
        if velocity != state.synced_velocity
            && let Some(body) = bodies.get_mut(state.handle)
        {
            let allowed = without_locked(&authored, velocity);
            body.set_linvel(to_rp(allowed.linear), true);
            body.set_angvel(to_rp(allowed.angular), true);
            state.synced_velocity = velocity;
            touched.push(id);
        }
    }

    /// Syncs the colliders of every entity (`scope` `None`) or of the
    /// entities in `scope` (ascending) only.
    fn sync_colliders(
        &mut self,
        world: &World,
        inactive: &IdSet,
        scope: Option<&[EntityId]>,
        mass_dirty: &mut BTreeSet<EntityId>,
    ) {
        type Row<'a> = (
            &'a Uid,
            Option<&'a Collider>,
            Option<&'a MeshCollider>,
            Option<&'a RigidBody>,
            Option<&'a Transform>,
            Option<&'a Parent>,
        );
        let wanted =
            |(u, c, m, ..): &Row<'_>| (c.is_some() || m.is_some()) && !inactive.contains(&u.0);
        fn read<'a>(
            (u, c, m, rb, t, p): Row<'a>,
        ) -> (EntityId, Collider, Option<&'a MeshCollider>, Option<Vec3>) {
            // The world scale of a root body's own frame is its local
            // scale (see `body_scale`).
            let root_body_scale =
                (rb.is_some() && p.is_none()).then(|| t.map(|t| t.scale).unwrap_or(Vec3::ONE));
            (u.0, c.copied().unwrap_or_default(), m, root_body_scale)
        }
        // One query (or view) reads what the common case needs (a collider
        // on a root body entity) instead of several lookups per collider.
        let mut query;
        let view;
        let mut entities: Vec<(EntityId, Collider, Option<&MeshCollider>, Option<Vec3>)> =
            match scope {
                None => {
                    query = world.ecs().query::<Row<'_>>();
                    query.iter().filter(wanted).map(read).collect()
                }
                Some(ids) => {
                    view = world.ecs().view::<Row<'_>>();
                    ids.iter()
                        .filter_map(|id| world.handle(*id))
                        .filter_map(|e| view.get(e))
                        .filter(wanted)
                        .map(read)
                        .collect()
                }
            };
        entities.sort_unstable_by_key(|(id, ..)| *id);
        let stale = match scope {
            None => sorted_difference(
                self.colliders.keys().copied(),
                entities.iter().map(|(id, ..)| *id),
            ),
            Some(ids) => sorted_difference(
                ids.iter()
                    .copied()
                    .filter(|id| self.colliders.contains_key(id)),
                entities.iter().map(|(id, ..)| *id),
            ),
        };
        for id in stale {
            if let Some(b) = self.colliders.get(&id).and_then(|c| c.body) {
                mass_dirty.insert(b);
            }
            self.remove_collider(id);
            self.diagnostics.clear(id, "collider");
        }

        // First pass: keep only the colliders that changed. Most steps
        // change none; walking the body and collider states alongside the
        // (ascending) entities needs no map lookups for colliders on root
        // bodies (the common case) when every entity is compared.
        let mut work = Vec::new();
        {
            let mut body_states = OrderedLookup::new(&self.bodies, scope.is_none());
            let mut collider_states = OrderedLookup::new(&self.colliders, scope.is_none());
            for (id, authored, mesh, root_body_scale) in entities {
                let (body_entity, body_state) = if root_body_scale.is_some() {
                    (Some(id), body_states.find(id))
                } else {
                    let b = body_entity_for(world, id);
                    (b, b.and_then(|b| self.bodies.get(&b)))
                };
                let inputs = ColliderInputs::new(
                    world,
                    id,
                    authored,
                    mesh,
                    root_body_scale,
                    body_entity,
                    body_state,
                );
                let state = collider_states.find(id);
                let unchanged = state.is_some_and(|s| {
                    matches!(
                        collider_action(Some(s), &inputs, &self.world.colliders),
                        ColliderAction::Keep
                    ) && inputs.rel_trans == s.relative_translation
                        && inputs.rel_rot == s.relative_rotation
                });
                if !unchanged {
                    work.push(inputs);
                }
            }
        }
        for inputs in work {
            let ColliderInputs {
                id,
                authored,
                mesh,
                body_entity,
                scale,
                rel_rot,
                rel_trans,
                bucket: _,
                body_handle,
                body_type,
                kinematic,
                massless,
            } = inputs;
            let action = collider_action(self.colliders.get(&id), &inputs, &self.world.colliders);
            let bucket = shapes::scale_bucket(scale);
            let mesh_owned = match action {
                ColliderAction::Keep => None,
                _ => mesh.cloned(),
            };
            match action {
                ColliderAction::Create => {
                    if let Some(b) = self.colliders.get(&id).and_then(|c| c.body) {
                        mass_dirty.insert(b);
                    }
                    if let Some(b) = body_entity {
                        mass_dirty.insert(b);
                    }
                    self.remove_collider(id);
                    let handle = match self.collider_shape(
                        &authored,
                        mesh_owned.as_ref(),
                        scale,
                        bucket,
                        body_type,
                    ) {
                        Ok(shape) => {
                            self.diagnostics.clear(id, "collider");
                            let mut collider =
                                Self::new_collider(&authored, shape, id, massless, kinematic);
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
                            self.dirty_colliders.push(handle);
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
                    if let Some(b) = body_entity {
                        self.body_colliders.entry(b).or_default().insert(id);
                    }
                    self.colliders.insert(
                        id,
                        ColliderState {
                            handle,
                            authored,
                            mesh: mesh_owned,
                            scale,
                            bucket,
                            body: body_entity,
                            body_type,
                            massless,
                            relative_translation: rel_trans,
                            relative_rotation: rel_rot,
                        },
                    );
                    continue;
                }
                ColliderAction::Update { reshape, settings } => {
                    let Some(old) = self.colliders.get(&id).cloned() else {
                        continue;
                    };
                    let Some(handle) = old.handle else {
                        continue;
                    };
                    if reshape {
                        match self.collider_shape(
                            &authored,
                            mesh_owned.as_ref(),
                            scale,
                            bucket,
                            body_type,
                        ) {
                            Ok(shape) => {
                                self.diagnostics.clear(id, "collider");
                                if let Some(c) = self.world.colliders.get_mut(handle) {
                                    c.set_shape(shape);
                                }
                                self.dirty_colliders.push(handle);
                            }
                            Err(message) => {
                                self.diagnostics.report(
                                    id,
                                    "collider",
                                    format!("entity {id}: collider removed: {message}"),
                                );
                                self.world.remove_collider(handle);
                                self.retired.push(handle);
                                if let Some(state) = self.colliders.get_mut(&id) {
                                    state.handle = None;
                                    state.authored = authored;
                                    state.mesh = mesh_owned;
                                    state.scale = scale;
                                    state.bucket = bucket;
                                    state.body_type = body_type;
                                    state.massless = massless;
                                }
                                if let Some(b) = body_entity {
                                    mass_dirty.insert(b);
                                }
                                continue;
                            }
                        }
                        if let Some(b) = body_entity {
                            mass_dirty.insert(b);
                        }
                    }
                    if settings {
                        if let Some(c) = self.world.colliders.get_mut(handle) {
                            let old_kinematic = matches!(
                                old.body_type,
                                Some(BodyType::KinematicPosition | BodyType::KinematicVelocity)
                            );
                            Self::update_collider_settings(
                                c,
                                Some((&old.authored, old.massless, old_kinematic)),
                                (&authored, massless, kinematic),
                            );
                        }
                        if (!same_f32(old.authored.density, authored.density)
                            || old.massless != massless)
                            && let Some(b) = body_entity
                        {
                            mass_dirty.insert(b);
                        }
                    }
                    if let Some(state) = self.colliders.get_mut(&id) {
                        state.authored = authored;
                        state.mesh = mesh_owned;
                        state.scale = scale;
                        state.bucket = bucket;
                        state.body_type = body_type;
                        state.massless = massless;
                    }
                }
                ColliderAction::Keep => {}
            }
            // Pose relative to the body (or the world).
            if let Some(state) = self.colliders.get_mut(&id) {
                let moved =
                    rel_trans != state.relative_translation || rel_rot != state.relative_rotation;
                if moved
                    && let Some(handle) = state.handle
                    && let Some(c) = self.world.colliders.get_mut(handle)
                {
                    if state.body.is_some() {
                        c.set_position_wrt_parent(pose(rel_trans, rel_rot));
                    } else {
                        c.set_position(pose(rel_trans, rel_rot));
                    }
                    state.relative_translation = rel_trans;
                    state.relative_rotation = rel_rot;
                    self.dirty_colliders.push(handle);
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
            let attached = self.body_colliders.get(id).into_iter().flatten();
            for c in attached.filter_map(|c| self.colliders.get(c)) {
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

    /// Pushes up-to-date AABBs of the colliders created, reshaped, moved or
    /// teleported since the last call into the broad-phase BVH, so scene
    /// queries (ray casts, overlaps) see them before the next step. The next
    /// step's broad-phase update accounts for these changes, so no contact
    /// events are lost. Only dirty colliders are visited, so spawning one
    /// body costs the same in a large scene as in a small one.
    fn refresh_query_aabbs(&mut self) {
        let mut handles = std::mem::take(&mut self.dirty_colliders);
        for b in std::mem::take(&mut self.dirty_bodies) {
            if let Some(body) = self.world.bodies.get(b) {
                handles.extend_from_slice(body.colliders());
            }
        }
        // Deterministic order (the BVH layout depends on it).
        handles.sort_unstable_by_key(|h| h.into_raw_parts());
        handles.dedup();
        for handle in handles {
            let Some(collider) = self.world.colliders.get(handle) else {
                continue;
            };
            let world_pose = match collider.parent() {
                Some(parent) => {
                    let Some(body) = self.world.bodies.get(parent) else {
                        continue;
                    };
                    let local = collider
                        .position_wrt_parent()
                        .copied()
                        .unwrap_or(rp::Pose::IDENTITY);
                    *body.position() * local
                }
                None => *collider.position(),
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
        if matches!(
            cmd,
            Command::Force(_) | Command::ForceAtPoint(..) | Command::Torque(_)
        ) {
            self.forced.push(state.handle);
        }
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

    /// Queues a force, torque or impulse for the next sync.
    ///
    /// Commands are applied in [`Physics::sync_from_world`], after the
    /// bodies took the poses scripts gave them: a force *at a point* turns
    /// into a torque around the body's centre of mass, so applying it before
    /// a pending teleport is synced would use the old centre (a car moved
    /// 100 m and pushed at its wheels would spin wildly). They act on the
    /// next step either way.
    fn command(&mut self, id: EntityId, cmd: Command) {
        self.pending.push((id, cmd));
    }

    /// Adds a continuous force for the next step (forces, torques and
    /// impulses are applied at the next sync, see `command`).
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
        let _scope = ember_core::profiler::scope("physics: step");
        // Only bodies that can move are visited: the awake ones, the ones
        // the sync just moved, and those that moved in the last step (their
        // previous pose catches up). Every other body is asleep or fixed and
        // already has `previous == current`, so a world of resting bodies
        // costs nothing here.
        // When most bodies are awake, one walk over all of them is cheaper
        // than collecting and sorting the awake ones.
        let all = dense(
            self.world.islands.num_active_bodies() + self.moving.len() + self.touched.len(),
            self.bodies.len(),
        );
        let mut watch = Vec::new();
        let rapier_bodies = &self.world.bodies;
        if all {
            for state in self.bodies.values_mut() {
                if let Some(b) = rapier_bodies.get(state.handle) {
                    state.previous = (from_rp(b.translation()), quat_from_rp(b.rotation()));
                }
            }
        } else {
            watch = std::mem::take(&mut self.moving);
            watch.extend_from_slice(&self.touched);
            watch.extend(self.awake_entities());
            watch.sort_unstable();
            watch.dedup();
            visit_bodies(&mut self.bodies, &watch, |_, state| {
                if let Some(b) = rapier_bodies.get(state.handle) {
                    state.previous = (from_rp(b.translation()), quat_from_rp(b.rotation()));
                }
            });
        }
        self.world.integration_parameters.dt = dt;
        // The vehicles' wheel casts and rapier's step run on the same pool,
        // which a small step keeps small (see `small_step_pool`).
        let small = self.small_step();
        // A world with every body asleep and nothing woken steps in a few
        // microseconds: handing it to the pool would cost more than the step.
        let idle = self.world.islands.num_active_bodies() + self.touched.len() == 0;
        let (world, vehicles, collector) = (&mut self.world, &mut self.vehicles, &self.collector);
        let mut simulate = move || {
            {
                let _s = ember_core::profiler::scope("physics: vehicles");
                vehicles.update(world, dt);
            }
            let _s = ember_core::profiler::scope("physics: rapier step");
            world.step_with_events(&(), collector);
        };
        if idle {
            simulate();
        } else {
            run_step(small, simulate);
        }
        self.collect_events();
        self.age_character_touches(dt);
        self.check_joint_breaks(dt);
        // Forces and torques last one step. Only the bodies that were given
        // one are touched: rapier's `get_mut` marks a body as modified.
        let mut forced = std::mem::take(&mut self.forced);
        forced.sort_unstable_by_key(|h| h.into_raw_parts());
        forced.dedup();
        for handle in forced {
            if let Some(b) = self.world.bodies.get_mut(handle) {
                b.reset_forces(false);
                b.reset_torques(false);
            }
        }
        let rapier_bodies = &self.world.bodies;
        if all {
            self.moving.clear();
            for (id, state) in self.bodies.iter_mut() {
                if let Some(b) = rapier_bodies.get(state.handle) {
                    state.current = (from_rp(b.translation()), quat_from_rp(b.rotation()));
                    if state.previous != state.current {
                        self.moving.push(*id);
                    }
                }
            }
            self.stepped_all = true;
            return;
        }
        // Bodies woken during the step moved too.
        watch.extend(self.awake_entities());
        watch.sort_unstable();
        watch.dedup();
        let moving = &mut self.moving;
        visit_bodies(&mut self.bodies, &watch, |id, state| {
            if let Some(b) = rapier_bodies.get(state.handle) {
                state.current = (from_rp(b.translation()), quat_from_rp(b.rotation()));
                if state.previous != state.current {
                    moving.push(id);
                }
            }
        });
        self.stepped.append(&mut watch);
    }

    /// The entities of the bodies rapier keeps awake (dynamic and kinematic
    /// bodies that are not sleeping).
    fn awake_entities(&self) -> Vec<EntityId> {
        self.world
            .active_bodies()
            .filter_map(|(_, b)| u64::try_from(b.user_data).ok().map(EntityId))
            .collect()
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
            let sensor = flags.contains(rp::CollisionEventFlags::SENSOR);
            // A character's solid touches are also reported by its
            // controller (see `character_touch`): one start and one end.
            if !sensor && !self.merge_rapier_contact(a, b, started) {
                continue;
            }
            self.events.push(ContactEvent {
                collider_a: a,
                collider_b: b,
                body_a: self.body_of(a),
                body_b: self.body_of(b),
                started,
                sensor,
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
        // Drop the mappings of colliders removed before this step.
        for handle in std::mem::take(&mut self.retired) {
            if self.world.colliders.get(handle).is_none() {
                self.collider_entities.remove(&handle);
            }
        }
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
        let _scope = ember_core::profiler::scope("physics: write back");
        for id in std::mem::take(&mut self.broken_joints) {
            let _ = world.remove::<ember_core::Joint>(id);
        }
        // The poses and velocities written below are exactly what the
        // simulation holds (and `synced_pose`/`synced_velocity` record them),
        // so the next sync skips these writes: otherwise every awake body
        // would be compared again next step (and past a quarter of the world
        // the sync re-reads everything).
        let start = world.change_cursor();
        let (written, written_children) = {
            let _s = ember_core::profiler::scope("physics write back: bodies");
            self.write_back_poses(world)
        };
        {
            let _s = ember_core::profiler::scope("physics write back: wheels");
            self.write_wheel_poses(world);
        }
        let end = world.change_cursor();
        if end != start {
            // One refresh for the bodies and the wheels below them (none
            // when nothing was written).
            let _s = ember_core::profiler::scope("physics write back: transforms");
            world.update_global_transforms();
        }
        // Snapshot the poses of child bodies exactly as the ECS now stores
        // them (after their parents were written too), so the next sync
        // recognizes them as untouched.
        for id in written_children {
            let pose = EcsPose::read(world, id);
            if let Some(s) = self.bodies.get_mut(&id) {
                s.synced_pose = pose;
            }
        }
        self.note_own_writes(start, end);
        // A fixed body below a written one is not written itself, but its
        // world pose followed its ancestor: the sync must still move it (its
        // colliders come along as its subtree).
        for &child in &self.parented {
            if self
                .bodies
                .get(&child)
                .is_some_and(|s| s.authored.body_type == BodyType::Fixed)
                && has_ancestor_in(world, child, &written)
            {
                world.mark_changed(child);
            }
        }
    }

    /// Remembers that the change log between `start` and `end` holds only
    /// this simulation's own writes, which the next sync leaves out. Past a
    /// few dozen spans (many frames without a step) the rest are not kept:
    /// the sync then merely compares more than it needs to.
    fn note_own_writes(&mut self, start: ChangeCursor, end: ChangeCursor) {
        if start != end && self.own_writes.len() < MAX_OWN_WRITE_SPANS {
            self.own_writes.push((start, end));
        }
    }

    /// The pose and velocity writes of [`Physics::write_back`], which
    /// refreshes the world transforms afterwards. Returns the written bodies
    /// when some body has a parent (empty otherwise: only parented bodies
    /// need them) and the written bodies that have a parent, whose synced
    /// pose is taken after the refresh.
    fn write_back_poses(&mut self, world: &mut World) -> (BTreeSet<EntityId>, Vec<EntityId>) {
        // Only bodies that were awake in a step or that the sync touched can
        // hold a pose or velocity the ECS lacks.
        let all = std::mem::take(&mut self.stepped_all);
        let mut candidates = std::mem::take(&mut self.stepped);
        candidates.append(&mut self.touched);
        candidates.sort_unstable();
        candidates.dedup();
        let mut ids: Vec<(usize, EntityId)> = Vec::new();
        let rapier_bodies = &self.world.bodies;
        let parented = &self.parented;
        let mut consider = |id: EntityId, state: &BodyState| {
            if state.authored.body_type == BodyType::Fixed {
                return;
            }
            if !parented.contains(&id)
                && state.written
                && state.previous == state.current
                && rapier_bodies.get(state.handle).is_some_and(|b| {
                    from_rp(b.linvel()) == state.synced_velocity.linear
                        && from_rp(b.angvel()) == state.synced_velocity.angular
                })
            {
                // A root body that did not move in the last step and whose
                // velocity is unchanged: the ECS already holds exactly what
                // would be written (any edit since was synced into the body
                // first). A child body is always written, since its local
                // pose depends on its parent, which may have moved.
                return;
            }
            ids.push((0, id));
        };
        if all {
            for (id, state) in &self.bodies {
                consider(*id, state);
            }
        } else {
            let mut states =
                OrderedLookup::new(&self.bodies, dense(candidates.len(), self.bodies.len()));
            for &id in &candidates {
                if let Some(state) = states.find(id) {
                    consider(id, state);
                }
            }
        }
        // A child body's local pose depends on its parent's: one below a
        // body written now is written too.
        let mut written = BTreeSet::new();
        if !self.parented.is_empty() && !ids.is_empty() {
            written = ids.iter().map(|(_, id)| *id).collect();
            for &child in &self.parented {
                if written.contains(&child)
                    || self
                        .bodies
                        .get(&child)
                        .is_none_or(|s| s.authored.body_type == BodyType::Fixed)
                {
                    continue;
                }
                if has_ancestor_in(world, child, &written) {
                    ids.push((0, child));
                }
            }
            written.extend(ids.iter().map(|(_, id)| *id));
        }
        // Parents before children so each child is converted against its
        // parent's already-updated world transform.
        for (depth, id) in &mut ids {
            let mut cursor = world.parent(*id);
            while let Some(p) = cursor {
                *depth += 1;
                if *depth > 1024 {
                    break;
                }
                cursor = world.parent(p);
            }
        }
        ids.sort_unstable();
        if ids.last().is_some_and(|(depth, _)| *depth == 0)
            && ids.len() >= PARALLEL_WRITE_BACK_MIN
            && ids.len() * 8 >= world.len()
            && self.write_back_roots(world, &ids)
        {
            return (written, Vec::new());
        }
        let mut written_children = Vec::new();
        for (_, id) in ids {
            let Some(state) = self.bodies.get_mut(&id) else {
                continue;
            };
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
            let parent = world.parent(id);
            match parent {
                Some(p) => {
                    // A zero-scale parent has no inverse: the body keeps
                    // its local pose until the parent is visible again.
                    // From the current local transforms: a parent body
                    // written just before (parents come first) counts.
                    let parent = world.live_global_transform(p).0;
                    let Some(parent_rot) = rotation_of(&parent) else {
                        continue;
                    };
                    t.translation = parent.inverse().transform_point3(translation);
                    t.rotation = (parent_rot.inverse() * rotation).normalize();
                }
                None => {
                    t.translation = translation;
                    t.rotation = rotation;
                }
            }
            // Never write a non-finite pose into the ECS (it would stick).
            if !(t.translation.is_finite() && t.rotation.is_finite()) {
                continue;
            }
            let _ = world.insert(id, t);
            let _ = world.insert(id, velocity);
            state.synced_velocity = velocity;
            state.written = true;
            match parent {
                // A root's pose is exactly what was just written.
                None => {
                    state.synced_pose = EcsPose {
                        translation: t.translation,
                        rotation: t.rotation,
                        parent: Affine3A::IDENTITY,
                    }
                }
                Some(_) => written_children.push(id),
            }
        }
        (written, written_children)
    }

    /// Writes the poses and velocities of `ids`, all root bodies, with two
    /// parallel passes over the ECS ([`World::par_write`]) instead of a few
    /// lookups per body: the write-back of a pile of thousands of awake
    /// bodies. Returns `false` when a body lacks its [`Transform`] or
    /// [`Velocity`] (the sequential path inserts them).
    fn write_back_roots(&mut self, world: &mut World, ids: &[(usize, EntityId)]) -> bool {
        #[cfg(test)]
        if self.sequential_write_back {
            return false;
        }
        let rapier_bodies = &self.world.bodies;
        let mut poses: Vec<(Vec3, Quat, Velocity)> = Vec::with_capacity(ids.len());
        let mut targets: Vec<EntityId> = Vec::with_capacity(ids.len());
        // `ids` ascends (sorted by depth, all 0, then id).
        let mut states = OrderedLookup::new(&self.bodies, dense(ids.len(), self.bodies.len()));
        for &(_, id) in ids {
            let Some(body) = states.find(id).and_then(|s| rapier_bodies.get(s.handle)) else {
                continue;
            };
            let translation = from_rp(body.translation());
            let rotation = quat_from_rp(body.rotation());
            // Never write a non-finite pose into the ECS (it would stick).
            if !(translation.is_finite() && rotation.is_finite()) {
                continue;
            }
            let velocity = Velocity {
                linear: from_rp(body.linvel()),
                angular: from_rp(body.angvel()),
            };
            poses.push((translation, rotation, velocity));
            targets.push(id);
        }
        // Only the pose is simulated: the authored local scale is kept.
        let posed = world.par_write::<Transform, _>(&mut self.pose_targets, &targets, |i, t| {
            t.translation = poses[i].0;
            t.rotation = poses[i].1;
        });
        let moved = posed
            && world.par_write::<Velocity, _>(&mut self.velocity_targets, &targets, |i, v| {
                *v = poses[i].2;
            });
        if !moved {
            return false;
        }
        // `targets` ascends like `ids`.
        let mut written = targets.iter().zip(&poses).peekable();
        visit_bodies(&mut self.bodies, &targets, |id, state| {
            while written.next_if(|(t, _)| **t < id).is_some() {}
            if let Some((_, &(translation, rotation, velocity))) =
                written.next_if(|(t, _)| **t == id)
            {
                state.synced_velocity = velocity;
                state.written = true;
                state.synced_pose = EcsPose {
                    translation,
                    rotation,
                    parent: Affine3A::IDENTITY,
                };
            }
        });
        true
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
        // A body that did not move during the last step (at rest, asleep) is
        // drawn exactly where it is: blending a pose with itself is not exact
        // in floating point and would change the drawn pose by a few bits every
        // frame (invalidating cached shadows, for one).
        if s.previous == s.current {
            return Some(s.current);
        }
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
    pub fn update_interpolation(&mut self, world: &mut World, alpha: f32) {
        // Render poses are not read by the sync: it skips these writes.
        let start = world.change_cursor();
        self.write_render_poses(world, alpha);
        self.note_own_writes(start, world.change_cursor());
    }

    /// The [`InterpolatedPose`] writes of [`Physics::update_interpolation`].
    fn write_render_poses(&self, world: &mut World, alpha: f32) {
        let mut wanted: Vec<(EntityId, InterpolatedPose)> = Vec::new();
        // A body that did not move in the last step is drawn exactly where it
        // is and needs no render pose: only moving bodies are visited.
        for id in &self.moving {
            let Some(state) = self.bodies.get(id) else {
                continue;
            };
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
            let rendered = if (t, r) == (ct, cr) {
                simulated
            } else {
                rigid(t, r) * rigid(ct, cr).inverse() * simulated
            };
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
