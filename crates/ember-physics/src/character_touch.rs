//! Collision events for what kinematic characters touch.
//!
//! A character controller keeps a small gap (its `offset`) between the
//! character and everything around it, so rapier never sees the two in
//! contact and reports no collision: a character walking into solid spikes,
//! bumping a wall or landing on a crate gave scripts no `on_collision` at
//! all, and a hazard worked only as a trigger. The controller does know
//! what each move touched (the sweeps' hits and the ground it stands on);
//! this module turns those touches into the same [`ContactEvent`]s rapier
//! produces.
//!
//! Two details keep the events faithful:
//!
//! * A sweep only reports what the motion ran into, so a character standing
//!   still against a wall, or walking along a floor between ground snaps,
//!   is not reported every step. A touch therefore ends only after
//!   [`TOUCH_GRACE`] seconds without being seen, instead of flickering.
//! * A pair can also touch for real (a dynamic ball dropped on the
//!   character's head), which rapier reports itself. Per pair, the motor's
//!   and rapier's views are merged: the pair starts when either sees it and
//!   ends when neither does, so scripts get one start and one end.
//!
//! Touches are kept in ordered maps, so the events come out in the same
//! order on every run.

use std::collections::{BTreeMap, BTreeSet};

use ember_core::{EntityId, World};

use crate::Physics;
use crate::events::ContactEvent;

/// Seconds a character touch lasts after the controller last reported it.
pub const TOUCH_GRACE: f32 = 0.1;

/// The touches of every character.
#[derive(Debug, Default)]
pub(crate) struct Touches {
    /// (character, other collider) → seconds since the controller last
    /// reported the touch.
    motor: BTreeMap<(EntityId, EntityId), f32>,
    /// Pairs with a character that rapier reports in contact, as
    /// (smaller, larger) entity.
    rapier: BTreeSet<(EntityId, EntityId)>,
}

/// The pair `(a, b)` in a fixed order.
fn ordered(a: EntityId, b: EntityId) -> (EntityId, EntityId) {
    if a <= b { (a, b) } else { (b, a) }
}

impl Touches {
    /// Is the pair touching, as seen by the controller (from either side)
    /// or by rapier?
    fn active(&self, a: EntityId, b: EntityId) -> bool {
        self.motor.contains_key(&(a, b))
            || self.motor.contains_key(&(b, a))
            || self.rapier.contains(&ordered(a, b))
    }
}

impl Physics {
    /// Records what a character's move touched (collider entities, without
    /// sensors) and reports the touches that start.
    pub(crate) fn record_character_touches(
        &mut self,
        character: EntityId,
        touched: &BTreeSet<EntityId>,
    ) {
        for &other in touched {
            if other == character {
                continue;
            }
            let started = !self.touches.active(character, other);
            self.touches.motor.insert((character, other), 0.0);
            if started {
                self.push_touch_event(character, other, true);
            }
        }
    }

    /// Ages the controller's touches by a step of `dt` seconds and reports
    /// the ones that end.
    pub(crate) fn age_character_touches(&mut self, dt: f32) {
        let mut expired = Vec::new();
        for (pair, age) in &mut self.touches.motor {
            *age += dt;
            if *age > TOUCH_GRACE {
                expired.push(*pair);
            }
        }
        for (character, other) in expired {
            self.touches.motor.remove(&(character, other));
            if !self.touches.active(character, other) {
                self.push_touch_event(character, other, false);
            }
        }
    }

    /// Merges a solid contact rapier reports between colliders `a` and `b`
    /// with the character touches. Returns whether the event is to be
    /// reported: always for pairs without a character, and for pairs with
    /// one only when it changes whether the pair touches at all.
    pub(crate) fn merge_rapier_contact(&mut self, a: EntityId, b: EntityId, started: bool) -> bool {
        if !self.characters.contains_key(&a) && !self.characters.contains_key(&b) {
            return true;
        }
        let was = self.touches.active(a, b);
        if started {
            self.touches.rapier.insert(ordered(a, b));
        } else {
            self.touches.rapier.remove(&ordered(a, b));
        }
        was != self.touches.active(a, b)
    }

    /// Forgets touches of entities that no longer exist (no events: the
    /// entity is gone).
    pub(crate) fn retain_character_touches(&mut self, world: &World) {
        self.touches
            .motor
            .retain(|(a, b), _| world.contains(*a) && world.contains(*b));
        self.touches
            .rapier
            .retain(|(a, b)| world.contains(*a) && world.contains(*b));
    }

    fn push_touch_event(&mut self, character: EntityId, other: EntityId, started: bool) {
        self.events.push(ContactEvent {
            collider_a: character,
            collider_b: other,
            body_a: self.body_of(character),
            body_b: self.body_of(other),
            started,
            sensor: false,
        });
    }
}
