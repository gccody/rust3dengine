//! Events produced by a physics step: collision start/stop, contact impacts
//! (point, normal, impulse) and broken joints.
//!
//! Rapier reports events through an [`rp::EventHandler`] called from inside
//! the step. The collector here keeps only what scripts consume: every
//! collision start/stop, and contact-force events only on the step the
//! force *crosses* the pair's threshold (an impact), not on every step two
//! resting bodies keep pushing on each other. The contact point and normal
//! are read from the contact pair right there, while rapier still hands it
//! to us, instead of being looked up again later.

use std::sync::Mutex;

use ember_core::EntityId;
use ember_core::glam::Vec3;
use rapier3d::prelude as rp;

use crate::convert::from_rp;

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

/// An impact: the contact force between two colliders rose above the
/// pair's threshold (the smaller [`Collider::contact_force_threshold`] of
/// the two) on this step.
///
/// [`Collider::contact_force_threshold`]: ember_core::Collider::contact_force_threshold
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactImpact {
    /// Entity owning the first collider.
    pub collider_a: EntityId,
    /// Entity owning the second collider.
    pub collider_b: EntityId,
    /// Body entity of the first collider.
    pub body_a: EntityId,
    /// Body entity of the second collider.
    pub body_b: EntityId,
    /// World-space point of the strongest contact.
    pub point: Vec3,
    /// Unit contact normal pointing from the first collider towards the
    /// second (the direction `b` is pushed).
    pub normal: Vec3,
    /// Total impulse the contact applied during the step (N·s, ≥ 0).
    pub impulse: f32,
}

/// A joint broke because its force or torque exceeded the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JointBreak {
    /// Entity carrying the [`Joint`](ember_core::Joint) component (it has
    /// been removed).
    pub joint: EntityId,
    /// Body entity on the joint's side.
    pub body: EntityId,
    /// Body entity on the target side (invalid for a world anchor).
    pub other: EntityId,
}

/// A contact-force crossing captured during the step, still in rapier terms.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RawImpact {
    pub(crate) collider1: rp::ColliderHandle,
    pub(crate) collider2: rp::ColliderHandle,
    pub(crate) point: Vec3,
    pub(crate) normal: Vec3,
    pub(crate) impulse: f32,
}

/// Collects rapier events during a step.
#[derive(Debug, Default)]
pub(crate) struct EventCollector {
    collisions: Mutex<Vec<rp::CollisionEvent>>,
    impacts: Mutex<Vec<RawImpact>>,
}

impl EventCollector {
    /// Takes the collision events of the last step.
    pub(crate) fn take_collisions(&self) -> Vec<rp::CollisionEvent> {
        self.collisions
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }

    /// Takes the impacts of the last step.
    pub(crate) fn take_impacts(&self) -> Vec<RawImpact> {
        self.impacts
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }
}

/// The strongest contact of a pair: `(world point, world normal 1→2, impulse)`.
fn strongest_contact(
    colliders: &rp::ColliderSet,
    pair: &rp::ContactPair,
) -> Option<(Vec3, Vec3, f32)> {
    let pose1 = *colliders.get(pair.collider1)?.position();
    let mut best: Option<(Vec3, Vec3, f32)> = None;
    for manifold in pair.manifolds() {
        let sub = manifold
            .subshape_poses
            .as_ref()
            .and_then(|p| p.pos1)
            .unwrap_or(rp::Pose::IDENTITY);
        for contact in manifold.contacts() {
            let impulse = contact.data.impulse;
            if best.is_none_or(|(_, _, i)| impulse > i) {
                let point = (pose1 * sub).transform_point(contact.local_p1);
                best = Some((from_rp(point), from_rp(manifold.data.normal), impulse));
            }
        }
    }
    best
}

impl rp::EventHandler for EventCollector {
    fn handle_collision_event(
        &self,
        _bodies: &rp::RigidBodySet,
        _colliders: &rp::ColliderSet,
        event: rp::CollisionEvent,
        _contact_pair: Option<&rp::ContactPair>,
    ) {
        if let Ok(mut v) = self.collisions.lock() {
            v.push(event);
        }
    }

    fn handle_contact_force_event(
        &self,
        dt: rp::Real,
        _bodies: &rp::RigidBodySet,
        colliders: &rp::ColliderSet,
        contact_pair: &rp::ContactPair,
        total_force_magnitude: rp::Real,
    ) {
        let event =
            rp::ContactForceEvent::from_contact_pair(dt, contact_pair, total_force_magnitude);
        if !event.started {
            return;
        }
        let Some((point, normal, _)) = strongest_contact(colliders, contact_pair) else {
            return;
        };
        let normal = normal.normalize_or_zero();
        if !(point.is_finite() && normal != Vec3::ZERO) {
            return;
        }
        let impulse = (total_force_magnitude * dt).max(0.0);
        if let Ok(mut v) = self.impacts.lock() {
            v.push(RawImpact {
                collider1: contact_pair.collider1,
                collider2: contact_pair.collider2,
                point,
                normal,
                impulse: if impulse.is_finite() { impulse } else { 0.0 },
            });
        }
    }

    fn handle_soft_body_tear_event(
        &self,
        _soft_bodies: &rp::SoftBodySet,
        _event: &rp::SoftBodyTearEvent,
    ) {
    }
}
