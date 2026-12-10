//! Change tracking: which entities were edited since a system last looked.
//!
//! Systems that mirror the world into another structure (cached world
//! transforms, the physics simulation) used to compare every entity on
//! every update, so a scene of 20,000 resting bodies cost milliseconds per
//! fixed step while nothing happened. The [`World`](crate::World) instead
//! appends the id of every entity it hands out for mutation (spawn,
//! despawn, `insert`, `remove`, `get_mut`, records, JSON edits, parent
//! changes) to one shared log, and each reader keeps a [`ChangeCursor`]
//! into it: [`World::changes_since`](crate::World::changes_since) returns
//! the entities edited after the cursor, so a reader's cost follows what
//! changed instead of what exists.
//!
//! The log is bounded. When it grows past a few times the entity count its
//! oldest half is dropped, and a reader whose cursor points into the
//! dropped part gets [`Changes::All`] and re-reads everything, which is
//! always correct. Readers that look every frame never fall that far
//! behind. Raw mutable ECS access ([`World::ecs_mut`](crate::World::ecs_mut))
//! and [`World::clear`](crate::World::clear) cannot be followed, so they
//! turn every cursor stale the same way.
//!
//! A parallel write of more than half the world (a crowd's bones, see
//! [`World::par_write`](crate::World::par_write)) is not listed entity by
//! entity: it turns every cursor stale, as raw access does.
//!
//! Readers that re-read everything past some number of edits anyway (the
//! world's transform refresh, the physics sync) pass that number as a cap
//! ([`World::changes_since_at_most`](crate::World::changes_since_at_most)):
//! a frame that animates most of the world then costs them nothing extra to
//! detect, instead of a sort of every edit.
//!
//! Each entry also says whether the edit was *local*: it touched only
//! components that nothing below the entity depends on (a vehicle's
//! controls, a velocity, a light or a sound; see
//! [`World::is_local_component`](crate::World::is_local_component)).
//! Readers that follow an edit into the entity's subtree (world transforms,
//! the physics sync) read only the other edits, the *moves*
//! ([`World::moves_since_skipping`](crate::World::moves_since_skipping)),
//! so a script steering 64 cars every tick does not make them revisit
//! every wheel and mesh below the cars.
//!
//! Over-reporting is allowed (a `get_mut` that changes nothing is still
//! logged); missing a change is not. Systems therefore still compare what
//! they read against what they mirrored, but only for the logged entities.
//!
//! A second, smaller log lists only the *content* edits: those of every
//! component except the transforms ([`Transform`](crate::Transform),
//! [`GlobalTransform`](crate::GlobalTransform),
//! [`InterpolatedPose`](crate::InterpolatedPose)) and the local components,
//! plus spawns, despawns and parent changes
//! ([`World::content_changes_since`](crate::World::content_changes_since)).
//! A crowd's bone writes turn every cursor of the main log stale, but leave
//! this one alone: a system that re-reads every entity's transform anyway
//! (the renderer's draw list) learns from it which entities changed
//! anything else, and keeps what it derived from the others.

use crate::EntityId;

/// A reader's position in a world's change log (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangeCursor {
    /// [`World::generation`](crate::World::generation) the cursor was taken
    /// from: a cursor of another (or a cleared) world reads as
    /// [`Changes::All`].
    pub(crate) generation: u64,
    /// Sequence number of the next entry after the cursor.
    pub(crate) seq: u64,
}

/// What changed after a [`ChangeCursor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Changes {
    /// Anything may have changed: the first read, a different or cleared
    /// world, raw ECS access, or a reader that fell too far behind. Re-read
    /// everything.
    All,
    /// Only these entities (ascending, without duplicates) were edited. The
    /// list may hold entities that no longer exist (they were despawned) and
    /// entities whose edit changed nothing. An entity's descendants are not
    /// listed when only the entity changed, although their world transforms
    /// follow it (see [`World::with_subtrees`](crate::World::with_subtrees)).
    Entities(Vec<EntityId>),
}

/// What changed besides transforms after a [`ContentCursor`] (see
/// [`World::content_changes_since`](crate::World::content_changes_since)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentChanges {
    /// The entities spawned, despawned, re-parented or with a content
    /// component added, edited or removed (ascending, without duplicates;
    /// may hold despawned entities and edits that changed nothing).
    pub edited: Vec<EntityId>,
    /// The entities of `edited` whose edit may also change their
    /// descendants: their parent link, activation
    /// ([`Inactive`](crate::Inactive)) or an edit the world cannot name
    /// ([`World::mark_changed`](crate::World::mark_changed), records).
    /// Ascending; their descendants are not listed.
    pub reaching: Vec<EntityId>,
}

