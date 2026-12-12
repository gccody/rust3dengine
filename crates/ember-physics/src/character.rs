//! Kinematic character controller: scripts call [`Physics::move_character`]
//! with a desired velocity and get the motion the character could actually
//! make, after sliding along walls, climbing steps and slopes, snapping to
//! the ground and riding moving platforms.
//!
//! The motion is resolved immediately against the current collision world
//! (so a script sees the result in the same hook) and written to the
//! entity's [`Transform`]; the character's own body follows at the next
//! sync like any script-moved body, which for a `KinematicPosition` body
//! means it sweeps there and pushes dynamic bodies on the way. The start
//! pose is read from the ECS, not from rapier, so several moves in one frame
//! compose correctly.

use std::collections::BTreeSet;

use ember_core::glam::{Quat, Vec3};
use ember_core::{CharacterController, Collider, EntityId, MeshCollider, Transform, World};
use rapier3d::control::{
    CharacterAutostep, CharacterCollision, CharacterLength, KinematicCharacterController,
};
use rapier3d::prelude as rp;

use crate::convert::{from_rp, pose, to_rp};
use crate::error::PhysicsError;
use crate::shapes::primitive_shape;
use crate::{Physics, body_entity_for, sanitized_rotation};

/// The `dt` handed to rapier's `move_shape`. Rapier uses it only to drag
/// the character along with kinematic bodies it bumps into during the
/// sweep, which happens inconsistently (only on steps where the sweep hits
/// something) and never for dynamic platforms. Passing zero disables that,
/// and [`Physics::move_character`] adds the motion of the platform under the
/// character itself, the same way for every platform and every step.
const NO_PLATFORM_FRICTION: f32 = 0.0;

/// Longest time step accepted by [`Physics::move_character`] (s).
pub const MAX_CHARACTER_DT: f32 = 1.0;

/// Longest motion accepted by one [`Physics::move_character`] call (m); a
/// larger `velocity * dt` is a scripting bug, not a move.
pub const MAX_CHARACTER_MOTION: f32 = 1000.0;

/// Result of one character move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CharacterMove {
    /// World-space translation actually applied.
    pub translation: Vec3,
    /// Standing on walkable ground after the move.
    pub grounded: bool,
    /// Standing on (or against) ground steeper than the controller's
    /// `min_slide_degrees`.
    pub sliding: bool,
    /// Touched a wall (a surface steeper than the climbable slope) during
    /// the move.
    pub on_wall: bool,
    /// Touched a ceiling (a surface facing down) during the move.
    pub on_ceiling: bool,
    /// Grounded after this move but not after the previous one.
    pub landed: bool,
}

/// What [`Physics::move_character_with`] returns besides the move: the part
/// of the translation that was the platform carrying the character.
pub(crate) struct MoveDetails {
    pub(crate) result: CharacterMove,
    pub(crate) carried: Vec3,
}

/// Ground contact remembered between moves (for platform riding).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CharacterState {
    pub(crate) grounded: bool,
    pub(crate) sliding: bool,
    pub(crate) on_wall: bool,
    pub(crate) on_ceiling: bool,
    /// Grounded after the last move but not after the one before.
    pub(crate) landed: bool,
    /// The non-fixed body under the character, if any.
    pub(crate) platform: Option<EntityId>,
    /// World point where the character touches the platform.
    pub(crate) contact: Vec3,
    /// Touched a wall that stopped the move (not a dynamic body it pushes).
    pub(crate) blocked: bool,
    /// The entity's local translation after the move: a different one at
    /// the next move means something else moved the character (a teleport,
    /// a respawn), and nothing remembered about its ground holds any more.
    pub(crate) local: Vec3,
    /// The surface under the character after the move (point, normal),
    /// within the ground probe's reach.
    pub(crate) ground: Option<(Vec3, Vec3)>,
    /// The normal of the last wall the move touched.
    pub(crate) wall_normal: Option<Vec3>,
}

