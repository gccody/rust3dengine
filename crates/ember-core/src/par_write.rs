//! Writing one component of many known entities on rayon's thread pool
//! ([`World::par_write`](crate::World::par_write)).
//!
//! A crowd of animated characters writes the local transform of every bone
//! each frame (120,000 of them for 5000 foxes). One at a time, through
//! [`ComponentWriter`](crate::ComponentWriter), that was the largest single
//! cost of the frame. hecs only hands out mutable access to many entities at
//! once through a query, which visits entities in storage order, not in the
//! order a system knows them by. So the writes are *pulled*: the query is
//! split into batches that run in parallel, and every entity it visits looks
//! itself up in a table from ECS index to target slot. The table is built
//! once from the target ids and kept while the caller passes the same list.
//!
//! Every write is checked: the entity must be the one the slot was bound to
//! (same ECS handle) and still carry the slot's id. Ids without an entity
//! are skipped, as the sequential writers skip them. A target that lacks the
//! component, or was despawned since the table was built, is not written and
//! the call reports it, so the caller can take its sequential path that frame
//! (which inserts the missing component); the table is then rebuilt on the
//! next call. A list that names an entity twice is reported without writing
//! anything.
//! Nothing in the outcome depends on the thread count: each target is
//! written by exactly one call of the caller's function.
//!
//! The targets are logged as edited (see [`crate::changes`]), except that a
//! list of more than half the world's entities turns every change cursor
//! stale instead: every reader re-reads everything past far fewer edits
//! anyway, and copying 100,000 ids into the log a frame cost a crowd 0.1 to
//! 0.2 ms.

use hecs::Entity;

use crate::{EntityId, IdMap};

/// `slot_of` value of an ECS index that is not a target.
const NO_SLOT: u32 = u32::MAX;

/// The entities [`World::par_write`](crate::World::par_write) writes, bound
/// to their ECS handles; kept by the caller between frames. Starts empty.
#[derive(Debug, Default)]
pub struct WriteTargets {
    /// The target ids the table was built from (slot order).
    pub(crate) ids: Vec<EntityId>,
    /// The ECS handle of each slot ([`Entity::DANGLING`] for a dead id).
    pub(crate) entities: Vec<Entity>,
    /// Slot of each ECS index, [`NO_SLOT`] for the rest.
    slot_of: Vec<u32>,
    /// Slots whose id had no entity when the table was built.
    pub(crate) dead: Vec<usize>,
    /// An entity appears twice in `ids`: writes would race, so this list
    /// cannot be written in parallel.
    pub(crate) duplicated: bool,
    /// The last write missed a target: rebuild the table before the next
    /// (a target despawned since it was built is then skipped as dead).
    pub(crate) stale: bool,
}

impl WriteTargets {
    /// Whether the table was built from exactly `ids`.
    pub(crate) fn matches(&self, ids: &[EntityId]) -> bool {
        !self.stale && self.ids == ids
    }

    /// Rebuilds the table for `ids`.
    pub(crate) fn bind(&mut self, ids: &[EntityId], index: &IdMap<Entity>) {
        for e in &self.entities {
            if let Some(s) = self.slot_of.get_mut(e.id() as usize) {
                *s = NO_SLOT;
            }
        }
        self.ids.clear();
        self.ids.extend_from_slice(ids);
        self.entities.clear();
        self.dead.clear();
        self.duplicated = false;
        self.stale = false;
        for (slot, id) in ids.iter().enumerate() {
            let Some(&e) = index.get(id) else {
                self.entities.push(Entity::DANGLING);
                self.dead.push(slot);
                continue;
            };
            self.entities.push(e);
            let at = e.id() as usize;
            if at >= self.slot_of.len() {
                self.slot_of.resize(at + 1, NO_SLOT);
            }
            if self.slot_of[at] != NO_SLOT {
                self.duplicated = true;
            }
            self.slot_of[at] = u32::try_from(slot).unwrap_or(NO_SLOT);
        }
    }

    /// Whether a dead id has an entity again (an undone delete restores an
    /// entity under its old id), so the table must be rebuilt.
    pub(crate) fn revived(&self, index: &IdMap<Entity>) -> bool {
        self.dead
            .iter()
            .any(|&slot| index.contains_key(&self.ids[slot]))
    }

    /// The slot that `e`, carrying id `id`, is the target of.
    #[inline]
    pub(crate) fn slot(&self, e: Entity, id: EntityId) -> Option<usize> {
        let slot = *self.slot_of.get(e.id() as usize)? as usize;
        (self.entities.get(slot) == Some(&e) && self.ids.get(slot) == Some(&id)).then_some(slot)
    }
}
