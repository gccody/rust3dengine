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

use ember_core::glam::{Quat, Vec3};
use ember_core::{CharacterController, Collider, EntityId, MeshCollider, Transform, World};
use rapier3d::control::{
    CharacterAutostep, CharacterCollision, CharacterLength, KinematicCharacterController,
};
use rapier3d::prelude as rp;

use crate::convert::{from_rp, pose, to_rp};
use crate::error::PhysicsError;
use crate::queries::QueryOptions;
use crate::shapes::primitive_shape;
use crate::{Physics, body_entity_for};

/// The `dt` handed to rapier's `move_shape`. Rapier uses it only to drag
/// the character along with kinematic bodies it bumps into during the
/// sweep, which happens inconsistently (only on steps where the sweep hits
/// something) and never for dynamic platforms. Passing zero disables that,
/// and [`Physics::move_character`] adds the motion of the platform under the
/// character itself, the same way for every platform and every step.
const NO_PLATFORM_FRICTION: f32 = 0.0;

/// Longest time step accepted by [`Physics::move_character`] (s).
pub const MAX_CHARACTER_DT: f32 = 1.0;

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
}

/// Ground contact remembered between moves (for platform riding).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CharacterState {
    pub(crate) grounded: bool,
    pub(crate) sliding: bool,
    /// The non-fixed body under the character, if any.
    pub(crate) platform: Option<EntityId>,
    /// World point where the character touches the platform.
    pub(crate) contact: Vec3,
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

/// Outcome of [`resolve_move`].
struct Resolved {
    translation: Vec3,
    grounded: bool,
}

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
    let drop = falling.move_shape(
        NO_PLATFORM_FRICTION,
        queries,
        &**shape,
        &at,
        to_rp(vertical),
        |c| collisions.push(c),
    );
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
        |c| collisions.push(c),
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
        if !velocity.is_finite() {
            return Err(PhysicsError::NonFinite("character velocity"));
        }
        if !(dt.is_finite() && dt > 0.0 && dt <= MAX_CHARACTER_DT) {
            return Err(PhysicsError::InvalidArgument(format!(
                "character dt must be in (0, {MAX_CHARACTER_DT}], got {dt}"
            )));
        }
        if !world.contains(id) {
            return Err(PhysicsError::NoSuchEntity(id));
        }
        let settings = world
            .get::<CharacterController>(id)
            .map(|c| *c)
            .ok_or(PhysicsError::MissingComponent(id, "character_controller"))?;
        let collider = world
            .get::<Collider>(id)
            .map(|c| *c)
            .ok_or(PhysicsError::MissingComponent(id, "collider"))?;
        if world.has::<MeshCollider>(id) {
            return Err(PhysicsError::InvalidArgument(
                "a character needs a primitive collider, not a mesh collider".into(),
            ));
        }
        let kcc = controller(&settings)?;
        let global = world.compute_global_transform(id).0;
        let (scale, rotation, translation) = global.to_scale_rotation_translation();
        if !(scale.is_finite() && translation.is_finite() && rotation.is_finite()) {
            return Err(PhysicsError::NonFinite("character transform"));
        }
        let rotation = rotation.normalize();
        let shape = primitive_shape(&collider.shape, scale);
        let shape_rotation = (rotation * collider.rotation.normalize()).normalize();
        let offset = rotation * (collider.offset * scale);
        let start = translation + offset;

        // Ride the platform: add the motion of the ground point.
        let mut desired = velocity * dt;
        let previous = self.characters.get(&id).copied().unwrap_or_default();
        if settings.ride_platforms
            && previous.grounded
            && let Some(platform) = previous.platform
            && let Some(v) = self.velocity_at_point(platform, previous.contact)
            && v.is_finite()
        {
            desired += v * dt;
        }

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
        let start_pose = pose(start, shape_rotation);
        let movement = {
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
            )
        };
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
            platform: None,
            contact: end,
        };
        let probe = settings.offset.max(1e-4) * 2.0 + settings.snap_to_ground.max(0.0) + 0.05;
        let options = QueryOptions {
            mask: collider.mask,
            exclude: Some(id),
            include_sensors: false,
        };
        if let Some(hit) = self.cast_query_shape(
            &shape,
            end,
            shape_rotation,
            -up,
            probe,
            &options,
            own_body_handle,
        ) {
            let slope = hit.normal.angle_between(up).to_degrees();
            state.sliding = slope > settings.min_slide_degrees.clamp(0.0, 90.0) && slope < 89.0;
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
        self.characters.insert(id, state);
        Ok(CharacterMove {
            translation: moved,
            grounded: state.grounded,
            sliding: state.sliding,
        })
    }

    /// Was the character standing on the ground after its last move?
    /// `false` for entities that never moved as a character.
    pub fn is_grounded(&self, id: EntityId) -> bool {
        self.characters.get(&id).is_some_and(|s| s.grounded)
    }

    /// The body the character stood on after its last move, if it is a
    /// moving (non-fixed) body.
    pub fn character_platform(&self, id: EntityId) -> Option<EntityId> {
        self.characters.get(&id).and_then(|s| s.platform)
    }

    /// Sweeps an already built shape (used for the ground probe, which must
    /// also skip the character's own body when its collider sits on a
    /// child entity).
    #[allow(clippy::too_many_arguments)]
    fn cast_query_shape(
        &self,
        shape: &rp::SharedShape,
        origin: Vec3,
        rotation: Quat,
        direction: Vec3,
        max_distance: f32,
        options: &QueryOptions,
        exclude_body: Option<rp::RigidBodyHandle>,
    ) -> Option<crate::RayHit> {
        let mask = options.mask;
        let layer_test = move |_: rp::ColliderHandle, c: &rp::Collider| {
            c.collision_groups().memberships.bits() & mask != 0
        };
        let mut filter = rp::QueryFilter::default()
            .exclude_sensors()
            .predicate(&layer_test);
        if let Some(h) = exclude_body {
            filter = filter.exclude_rigid_body(h);
        }
        if let Some(h) = options
            .exclude
            .and_then(|e| self.colliders.get(&e))
            .and_then(|c| c.handle)
        {
            filter = filter.exclude_collider(h);
        }
        let cast = rapier3d::parry::query::ShapeCastOptions {
            max_time_of_impact: max_distance,
            target_distance: 0.0,
            stop_at_penetration: true,
            compute_impact_geometry_on_penetration: true,
        };
        let (handle, hit) = self.world.cast_shape(
            &pose(origin, rotation),
            to_rp(direction),
            &**shape,
            cast,
            filter,
        )?;
        let entity = *self.collider_entities.get(&handle)?;
        let body = self
            .colliders
            .get(&entity)
            .and_then(|c| c.body)
            .unwrap_or(entity);
        Some(crate::RayHit {
            entity,
            body,
            point: from_rp(hit.witness1),
            normal: from_rp(hit.normal1),
            distance: hit.time_of_impact,
        })
    }
}