/// What a character's last move found, for the editor's collision debug
/// view: the ground under it and the walls it touched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CharacterDebug {
    /// Standing on walkable ground.
    pub grounded: bool,
    /// On ground steeper than the slide angle.
    pub sliding: bool,
    /// Touched a wall.
    pub on_wall: bool,
    /// Touched a ceiling.
    pub on_ceiling: bool,
    /// The surface under the character (point, normal), walkable or not.
    pub ground: Option<(Vec3, Vec3)>,
    /// The normal of the last wall the move touched.
    pub wall_normal: Option<Vec3>,
}

/// Checks a controller's settings and converts them to rapier's.
fn controller(c: &CharacterController) -> Result<KinematicCharacterController, PhysicsError> {
    let finite = c.up.is_finite()
        && c.offset.is_finite()
        && c.max_slope_degrees.is_finite()
        && c.min_slide_degrees.is_finite()
        && c.step_height.is_finite()
        && c.step_min_width.is_finite()
        && c.snap_to_ground.is_finite()
        && c.mass.is_finite();
    if !finite {
        return Err(PhysicsError::NonFinite("character controller settings"));
    }
    let up = c.up.normalize_or_zero();
    if up == Vec3::ZERO {
        return Err(PhysicsError::InvalidArgument(
            "the character controller's up vector must not be zero".into(),
        ));
    }
    let degrees = |d: f32| d.clamp(0.0, 90.0).to_radians();
    Ok(KinematicCharacterController {
        up: to_rp(up),
        offset: CharacterLength::Absolute(c.offset.max(1e-4)),
        slide: c.slide,
        autostep: (c.step_height > 0.0).then(|| CharacterAutostep {
            max_height: CharacterLength::Absolute(c.step_height),
            min_width: CharacterLength::Absolute(c.step_min_width.max(0.0)),
            include_dynamic_bodies: c.step_on_dynamic,
        }),
        max_slope_climb_angle: degrees(c.max_slope_degrees),
        min_slope_slide_angle: degrees(c.min_slide_degrees),
        snap_to_ground: (c.snap_to_ground > 0.0)
            .then_some(CharacterLength::Absolute(c.snap_to_ground)),
        ..KinematicCharacterController::default()
    })
}

/// Is ground with this normal steeper than `max_slope_degrees` (but not a
/// vertical wall, which the controller handles as a wall)?
fn too_steep(normal: Vec3, up: Vec3, max_slope_degrees: f32) -> bool {
    let slope = normal.angle_between(up).to_degrees();
    slope > max_slope_degrees.clamp(0.0, 90.0) + 0.5 && slope < 89.0
}

/// Outcome of [`resolve_move`].
struct Resolved {
    translation: Vec3,
    grounded: bool,
}

/// Contact normals within this cosine of horizontal (about 1.1 degrees) are
/// vertical walls for a falling character (see [`resolve_move`]).
const WALL_NORMAL_UP: f32 = 0.02;

