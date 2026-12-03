//! Character motor: the game-feel layer on top of the kinematic character
//! controller.
//!
//! [`Physics::move_character`] resolves one motion against the level; a
//! playable character needs more, and every game used to write it in script
//! (and got it subtly wrong): gravity that accumulates while airborne and
//! resets on landing, a jump that is not eaten by ground snapping, a jump
//! pressed a moment before landing or a moment after running off a ledge
//! that still happens (jump buffering and coyote time), acceleration
//! instead of instant speed changes, limited air control, a terminal fall
//! speed, and keeping the momentum of a moving platform the character jumps
//! off. [`Physics::walk_character`] does all of that from one wished
//! horizontal velocity per step, with the tuning in the
//! [`CharacterController`] component, so the same few lines of script make a
//! character that walks up steps (`step_height`, 0.3 m by default) and
//! slopes (`max_slope_degrees`, 45° by default), jumps reliably and rides
//! platforms.
//!
//! The motor's state (velocities, timers, the pending jump) lives here, per
//! entity, next to the controller's ground contact; it is runtime state, not
//! scene data, and is dropped with the entity.

use ember_core::glam::Vec3;
use ember_core::{CharacterController, EntityId, World};

use crate::Physics;
use crate::character::{CharacterMove, MAX_CHARACTER_DT};
use crate::error::PhysicsError;

/// Longest accepted jump height (m).
pub const MAX_JUMP_HEIGHT: f32 = 1000.0;

/// Largest accepted motor acceleration or speed setting.
const MAX_MOTOR_SETTING: f32 = 1.0e5;

/// Motor state remembered between [`Physics::walk_character`] calls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MotorState {
    /// The character's own horizontal velocity (without platform motion).
    horizontal: Vec3,
    /// Speed along the up axis (positive: rising).
    vertical: f32,
    /// Horizontal velocity inherited from a platform the character left;
    /// kept until it lands.
    momentum: Vec3,
    /// Seconds since the character was last grounded.
    airborne_for: f32,
    /// Seconds since an unconsumed jump request was made.
    jump_request: Option<f32>,
    /// Rising from a jump (ground snapping is off until it lands).
    jumping: bool,
    /// The last walk started a jump.
    jumped: bool,
}

impl Default for MotorState {
    fn default() -> Self {
        Self {
            horizontal: Vec3::ZERO,
            vertical: 0.0,
            momentum: Vec3::ZERO,
            airborne_for: f32::INFINITY,
            jump_request: None,
            jumping: false,
            jumped: false,
        }
    }
}

/// Checks the motor fields of a controller.
fn validate(c: &CharacterController) -> Result<(), PhysicsError> {
    let fields = [
        ("gravity_scale", c.gravity_scale),
        ("jump_height", c.jump_height),
        ("coyote_time", c.coyote_time),
        ("jump_buffer", c.jump_buffer),
        ("acceleration", c.acceleration),
        ("air_acceleration", c.air_acceleration),
        ("max_fall_speed", c.max_fall_speed),
    ];
    for (name, v) in fields {
        if !v.is_finite() {
            return Err(PhysicsError::NonFinite("character controller settings"));
        }
        if name != "gravity_scale" && v < 0.0 {
            return Err(PhysicsError::InvalidArgument(format!(
                "the character controller's {name} must not be negative, got {v}"
            )));
        }
        if v.abs() > MAX_MOTOR_SETTING {
            return Err(PhysicsError::InvalidArgument(format!(
                "the character controller's {name} is out of range: {v}"
            )));
        }
    }
    if c.jump_height > MAX_JUMP_HEIGHT {
        return Err(PhysicsError::InvalidArgument(format!(
            "a jump is at most {MAX_JUMP_HEIGHT} m high, got {}",
            c.jump_height
        )));
    }
    Ok(())
}

/// Moves `current` towards `target` by at most `max_delta` (instantly when
/// `max_delta` is not positive-finite, i.e. an acceleration of zero).
fn approach(current: Vec3, target: Vec3, max_delta: f32) -> Vec3 {
    if !(max_delta > 0.0 && max_delta.is_finite()) {
        return target;
    }
    let d = target - current;
    let len = d.length();
    if len <= max_delta || len == 0.0 {
        target
    } else {
        current + d * (max_delta / len)
    }
}