/// A reader's position in a world's content log (see the module docs and
/// [`World::content_changes_since`](crate::World::content_changes_since)).
/// Kept apart from [`ChangeCursor`] so the two logs' positions cannot be
/// mixed up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentCursor(pub(crate) ChangeCursor);

/// The log itself, owned by the world.
#[derive(Debug, Default)]
pub(crate) struct ChangeLog {
    /// Sequence number of `entries[0]`.
    base: u64,
    /// Edited entities in edit order (an entity edited several times in a
    /// row, with no cursor taken in between, appears once).
    entries: Vec<EntityId>,
    /// Per entry: the edit was local (see the module docs). An entity
    /// edited several times in a row is local only if every edit was.
    local: Vec<bool>,
    /// The head when the last cursor was handed out: entries before it may
    /// be some reader's last one, so a repeat edit is logged again.
    sealed: u64,
}

impl ChangeLog {
    /// Sequence number the next entry will get.
    pub(crate) fn head(&self) -> u64 {
        self.base + self.entries.len() as u64
    }

    /// Logs an edit of `id` (`local`: see the module docs), dropping the
    /// oldest half of the log first if it holds `limit` entries or more.
    pub(crate) fn push(&mut self, id: EntityId, local: bool, limit: usize) {
        if self.head() > self.sealed && self.entries.last() == Some(&id) {
            if let Some(last) = self.local.last_mut() {
                *last &= local;
            }
            return;
        }
        let limit = limit.max(2);
        if self.entries.len() >= limit {
            self.drop_oldest_half();
        } else if self.entries.len() == self.entries.capacity() {
            // Grow to the limit at once: logging edits every frame must not
            // allocate (the animation and particle updates are
            // allocation-free in steady state).
            self.reserve(limit);
        }
        self.entries.push(id);
        self.local.push(local);
    }

    /// Logs edits (`local` or not) of every id of `ids`, as
    /// [`ChangeLog::push`] on each would, but with bulk copies (a crowd's
    /// pose writes log 100,000 bones a frame). Repeats inside `ids` stay
    /// logged: an over-count.
    pub(crate) fn push_all(&mut self, ids: &[EntityId], local: bool, limit: usize) {
        let mut rest = ids;
        if let Some((first, tail)) = rest.split_first()
            && self.head() > self.sealed
            && self.entries.last() == Some(first)
        {
            if let Some(last) = self.local.last_mut() {
                *last &= local;
            }
            rest = tail;
        }
        let limit = limit.max(2);
        while !rest.is_empty() {
            if self.entries.len() >= limit {
                self.drop_oldest_half();
                continue;
            }
            if self.entries.capacity() < limit {
                // As in `push`: grow to the limit at once.
                self.reserve(limit);
            }
            let (now, later) = rest.split_at((limit - self.entries.len()).min(rest.len()));
            self.entries.extend_from_slice(now);
            self.local.resize(self.entries.len(), local);
            rest = later;
        }
    }

    fn drop_oldest_half(&mut self) {
        let dropped = self.entries.len() / 2;
        self.entries.drain(..dropped);
        self.local.drain(..dropped);
        self.base += dropped as u64;
    }

    fn reserve(&mut self, limit: usize) {
        self.entries
            .reserve_exact(limit.saturating_sub(self.entries.len()));
        self.local
            .reserve_exact(limit.saturating_sub(self.local.len()));
    }

    /// The head, as a cursor handed to a reader (see `sealed`).
    pub(crate) fn seal(&mut self) -> u64 {
        self.sealed = self.head();
        self.sealed
    }

    /// Makes every existing cursor stale (they read as [`Changes::All`]).
    pub(crate) fn forget_all(&mut self) {
        self.base = self.head() + 1;
        self.entries.clear();
        self.local.clear();
    }

    /// The entities logged at or after sequence number `seq`, or `None` if
    /// that part of the log was dropped or holds more than `max` entries
    /// (repeats included: an over-count, never an under-count, and checked
    /// before anything is copied or sorted).
    pub(crate) fn since(&self, seq: u64, max: usize) -> Option<Vec<EntityId>> {
        self.since_skipping(seq, &[], max, false)
    }