/// Resolves one character move in up to three sweeps.
///
/// 1. **Walk**: the motion along the ground, with rapier's sliding, step
///    climbing and ground snapping. Resolving a diagonal motion (walking
///    while gravity pulls down) in a single sweep lets the first contact with
///    the floor eat part of the walking motion every step, so the components
///    are swept separately.
/// 2. **Fall**: the motion along `up`, without sliding. Height gained by
///    climbing a step or slope in the walk pays for the fall, and the fall
///    stops at the first contact: sliding it would drag a character resting
///    on a step's edge back down, where it could never finish the climb.
///    Only a vertical wall the character already touches does not stop it
///    (the sweep reports those as hits at distance zero): the fall is then
///    swept again sliding along the walls, and kept if it went straight down.
///
/// Hits of the walk go to `collisions` (they push dynamic bodies); hits of
/// the fall and slide go to `contacts` only: standing on a body is its
/// weight, applied separately, not a push.
///
/// 3. **Slide**: when the fall is blocked by ground steeper than
///    `min_slide_degrees` (judged by a ray from the character's centre, so a
///    step edge under the character's rim does not count), the rest of the
///    fall slides down that slope.
#[allow(clippy::too_many_arguments)]
fn resolve_move(
    kcc: &KinematicCharacterController,
    queries: &rp::QueryPipeline<'_>,
    shape: &rp::SharedShape,
    start: rp::Pose,
    lateral: Vec3,
    vertical: Vec3,
    min_slide_degrees: f32,
    skin: f32,
    collisions: &mut Vec<CharacterCollision>,
    contacts: &mut Vec<CharacterCollision>,
) -> Resolved {
    let up = from_rp(kcc.up);
    let walk = kcc.move_shape(
        NO_PLATFORM_FRICTION,
        queries,
        &**shape,
        &start,
        to_rp(lateral),
        |c| collisions.push(c),
    );
    let mut translation = from_rp(walk.translation);
    let mut grounded = walk.grounded;
    let climbed = translation.dot(up).max(0.0);
    let fall = vertical.dot(up);
    let vertical = if fall < 0.0 {
        up * (fall + climbed).min(0.0)
    } else {
        vertical
    };
    if vertical == Vec3::ZERO {
        return Resolved {
            translation,
            grounded,
        };
    }
    let mut at = start;
    at.translation += to_rp(translation);
    let falling = KinematicCharacterController {
        autostep: None,
        snap_to_ground: None,
        slide: false,
        ..*kcc
    };
    let first_contact = contacts.len();
    let mut drop = falling.move_shape(
        NO_PLATFORM_FRICTION,
        queries,
        &**shape,
        &at,
        to_rp(vertical),
        |c| contacts.push(c),
    );
    // The sweep reports walls the shape already touches (within its skin) as
    // hits at distance zero, even for motion along them, and without sliding
    // a fall stops at the first one: a character that jumped against a wall
    // (or into the corner of two) hung there. When a vertical wall stopped
    // it, the fall is swept again sliding along the walls, and kept only if
    // it went (nearly) straight down: sliding off a step's edge it rests on
    // is still not allowed.
    let blocked_by_wall = contacts[first_contact..]
        .last()
        .is_some_and(|c| from_rp(c.hit.normal1).dot(up).abs() < WALL_NORMAL_UP);
    if blocked_by_wall && from_rp(drop.translation).dot(up) > vertical.dot(up) * 0.5 {
        let mut along_walls = Vec::new();
        let slid = KinematicCharacterController {
            slide: true,
            ..falling
        }
        .move_shape(
            NO_PLATFORM_FRICTION,
            queries,
            &**shape,
            &at,
            to_rp(vertical),
            |c| along_walls.push(c),
        );
        let moved = from_rp(slid.translation);
        let sideways = moved - up * moved.dot(up);
        if sideways.length() <= skin * 2.0 {
            contacts.truncate(first_contact);
            contacts.extend(along_walls);
            drop = slid;
        }
    }
    let dropped = from_rp(drop.translation);
    translation += dropped;
    grounded = drop.grounded;
    let blocked = vertical - up * dropped.dot(up);
    if blocked.dot(up) >= -1e-6 {
        return Resolved {
            translation,
            grounded,
        };
    }
    // The fall was blocked: is the ground under the centre too steep?
    at.translation += drop.translation;
    // On a slope the ground under the centre is further away than the feet
    // (by 1/cos(slope) for the rounded bottom): reach a full height down.
    let reach = shape.compute_local_aabb().extents().dot(kcc.up.abs()) + skin + 0.1;
    let ray = rp::Ray::new(at.translation, -kcc.up);
    let Some((_, hit)) = queries.cast_ray_and_get_normal(&ray, reach, true) else {
        return Resolved {
            translation,
            grounded,
        };
    };
    let normal = from_rp(hit.normal);
    let slope = normal.angle_between(up).to_degrees();
    if !(slope > min_slide_degrees.clamp(0.0, 90.0) && slope < 89.0) {
        return Resolved {
            translation,
            grounded,
        };
    }
    let along = blocked - normal * blocked.dot(normal);
    let slide = kcc.move_shape(
        NO_PLATFORM_FRICTION,
        queries,
        &**shape,
        &at,
        to_rp(along),
        |c| contacts.push(c),
    );
    translation += from_rp(slide.translation);
    Resolved {
        translation,
        grounded: slide.grounded,
    }
}

