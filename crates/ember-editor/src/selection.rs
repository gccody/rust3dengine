//! The editor selection: an ordered set of entities with a primary entry.
//!
//! Every editor that people use daily supports selecting several objects
//! (Ctrl/Shift-click, box select) and acting on all of them at once, while
//! the inspector and gizmo still need one *active* object. The selection
//! keeps insertion order and treats the most recently added entity as the
//! primary one, which matches what users expect from Unity, Godot and
//! Blender: the last clicked object is the one the inspector shows.

use ember_runtime::core::{EntityId, World};

/// An ordered set of selected entities; the last one is the primary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    ids: Vec<EntityId>,
}

impl Selection {
    /// An empty selection.
    pub fn new() -> Self {
        Self::default()
    }

    /// The primary (most recently selected) entity.
    pub fn primary(&self) -> Option<EntityId> {
        self.ids.last().copied()
    }

    /// All selected entities in selection order.
    pub fn ids(&self) -> &[EntityId] {
        &self.ids
    }

    /// Is `id` selected?
    pub fn contains(&self, id: EntityId) -> bool {
        self.ids.contains(&id)
    }

    /// Nothing selected?
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Number of selected entities.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Replaces the selection with `id` (or clears it).
    pub fn set(&mut self, id: Option<EntityId>) {
        self.ids.clear();
        if let Some(id) = id {
            self.ids.push(id);
        }
    }

    /// Replaces the selection with `ids` (duplicates removed, last primary).
    pub fn set_many(&mut self, ids: impl IntoIterator<Item = EntityId>) {
        self.ids.clear();
        for id in ids {
            self.add(id);
        }
    }

    /// Adds `id` and makes it primary (moving it if already selected).
    pub fn add(&mut self, id: EntityId) {
        self.ids.retain(|&x| x != id);
        self.ids.push(id);
    }

    /// Adds `id` if absent (as primary), removes it if present.
    pub fn toggle(&mut self, id: EntityId) {
        if self.contains(id) {
            self.ids.retain(|&x| x != id);
        } else {
            self.ids.push(id);
        }
    }

    /// Removes `id`.
    pub fn remove(&mut self, id: EntityId) {
        self.ids.retain(|&x| x != id);
    }

    /// Clears the selection.
    pub fn clear(&mut self) {
        self.ids.clear();
    }

    /// Drops entities that no longer exist in `world`.
    pub fn prune(&mut self, world: &World) {
        self.ids.retain(|&id| world.contains(id));
    }

    /// The selected entities that have no selected ancestor, in ascending
    /// id order. Operations on subtrees (delete, duplicate, copy, move with
    /// the gizmo) use these so a child is not processed twice.
    pub fn roots(&self, world: &World) -> Vec<EntityId> {
        let mut out: Vec<EntityId> = self
            .ids
            .iter()
            .copied()
            .filter(|&id| world.contains(id))
            .filter(|&id| {
                let mut p = world.parent(id);
                while let Some(pid) = p {
                    if self.contains(pid) {
                        return false;
                    }
                    p = world.parent(pid);
                }
                true
            })
            .collect();
        out.sort();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_is_last_added() {
        let mut s = Selection::new();
        assert_eq!(s.primary(), None);
        s.add(EntityId(3));
        s.add(EntityId(1));
        assert_eq!(s.primary(), Some(EntityId(1)));
        s.add(EntityId(3));
        assert_eq!(s.ids(), &[EntityId(1), EntityId(3)]);
        assert_eq!(s.primary(), Some(EntityId(3)));
    }

    #[test]
    fn toggle_and_set() {
        let mut s = Selection::new();
        s.toggle(EntityId(1));
        s.toggle(EntityId(2));
        assert_eq!(s.len(), 2);
        s.toggle(EntityId(1));
        assert_eq!(s.ids(), &[EntityId(2)]);
        s.set(Some(EntityId(9)));
        assert_eq!(s.ids(), &[EntityId(9)]);
        s.set(None);
        assert!(s.is_empty());
        s.set_many([EntityId(4), EntityId(5), EntityId(4)]);
        assert_eq!(s.ids(), &[EntityId(5), EntityId(4)]);
    }

    #[test]
    fn prune_and_roots() {
        let mut w = World::new();
        let a = w.spawn_named("a");
        let b = w.spawn_named("b");
        let c = w.spawn_named("c");
        w.set_parent(b, Some(a)).unwrap();
        w.set_parent(c, Some(b)).unwrap();
        let d = w.spawn_named("d");
        let mut s = Selection::new();
        s.set_many([c, a, d]);
        assert_eq!(s.roots(&w), vec![a, d], "c is under selected a");
        w.despawn(d).unwrap();
        s.prune(&w);
        assert_eq!(s.ids(), &[c, a]);
    }
}
