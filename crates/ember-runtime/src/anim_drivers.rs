//! Parameter drivers: animation graph parameters set every frame from how the animated
//! entity moves ([`Animator::drivers`]).
//!
//! A locomotion graph blends idle, walk and run by a `speed` parameter; before drivers,
//! something had to set it every frame, so the first thing every user wrote was a script
//! measuring the character's velocity. Unreal's animation blueprints read the movement
//! component's velocity themselves; an animator's drivers do the same without code:
//! `speed` = the entity's speed over the ground, `vertical_speed`, `grounded`, the turn
//! rate, forward and sideways speeds for strafing blend spaces.
//!
//! Every quantity is measured from the entity's world transform between two updates, so
//! it works whatever moves the entity (a character controller, a rigid body, a navigation
//! agent, a script, root motion); only `grounded` asks the character controller for its
//! own ground test when the entity has one. A jump in position no motion could make (a
//! teleport, a respawn) reads as standing still for that frame. Values are smoothed
//! exponentially ([`ParamDriver::smoothing`]) so the jitter of physics-driven motion does
//! not make blend spaces flicker.
//!
//! The pass runs in [`crate::animation::update`] before the graphs step, in ascending
//! entity order, and skips inactive animators. The list of animators with drivers is
//! rebuilt only when an animator changed ([`World::edit_epoch`]); in the steady state the
//! pass allocates nothing.

use std::collections::{BTreeMap, BTreeSet};

use ember_core::glam::Vec3;
use ember_core::physics::CharacterController;
use ember_core::world::Uid;
use ember_core::{Animator, DriverSource, EntityId, ParamDriver};

use crate::state::GameState;

/// Source name of driver messages in the engine log.
const LOG_SOURCE: &str = "animation";
/// Faster than this (metres per second) is a teleport, not motion.
const TELEPORT_SPEED: f32 = 500.0;
/// Below this vertical speed (metres per second) an entity without a character
/// controller counts as grounded.
const GROUNDED_VERTICAL_SPEED: f32 = 0.5;

/// The measurements and smoothed values of one animator.
#[derive(Debug, Default)]
struct DriverState {
    /// World position and heading (radians) at the last update.
    last: Option<(Vec3, f32)>,
    /// Smoothed value per driver.
    values: Vec<f32>,
}

/// The drivers' state of a running game (part of [`crate::animation::Animations`]).
#[derive(Debug, Default)]
pub struct Drivers {
    /// The animator edit epoch [`Self::ids`] was listed at.
    epoch: Option<Option<u64>>,
    /// Animators with drivers, ascending.
    ids: Vec<EntityId>,
    states: BTreeMap<EntityId, DriverState>,
    /// Animators whose missing parameter was reported (once each).
    warned: BTreeSet<(EntityId, String)>,
}

/// The heading of a forward vector (radians about +Y; 0 looks down −Z).
fn heading(forward: Vec3) -> f32 {
    (-forward.x).atan2(-forward.z)
}

/// The measured value of `source` for an entity that moved `velocity` (world, m/s) and
/// turned `turn` radians per second, facing `forward` and with right axis `right`.
fn measure(
    source: DriverSource,
    velocity: Vec3,
    turn: f32,
    forward: Vec3,
    right: Vec3,
    grounded: bool,
) -> f32 {
    match source {
        DriverSource::HorizontalSpeed => Vec3::new(velocity.x, 0.0, velocity.z).length(),
        DriverSource::Speed => velocity.length(),
        DriverSource::VerticalSpeed => velocity.y,
        DriverSource::ForwardSpeed => velocity.dot(forward),
        DriverSource::RightSpeed => velocity.dot(right),
        DriverSource::TurnRate => turn.to_degrees(),
        DriverSource::Grounded => f32::from(u8::from(grounded)),
    }
}

/// `value` after a step of `dt` seconds towards `target` with time constant `smoothing`.
fn smooth(value: f32, target: f32, dt: f32, smoothing: f32) -> f32 {
    if smoothing <= 0.0 || !value.is_finite() {
        return target;
    }
    let alpha = 1.0 - (-dt / smoothing).exp();
    value + (target - value) * alpha
}