impl Physics {
    /// Moves a character by `velocity * dt` (plus the motion of the platform
    /// it stands on), sliding along obstacles. Updates the entity's
    /// [`Transform`] and returns the motion actually made.
    ///
    /// The entity needs a [`CharacterController`] and a primitive
    /// [`Collider`] (its shape is swept). Its own body and colliders are
    /// ignored by the sweep; sensors are ignored and the collider's layer
    /// mask applies.
    pub fn move_character(
        &mut self,
        world: &mut World,
        id: EntityId,
        velocity: Vec3,
        dt: f32,
    ) -> Result<CharacterMove, PhysicsError> {
        self.move_character_with(world, id, velocity, dt, true)
            .map(|d| d.result)
    }

    /// [`Physics::move_character`] with ground snapping switchable (a jump
    /// must not be snapped back to the ground it leaves).
    pub(crate) fn move_character_with(
        &mut self,
        world: &mut World,
        id: EntityId,
        velocity: Vec3,
        dt: f32,
        snap: bool,
    ) -> Result<MoveDetails, PhysicsError> {
        if !velocity.is_finite() {
            return Err(PhysicsError::NonFinite("character velocity"));
        }
        if !(dt.is_finite() && dt > 0.0 && dt <= MAX_CHARACTER_DT) {
            return Err(PhysicsError::InvalidArgument(format!(
                "character dt must be in (0, {MAX_CHARACTER_DT}], got {dt}"
            )));
        }
        let motion = (velocity * dt).length();
        if motion.is_nan() || motion > MAX_CHARACTER_MOTION {
            return Err(PhysicsError::InvalidArgument(format!(
                "a character moves at most {MAX_CHARACTER_MOTION} m per call, asked for {motion} m"
            )));
        }
        if !world.contains(id) {
            return Err(PhysicsError::NoSuchEntity(id));
        }
        let settings = world
            .get::<CharacterController>(id)
            .map(|c| *c)
            .ok_or(PhysicsError::MissingComponent(id, "character_controller"))?;
        if !world.is_active(id) {
            // Inactive entities take no part in the simulation.
            return Ok(MoveDetails {
                result: CharacterMove {
                    translation: Vec3::ZERO,
                    grounded: false,
                    sliding: false,
                    on_wall: false,
                    on_ceiling: false,
                    landed: false,
                },
                carried: Vec3::ZERO,
            });
        }
        let collider = world
            .get::<Collider>(id)
            .map(|c| *c)
            .ok_or(PhysicsError::MissingComponent(id, "collider"))?;
        if world.has::<MeshCollider>(id) {
            return Err(PhysicsError::InvalidArgument(
                "a character needs a primitive collider, not a mesh collider".into(),
            ));
        }
        let mut kcc = controller(&settings)?;
        if !snap {
            kcc.snap_to_ground = None;
        }
        let global = world.compute_global_transform(id).0;
        let (scale, rotation, translation) = global.to_scale_rotation_translation();
        if !(scale.is_finite() && translation.is_finite()) {
            return Err(PhysicsError::NonFinite("character transform"));
        }
        if scale.abs().min_element() < 1e-6 {
            return Err(PhysicsError::InvalidArgument(format!(
                "entity {id} has a zero scale, so its character collider has no size"
            )));
        }
        let rotation = rotation.normalize();
        let shape = primitive_shape(&collider.shape, scale);
        let shape_rotation = (rotation * sanitized_rotation(collider.rotation)).normalize();
        let offset = if collider.offset.is_finite() {
            collider.offset
        } else {
            Vec3::ZERO
        };
        let start = translation + rotation * (offset * scale);

        // Ride the platform: the motion of the ground point.
        let desired = velocity * dt;
        let known = self.ground_state(world, id);
        let previous = known.unwrap_or_default();
        let carry = if settings.ride_platforms
            && previous.grounded
            && let Some(platform) = previous.platform
            && let Some(d) = self.platform_displacement(platform, previous.contact, dt)
        {
            self.bodies.get(&platform).map(|b| (b.handle, d))
        } else {
            None
        };

        let own_body = body_entity_for(world, id).and_then(|b| self.bodies.get(&b));
        let own_body_handle = own_body.map(|s| s.handle);
        let own_collider = self.colliders.get(&id).and_then(|c| c.handle);
        let mut filter =
            rp::QueryFilter::default()
                .exclude_sensors()
                .groups(rp::InteractionGroups::new(
                    rp::Group::from(collider.layers),
                    rp::Group::from(collider.mask),
                    rp::InteractionTestMode::And,
                ));
        if let Some(h) = own_body_handle {
            filter = filter.exclude_rigid_body(h);
        }
        if let Some(h) = own_collider {
            filter = filter.exclude_collider(h);
        }
        let up = from_rp(kcc.up);
        let vertical = up * desired.dot(up);
        let lateral = desired - vertical;
        let mut collisions: Vec<CharacterCollision> = Vec::new();
        let mut contacts: Vec<CharacterCollision> = Vec::new();
        let mut start_pose = pose(start, shape_rotation);
        // Carried by the platform: the platform itself cannot block this
        // motion (the character rests inside its skin gap on it, which made
        // sweeps along it stick now and then), but walls still can.
        let mut carried = Vec3::ZERO;
        if let Some((platform, d)) = carry {
            let not_platform =
                move |_: rp::ColliderHandle, c: &rp::Collider| c.parent() != Some(platform);
            let queries = self
                .world
                .query_pipeline_with_filter(filter.predicate(&not_platform));
            let ride = KinematicCharacterController {
                autostep: None,
                snap_to_ground: None,
                ..kcc
            }
            .move_shape(
                NO_PLATFORM_FRICTION,
                &queries,
                &*shape,
                &start_pose,
                to_rp(d),
                |c| collisions.push(c),
            );
            carried = from_rp(ride.translation);
            start_pose.translation += ride.translation;
        }
        let mut movement = {
            let queries = self.world.query_pipeline_with_filter(filter);
            resolve_move(
                &kcc,
                &queries,
                &shape,
                start_pose,
                lateral,
                vertical,
                settings.min_slide_degrees,
                settings.offset.max(1e-4),
                &mut collisions,
                &mut contacts,
            )
        };
        movement.translation += carried;
        if movement.grounded {
            // rapier also reports "grounded" while resting against ground
            // steeper than the climbable slope (where it slides). That is
            // not ground: a jump from it would climb any slope one hop at a
            // time. The surface the shape rests on decides; when that is
            // steep (or there is none within the skin, as when pressed
            // against a slope by the rim), ground right under the centre (a
            // step's top, with the step's edge under the capsule's rim)
            // still counts.
            let at = start_pose.translation + to_rp(movement.translation - carried);
            let skin = settings.offset.max(1e-4);
            let rests_on = self
                .cast_shared_shape(
                    &shape,
                    &rp::Pose::from_parts(at, start_pose.rotation),
                    -up,
                    skin * 2.0 + 0.05,
                    filter,
                )
                .map(|hit| hit.normal);
            let walkable = rests_on.is_some_and(|n| !too_steep(n, up, settings.max_slope_degrees));
            if !walkable {
                // Just below the shape's bottom.
                let reach =
                    0.5 * shape.compute_local_aabb().extents().dot(kcc.up.abs()) + skin + 0.1;
                let ray = rp::Ray::new(at, -kcc.up);
                let ground_under_centre = self
                    .world
                    .query_pipeline_with_filter(filter)
                    .cast_ray_and_get_normal(&ray, reach, true)
                    .is_some_and(|(_, hit)| {
                        !too_steep(from_rp(hit.normal), up, settings.max_slope_degrees)
                    });
                if !ground_under_centre {
                    movement.grounded = false;
                }
            }
        }
        if settings.push_dynamic && !collisions.is_empty() && settings.mass > 0.0 {
            let rp::PhysicsWorld {
                broad_phase,
                narrow_phase,
                bodies,
                colliders,
                ..
            } = &mut self.world;
            let mut queries = broad_phase.as_query_pipeline_mut(
                narrow_phase.query_dispatcher(),
                bodies,
                colliders,
                filter,
            );
            kcc.solve_character_collision_impulses(
                dt,
                &mut queries,
                &*shape,
                settings.mass,
                &collisions,
            );
        }
        let moved = if movement.translation.is_finite() {
            movement.translation
        } else {
            Vec3::ZERO
        };

        // Write the new pose into the ECS (in parent space).
        if moved != Vec3::ZERO {
            let parent = world
                .parent(id)
                .map(|p| world.compute_global_transform(p).0);
            let local_delta = match parent {
                Some(p) if p.matrix3.determinant().abs() > 1e-12 => {
                    p.inverse().transform_vector3(moved)
                }
                Some(_) => Vec3::ZERO,
                None => moved,
            };
            if let Some(mut t) = world.get_mut::<Transform>(id) {
                t.translation += local_delta;
            } else {
                let _ = world.insert(id, Transform::from_translation(translation + moved));
            }
        }

        // Probe the ground under the character: the slope it stands on and
        // the moving platform (if any) to ride with on the next move.
        let end = start + moved;
        let mut state = CharacterState {
            grounded: movement.grounded,
            sliding: false,
            on_wall: false,
            on_ceiling: false,
            // A first move (or the first after a teleport) that finds the
            // ground did not land: the character was standing there.
            landed: movement.grounded && known.is_some() && !previous.grounded,
            platform: None,
            contact: end,
            blocked: false,
            local: world
                .get::<Transform>(id)
                .map_or(Vec3::ZERO, |t| t.translation),
            ground: None,
            wall_normal: None,
        };
        // What the move touched, for collision events (see
        // `character_touch`): the sweeps' hits and the ground underneath.
        let mut touched: BTreeSet<EntityId> = collisions
            .iter()
            .chain(&contacts)
            .filter_map(|c| self.collider_entities.get(&c.handle).copied())
            .collect();
        let probe = settings.offset.max(1e-4) * 2.0 + settings.snap_to_ground.max(0.0) + 0.05;
        if let Some(hit) =
            self.cast_shared_shape(&shape, &pose(end, shape_rotation), -up, probe, filter)
        {
            state.ground = Some((hit.point, hit.normal));
            let slope = hit.normal.angle_between(up).to_degrees();
            state.sliding = slope > settings.min_slide_degrees.clamp(0.0, 90.0) && slope < 89.0;
            if movement.grounded {
                touched.insert(hit.entity);
            }
            if movement.grounded
                && self
                    .bodies
                    .get(&hit.body)
                    .is_some_and(|b| b.authored.body_type != ember_core::BodyType::Fixed)
            {
                state.platform = Some(hit.body);
                state.contact = hit.point;
            }
        }
        // Contacts of the move: walls and ceilings.
        let wall_cos = settings
            .max_slope_degrees
            .clamp(0.0, 90.0)
            .to_radians()
            .cos();
        let pushes = settings.push_dynamic && settings.mass > 0.0;
        for c in collisions.iter().chain(&contacts) {
            let along_up = from_rp(c.hit.normal1).normalize_or_zero().dot(up);
            if along_up < -0.7 {
                state.on_ceiling = true;
            } else if along_up < wall_cos - 1e-3 {
                state.on_wall = true;
                state.wall_normal = Some(from_rp(c.hit.normal1).normalize_or_zero());
                let pushed = pushes
                    && self
                        .world
                        .colliders
                        .get(c.handle)
                        .and_then(|col| col.parent())
                        .and_then(|b| self.world.bodies.get(b))
                        .is_some_and(|b| b.is_dynamic());
                state.blocked |= !pushed;
            }
        }
        self.record_character_touches(id, &touched);

        // The character's weight rests on a dynamic body it stands on.
        if settings.push_dynamic
            && settings.mass > 0.0
            && let Some(platform) = state.platform
            && self
                .bodies
                .get(&platform)
                .is_some_and(|b| b.authored.body_type == ember_core::BodyType::Dynamic)
        {
            let weight = -up * settings.mass * self.gravity().length() * dt;
            if weight.is_finite() {
                self.apply_impulse_at_point(platform, weight, state.contact);
            }
        }

        self.characters.insert(id, state);
        Ok(MoveDetails {
            result: CharacterMove {
                translation: moved,
                grounded: state.grounded,
                sliding: state.sliding,
                on_wall: state.on_wall,
                on_ceiling: state.on_ceiling,
                landed: state.landed,
            },
            carried: if moved == Vec3::ZERO {
                Vec3::ZERO
            } else {
                carried
            },
        })
    }