impl Physics {
    /// Walks a character for one step: `wish` is the horizontal velocity the
    /// player asks for (its component along the controller's `up` is
    /// ignored). The motor accelerates towards it (`acceleration` on the
    /// ground, `air_acceleration` in the air), applies gravity
    /// (`gravity_scale` × the scene gravity along `up`, capped at
    /// `max_fall_speed`), starts a requested jump (see
    /// [`Physics::jump_character`]) and moves the character with
    /// [`Physics::move_character`] semantics: walls, steps, slopes, ground
    /// snapping and moving platforms.
    ///
    /// Call it once per fixed step (`on_fixed_update`). Errors like
    /// [`Physics::move_character`], plus invalid motor settings.
    pub fn walk_character(
        &mut self,
        world: &mut World,
        id: EntityId,
        wish: Vec3,
        dt: f32,
    ) -> Result<CharacterMove, PhysicsError> {
        if !wish.is_finite() {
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
        validate(&settings)?;
        let up = settings.up.normalize_or_zero();
        if !up.is_finite() || up == Vec3::ZERO {
            return Err(PhysicsError::InvalidArgument(
                "the character controller's up vector must not be zero".into(),
            ));
        }

        if !world.is_active(id) {
            // Inactive entities take no part in the simulation.
            return Ok(CharacterMove {
                translation: Vec3::ZERO,
                grounded: false,
                sliding: false,
                on_wall: false,
                on_ceiling: false,
                landed: false,
            });
        }
        let mut m = self.motors.get(&id).copied().unwrap_or_default();
        let ground = match self.ground_state(world, id) {
            Some(g) => g,
            None => {
                // First walk, or the character was moved by something else
                // (a teleport, a respawn): its speeds and ground timers
                // belong to where it was. Only a pending jump request is
                // kept (it still needs ground to start).
                m = MotorState {
                    jump_request: m.jump_request,
                    ..MotorState::default()
                };
                Default::default()
            }
        };
        let grounded = ground.grounded;
        m.jumped = false;

        // Timers.
        if grounded {
            m.airborne_for = 0.0;
        } else {
            m.airborne_for += dt;
        }

        // Horizontal: accelerate towards the wished velocity.
        let wish = wish - up * wish.dot(up);
        let accel = if grounded {
            settings.acceleration
        } else {
            settings.air_acceleration
        };
        m.horizontal = approach(m.horizontal, wish, accel * dt);

        // Vertical: gravity, landing and jumps.
        let gravity = self.gravity().dot(up) * settings.gravity_scale;
        if grounded && m.vertical <= 0.0 {
            m.vertical = 0.0;
            m.jumping = false;
            m.momentum = Vec3::ZERO;
        }
        // The platform's velocity at the feet, kept if the character leaves
        // it this step.
        let platform_velocity = match ground.platform {
            Some(p) if grounded && settings.ride_platforms => self
                .platform_displacement(p, ground.contact, dt)
                .map_or(Vec3::ZERO, |d| d / dt),
            _ => Vec3::ZERO,
        };
        let may_jump = !m.jumping && (grounded || m.airborne_for <= settings.coyote_time);
        if m.jump_request.is_some() && may_jump {
            let pull = (-gravity).max(0.0);
            // v = sqrt(2 g h); without gravity a jump still rises at the
            // speed that would reach the height in one second.
            let speed = if pull > 0.0 {
                (2.0 * pull * settings.jump_height).sqrt()
            } else {
                settings.jump_height
            };
            m.vertical = speed + platform_velocity.dot(up).max(0.0);
            m.jumping = true;
            m.jumped = true;
            m.jump_request = None;
            // Coyote time is spent by this jump.
            m.airborne_for = f32::INFINITY;
        } else {
            m.vertical += gravity * dt;
        }
        m.vertical = m.vertical.max(-settings.max_fall_speed);

        let velocity = m.horizontal + m.momentum + up * m.vertical;
        let details = self.move_character_with(world, id, velocity, dt, !m.jumping)?;
        let result = details.result;

        // Learn from what actually happened.
        if result.on_ceiling && m.vertical > 0.0 {
            m.vertical = 0.0;
        }
        if result.grounded && m.vertical <= 0.0 {
            m.vertical = 0.0;
            m.jumping = false;
            m.momentum = Vec3::ZERO;
        } else if grounded && !result.grounded {
            // Left the ground (walked off, jumped or launched): keep the
            // platform's horizontal motion too.
            m.momentum += platform_velocity - up * platform_velocity.dot(up);
        }
        let own = result.translation - details.carried;
        let blocked = self.characters.get(&id).is_some_and(|s| s.blocked);
        if blocked && own.dot(up) < 1e-3 {
            // Do not store speed against a wall: the motion that was blocked
            // is gone (otherwise sliding off the wall's end would shoot the
            // character forward). A step's riser also counts as a wall
            // touch, but climbing it (rising) keeps the speed. A dynamic
            // body being pushed is not a wall: the push keeps its pace.
            let lateral = own - up * own.dot(up);
            let speed = lateral.length() / dt;
            if speed < m.horizontal.length() {
                m.horizontal = m.horizontal.clamp_length_max(speed);
            }
            m.momentum = Vec3::ZERO;
        }
        if !m.horizontal.is_finite() || !m.vertical.is_finite() || !m.momentum.is_finite() {
            m = MotorState::default();
        }
        // A request that could not jump yet waits `jump_buffer` seconds (a
        // request made since the last step always gets this step).
        if let Some(age) = m.jump_request {
            let age = age + dt;
            m.jump_request = (age <= settings.jump_buffer + 1e-6).then_some(age);
        }
        self.motors.insert(id, m);
        Ok(result)
    }

    /// Asks a walking character to jump. The jump starts at its next
    /// [`Physics::walk_character`] if it is grounded or left the ground less
    /// than `coyote_time` ago; otherwise the request waits `jump_buffer`
    /// seconds for a landing and then expires.
    pub fn jump_character(&mut self, id: EntityId) {
        self.motors.entry(id).or_default().jump_request = Some(0.0);
    }

    /// The velocity of a walking character after its last
    /// [`Physics::walk_character`]: its own horizontal velocity, inherited
    /// platform momentum and its vertical speed (platform carrying while
    /// standing is not included). Zero for entities that never walked.
    pub fn character_velocity(&self, id: EntityId, up: Vec3) -> Vec3 {
        self.motors.get(&id).map_or(Vec3::ZERO, |m| {
            m.horizontal + m.momentum + up.normalize_or(Vec3::Y) * m.vertical
        })
    }

    /// Did the character's last [`Physics::walk_character`] start a jump?
    pub fn character_jumped(&self, id: EntityId) -> bool {
        self.motors.get(&id).is_some_and(|m| m.jumped)
    }

    /// Replaces a walking character's velocity. The part along `up` becomes
    /// its vertical speed. With a positive one the character is launched
    /// (a jump pad, a knockback): off the ground at once (no coyote-time
    /// jump), no ground snapping, and the horizontal
    /// part is kept as momentum until it lands, like jumping off a moving
    /// platform, so air control steers on top of it instead of braking it.
    /// Otherwise the horizontal part becomes its walking velocity (which
    /// then accelerates towards the next `walk`'s wish). Zero stops it dead
    /// (after a respawn); a pending jump request is kept. Non-finite values
    /// are ignored.
    pub fn set_character_velocity(&mut self, id: EntityId, up: Vec3, velocity: Vec3) {
        let up = up.normalize_or(Vec3::Y);
        if !velocity.is_finite() || !up.is_finite() {
            return;
        }
        let m = self.motors.entry(id).or_default();
        m.vertical = velocity.dot(up);
        let horizontal = velocity - up * m.vertical;
        m.jumping = m.vertical > 0.0;
        if m.jumping {
            m.horizontal = Vec3::ZERO;
            m.momentum = horizontal;
            // Launched: off the ground, and no coyote-time jump from it.
            m.airborne_for = f32::INFINITY;
            if let Some(s) = self.characters.get_mut(&id) {
                s.grounded = false;
                s.platform = None;
            }
        } else {
            m.horizontal = horizontal;
            m.momentum = Vec3::ZERO;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approach_is_bounded_and_instant_without_acceleration() {
        let a = approach(Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0), 1.0);
        assert_eq!(a, Vec3::new(1.0, 0.0, 0.0));
        assert_eq!(
            approach(Vec3::ZERO, Vec3::new(0.5, 0.0, 0.0), 1.0),
            Vec3::new(0.5, 0.0, 0.0)
        );
        assert_eq!(approach(Vec3::X, Vec3::Z, 0.0), Vec3::Z);
        assert_eq!(approach(Vec3::X, Vec3::Z, f32::INFINITY), Vec3::Z);
        assert_eq!(approach(Vec3::X, Vec3::X, 1.0), Vec3::X);
    }

    #[test]
    fn validates_motor_settings() {
        assert!(validate(&CharacterController::default()).is_ok());
        let bad = |f: fn(&mut CharacterController)| {
            let mut c = CharacterController::default();
            f(&mut c);
            validate(&c).is_err()
        };
        assert!(bad(|c| c.jump_height = f32::NAN));
        assert!(bad(|c| c.jump_height = -1.0));
        assert!(bad(|c| c.jump_height = 5000.0));
        assert!(bad(|c| c.coyote_time = -0.1));
        assert!(bad(|c| c.acceleration = f32::INFINITY));
        assert!(bad(|c| c.max_fall_speed = 1e9));
        // A negative gravity scale (walking on the ceiling) is allowed.
        let c = CharacterController {
            gravity_scale: -1.0,
            ..CharacterController::default()
        };
        assert!(validate(&c).is_ok());
    }
}