    /// [`ChangeLog::since`] leaving out the entries logged inside the
    /// half-open sequence ranges `skip` (ascending, not overlapping; parts
    /// before `seq` or past the head are ignored). `max` counts the entries
    /// read, not the skipped ones. With `moves_only`, local edits are left
    /// out too (they still count towards `max`).
    pub(crate) fn since_skipping(
        &self,
        seq: u64,
        skip: &[(u64, u64)],
        max: usize,
        moves_only: bool,
    ) -> Option<Vec<EntityId>> {
        let start = usize::try_from(seq.checked_sub(self.base)?).ok()?;
        let logged = self.entries.get(start..)?;
        // The kept parts, as index ranges into `logged`.
        let mut parts: Vec<(usize, usize)> = Vec::with_capacity(skip.len() + 1);
        let mut at = 0usize;
        for &(from, to) in skip {
            let index = |s: u64| {
                usize::try_from(s.saturating_sub(seq))
                    .unwrap_or(usize::MAX)
                    .min(logged.len())
            };
            let (from, to) = (index(from), index(to));
            if from > at {
                parts.push((at, from));
            }
            at = at.max(to);
        }
        if at < logged.len() {
            parts.push((at, logged.len()));
        }
        if parts.iter().map(|(a, b)| b - a).sum::<usize>() > max {
            return None;
        }
        let mut ids = Vec::new();
        for (a, b) in parts {
            if moves_only {
                let local = &self.local[start + a..start + b];
                ids.extend(
                    logged[a..b]
                        .iter()
                        .zip(local)
                        .filter(|(_, local)| !**local)
                        .map(|(id, _)| *id),
                );
            } else {
                ids.extend_from_slice(&logged[a..b]);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        Some(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(n: u64) -> EntityId {
        EntityId(n)
    }

    #[test]
    fn bulk_logging_matches_one_push_per_id() {
        // Several batches through a small limit: the oldest half is dropped
        // as often as by single pushes, and a batch repeating the last entry
        // does not log it twice.
        let (mut one, mut bulk) = (ChangeLog::default(), ChangeLog::default());
        let batches: [Vec<EntityId>; 4] = [
            (1..=7).map(e).collect(),
            (7..=30).map(e).collect(),
            Vec::new(),
            (30..=33).map(e).collect(),
        ];
        for (i, batch) in batches.iter().enumerate() {
            if i == 3 {
                // A reader's cursor between batches: a repeat is logged again.
                one.seal();
                bulk.seal();
            }
            for &id in batch {
                one.push(id, false, 10);
            }
            bulk.push_all(batch, false, 10);
            assert_eq!((one.base, &one.entries), (bulk.base, &bulk.entries));
            assert_eq!(one.local, bulk.local);
        }
        bulk.push_all(&[e(33), e(34)], false, 10);
        one.push(e(33), false, 10);
        one.push(e(34), false, 10);
        assert_eq!((one.base, &one.entries), (bulk.base, &bulk.entries));
    }

    #[test]
    fn readers_see_what_was_logged_after_their_cursor() {
        let mut log = ChangeLog::default();
        log.push(e(3), false, 100);
        let cursor = log.seal();
        log.push(e(5), false, 100);
        log.push(e(5), false, 100);
        log.push(e(2), false, 100);
        log.push(e(5), false, 100);
        assert_eq!(log.since(cursor, usize::MAX), Some(vec![e(2), e(5)]));
        assert_eq!(log.since(log.head(), usize::MAX), Some(vec![]));
        assert_eq!(log.since(0, usize::MAX), Some(vec![e(2), e(3), e(5)]));
    }

    #[test]
    fn skipped_spans_are_left_out() {
        let mut log = ChangeLog::default();
        log.push(e(1), false, 100);
        let cursor = log.seal();
        log.push(e(2), false, 100);
        let own = log.seal();
        log.push(e(3), false, 100);
        log.push(e(2), false, 100);
        let own_end = log.seal();
        log.push(e(4), false, 100);
        let skip = [(own, own_end)];
        assert_eq!(
            log.since_skipping(cursor, &skip, usize::MAX, false),
            Some(vec![e(2), e(4)])
        );
        // Only the entries read count towards `max`.
        assert_eq!(
            log.since_skipping(cursor, &skip, 2, false),
            Some(vec![e(2), e(4)])
        );
        assert_eq!(log.since_skipping(cursor, &skip, 1, false), None);
        // Spans before the cursor or past the head change nothing.
        assert_eq!(
            log.since_skipping(
                own_end,
                &[(0, own_end), (log.head(), log.head() + 5)],
                9,
                false
            ),
            Some(vec![e(4)])
        );
        // A span reaching past the head skips everything after its start.
        assert_eq!(
            log.since_skipping(cursor, &[(own, u64::MAX)], 9, false),
            Some(vec![e(2)])
        );
    }

    #[test]
    fn repeated_edits_of_one_entity_take_one_entry() {
        let mut log = ChangeLog::default();
        for _ in 0..10 {
            log.push(e(1), false, 100);
        }
        assert_eq!(log.head(), 1);
        // ... unless a reader looked in between.
        let cursor = log.seal();
        log.push(e(1), false, 100);
        assert_eq!(log.since(cursor, usize::MAX), Some(vec![e(1)]));
    }

    #[test]
    fn a_full_log_drops_its_oldest_half() {
        let mut log = ChangeLog::default();
        for n in 0..8 {
            log.push(e(n), false, 8);
        }
        let recent = log.seal();
        log.push(e(100), false, 8);
        // Entries 0..4 were dropped: older cursors are stale, newer ones
        // still read exactly.
        assert_eq!(log.since(0, usize::MAX), None);
        assert_eq!(log.since(3, usize::MAX), None);
        assert_eq!(
            log.since(4, usize::MAX),
            Some(vec![e(4), e(5), e(6), e(7), e(100)])
        );
        assert_eq!(log.since(recent, usize::MAX), Some(vec![e(100)]));
    }

    #[test]
    fn a_log_at_its_limit_never_reallocates() {
        let mut log = ChangeLog::default();
        log.push(e(0), false, 64);
        let capacity = log.entries.capacity();
        assert!(capacity >= 64);
        for n in 1..1000 {
            log.push(e(n), false, 64);
            log.seal();
        }
        assert_eq!(log.entries.capacity(), capacity);
    }

    #[test]
    fn readers_can_cap_what_they_read() {
        let mut log = ChangeLog::default();
        let cursor = log.seal();
        for n in 0..10 {
            log.push(e(n % 3), false, 100);
        }
        // Ten entries, three entities: the cap counts entries.
        assert_eq!(log.since(cursor, 10), Some(vec![e(0), e(1), e(2)]));
        assert_eq!(log.since(cursor, 9), None);
        assert_eq!(log.since(log.head(), 0), Some(vec![]));
    }

    #[test]
    fn forgetting_makes_every_cursor_stale() {
        let mut log = ChangeLog::default();
        log.push(e(1), false, 100);
        let current = log.seal();
        log.forget_all();
        assert_eq!(log.since(current, usize::MAX), None);
        assert_eq!(log.since(0, usize::MAX), None);
        assert_eq!(log.since(log.head(), usize::MAX), Some(vec![]));
    }

    #[test]
    fn moves_leave_out_local_edits() {
        let mut log = ChangeLog::default();
        let cursor = log.seal();
        log.push(e(1), true, 100);
        log.push(e(2), false, 100);
        // Repeats merge: local only if every edit was.
        log.push(e(3), true, 100);
        log.push(e(3), true, 100);
        log.push(e(4), true, 100);
        log.push(e(4), false, 100);
        assert_eq!(
            log.since_skipping(cursor, &[], usize::MAX, false),
            Some(vec![e(1), e(2), e(3), e(4)])
        );
        assert_eq!(
            log.since_skipping(cursor, &[], usize::MAX, true),
            Some(vec![e(2), e(4)])
        );
        // A bulk write repeating the last (local) entry turns it into a move.
        let cursor = log.seal();
        log.push(e(5), true, 100);
        log.push_all(&[e(5), e(6)], false, 100);
        assert_eq!(
            log.since_skipping(cursor, &[], usize::MAX, true),
            Some(vec![e(5), e(6)])
        );
        // The flags follow their entries when the oldest half is dropped.
        let mut log = ChangeLog::default();
        for n in 0..9 {
            log.push(e(n), n % 2 == 1, 8);
        }
        assert_eq!(log.entries.len(), log.local.len());
        assert_eq!(
            log.since_skipping(4, &[], usize::MAX, true),
            Some(vec![e(4), e(6), e(8)])
        );
    }
}