    /// The ground state remembered from the character's last move, unless it
    /// never moved as a character or was moved by something else since (its
    /// local translation changed: a teleport, a respawn).
    pub(crate) fn ground_state(&self, world: &World, id: EntityId) -> Option<CharacterState> {
        let state = self.characters.get(&id)?;
        let local = world.get::<Transform>(id)?.translation;
        (local.distance_squared(state.local) <= 1e-10).then_some(*state)
    }

    /// How far the point `point` of a platform moves in `dt` at its current
    /// linear and angular velocity — the exact rigid motion (rotation about
    /// the centre of mass), so a character riding a turntable stays at its
    /// radius instead of drifting outwards along the tangent.
    pub(crate) fn platform_displacement(
        &self,
        platform: EntityId,
        point: Vec3,
        dt: f32,
    ) -> Option<Vec3> {
        let state = self.bodies.get(&platform)?;
        let body = self.world.bodies.get(state.handle)?;
        let v = from_rp(body.linvel());
        let w = from_rp(body.angvel());
        let com = from_rp(body.center_of_mass());
        let turn = Quat::from_scaled_axis(w * dt);
        let moved = com + v * dt + turn * (point - com);
        let d = moved - point;
        d.is_finite().then_some(d)
    }

    /// Did the character touch a wall during its last move?
    pub fn character_on_wall(&self, id: EntityId) -> bool {
        self.characters.get(&id).is_some_and(|s| s.on_wall)
    }