/// Sets the driven parameters of every active animator for a frame of `scaled` seconds
/// (`unscaled` for animators using real time). See the module docs.
pub(crate) fn drive(state: &mut GameState, scaled: f32, unscaled: f32) {
    let GameState {
        world,
        animation,
        physics,
        log,
        ..
    } = state;
    let drivers = &mut animation.drivers;
    let epoch = world.edit_epoch::<Animator>();
    if drivers.epoch != Some(epoch) || epoch.is_none() {
        drivers.ids.clear();
        drivers.ids.extend(
            world
                .ecs()
                .query::<(&Uid, &Animator)>()
                .iter()
                .filter(|(_, a)| !a.drivers.is_empty())
                .map(|(u, _)| u.0),
        );
        drivers.ids.sort_unstable();
        let ids = &drivers.ids;
        drivers.states.retain(|id, _| ids.binary_search(id).is_ok());
        drivers.epoch = Some(epoch);
    }
    if drivers.ids.is_empty() {
        return;
    }
    for i in 0..drivers.ids.len() {
        let id = drivers.ids[i];
        if !world.contains(id) || !world.is_active(id) {
            continue;
        }
        let Some(animator) = world.get::<Animator>(id) else {
            continue;
        };
        let dt = if animator.unscaled_time {
            unscaled
        } else {
            scaled
        };
        let g = world.live_global_transform(id);
        let position = g.translation();
        let rotation = g.to_transform().rotation;
        let forward = {
            let f = rotation * Vec3::NEG_Z;
            Vec3::new(f.x, 0.0, f.z).normalize_or_zero()
        };
        let right = Vec3::new(-forward.z, 0.0, forward.x);
        let yaw = heading(forward);
        let st = drivers.states.entry(id).or_default();
        if st.values.len() != animator.drivers.len() {
            st.values.clear();
            st.values.resize(animator.drivers.len(), f32::NAN);
        }
        let Some((last_pos, last_yaw)) = st.last.replace((position, yaw)) else {
            // The first frame has nothing to compare with.
            continue;
        };
        if dt.is_nan() || dt <= 0.0 || !position.is_finite() {
            continue;
        }
        let mut velocity = (position - last_pos) / dt;
        if !velocity.is_finite() || velocity.length() > TELEPORT_SPEED {
            velocity = Vec3::ZERO;
        }
        let mut dyaw = yaw - last_yaw;
        dyaw =
            (dyaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        let turn = if forward == Vec3::ZERO {
            0.0
        } else {
            dyaw / dt
        };
        let grounded = if world.has::<CharacterController>(id) {
            physics.is_grounded(id)
        } else {
            velocity.y.abs() < GROUNDED_VERTICAL_SPEED
        };
        let Some(graph) = animation
            .players
            .get_mut(&id)
            .and_then(|r| r.graph.as_mut())
        else {
            continue;
        };
        for (d, value) in animator.drivers.iter().zip(st.values.iter_mut()) {
            let ParamDriver {
                parameter,
                source,
                scale,
                smoothing,
            } = d;
            let raw = measure(*source, velocity, turn, forward, right, grounded);
            let target = if scale.is_finite() { raw * scale } else { raw };
            let smoothing = if smoothing.is_finite() {
                smoothing.clamp(0.0, ember_core::animation::MAX_DRIVER_SMOOTHING)
            } else {
                0.0
            };
            *value = smooth(*value, target, dt, smoothing);
            let result = graph.param(parameter).and_then(|p| {
                let kind = graph.graph.params[p].kind;
                graph.set(parameter, kind, *value)
            });
            if let Err(e) = result
                && drivers.warned.len() < 1024
                && drivers.warned.insert((id, parameter.clone()))
            {
                log.warn(
                    LOG_SOURCE,
                    format!("entity {id}: parameter driver for \"{parameter}\": {e}"),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measurements_follow_the_motion() {
        let fwd = Vec3::NEG_Z;
        let right = Vec3::X;
        let v = Vec3::new(3.0, -1.0, -4.0);
        let m = |s| measure(s, v, 0.5, fwd, right, true);
        assert_eq!(m(DriverSource::HorizontalSpeed), 5.0);
        assert!((m(DriverSource::Speed) - 26.0f32.sqrt()).abs() < 1e-5);
        assert_eq!(m(DriverSource::VerticalSpeed), -1.0);
        assert_eq!(m(DriverSource::ForwardSpeed), 4.0);
        assert_eq!(m(DriverSource::RightSpeed), 3.0);
        assert!((m(DriverSource::TurnRate) - 28.6479).abs() < 1e-3);
        assert_eq!(m(DriverSource::Grounded), 1.0);
        assert_eq!(heading(Vec3::NEG_Z), 0.0);
        assert!((heading(Vec3::NEG_X) - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
    }

    #[test]
    fn smoothing_approaches_the_target() {
        assert_eq!(
            smooth(f32::NAN, 3.0, 0.016, 0.1),
            3.0,
            "starts at the value"
        );
        assert_eq!(smooth(0.0, 3.0, 0.016, 0.0), 3.0, "no smoothing");
        let mut v = 0.0;
        for _ in 0..6 {
            v = smooth(v, 1.0, 1.0 / 60.0, 0.1);
        }
        assert!(v > 0.5 && v < 0.75, "about one time constant: {v}");
    }
}