    /// Did the character's last move land it (grounded after it, airborne
    /// before)?
    pub fn character_landed(&self, id: EntityId) -> bool {
        self.characters.get(&id).is_some_and(|s| s.landed)
    }

    /// Did the character touch a ceiling during its last move?
    pub fn character_on_ceiling(&self, id: EntityId) -> bool {
        self.characters.get(&id).is_some_and(|s| s.on_ceiling)
    }

    /// Was the character standing on the ground after its last move?
    /// `false` for entities that never moved as a character.
    pub fn is_grounded(&self, id: EntityId) -> bool {
        self.characters.get(&id).is_some_and(|s| s.grounded)
    }

    /// What the character's last move found (ground, walls), for debug
    /// drawing; `None` for entities that never moved as a character.
    pub fn character_debug(&self, id: EntityId) -> Option<CharacterDebug> {
        self.characters.get(&id).map(|s| CharacterDebug {
            grounded: s.grounded,
            sliding: s.sliding,
            on_wall: s.on_wall,
            on_ceiling: s.on_ceiling,
            ground: s.ground,
            wall_normal: s.wall_normal,
        })
    }

    /// The body the character stood on after its last move, if it is a
    /// moving (non-fixed) body.
    pub fn character_platform(&self, id: EntityId) -> Option<EntityId> {
        self.characters.get(&id).and_then(|s| s.platform)
    }
}
