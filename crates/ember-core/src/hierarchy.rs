//! Authoring-order metadata for the scene hierarchy.
//!
//! The engine itself iterates entities in ascending [`EntityId`] order (the
//! determinism contract), so sibling order has no effect on simulation.
//! People arranging a scene still expect the hierarchy to keep the order
//! they dragged things into, like every mainstream editor does. That order
//! is stored as an optional [`SiblingOrder`] key per entity and only
//! consulted by [`World::children_ordered`] / [`World::roots_ordered`].

use serde::{Deserialize, Serialize};

use crate::{EntityId, World};

/// Display position of an entity among its siblings in the editor
/// hierarchy. Entities without one follow the ordered ones, by id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SiblingOrder(pub i32);

impl World {
    fn order_key(&self, id: EntityId) -> (u8, i64) {
        match self.get::<SiblingOrder>(id) {
            Some(o) => (0, i64::from(o.0)),
            None => (1, id.0 as i64),
        }
    }

    fn sort_by_order(&self, ids: &mut [EntityId]) {
        ids.sort_by_key(|&id| (self.order_key(id), id));
    }

    /// Direct children in authoring order (see [`SiblingOrder`]).
    pub fn children_ordered(&self, id: EntityId) -> Vec<EntityId> {
        let mut ids = self.children(id);
        self.sort_by_order(&mut ids);
        ids
    }

    /// Root entities in authoring order (see [`SiblingOrder`]).
    pub fn roots_ordered(&self) -> Vec<EntityId> {
        let mut ids = self.roots();
        self.sort_by_order(&mut ids);
        ids
    }

    /// Moves `id` to position `index` among the children of `parent`
    /// (roots when `None`), renumbering that sibling list. `id` must already
    /// have `parent` as its parent. Indices past the end append.
    pub fn move_sibling(
        &mut self,
        id: EntityId,
        parent: Option<EntityId>,
        index: usize,
    ) -> Result<(), crate::WorldError> {
        if !self.contains(id) {
            return Err(crate::WorldError::NoSuchEntity(id));
        }
        if self.parent(id) != parent {
            return Err(crate::WorldError::InvalidData {
                component: "sibling_order",
                message: format!("entity {id} is not a child of the given parent"),
            });
        }
        let mut list = match parent {
            Some(p) => self.children_ordered(p),
            None => self.roots_ordered(),
        };
        list.retain(|&x| x != id);
        let index = index.min(list.len());
        list.insert(index, id);
        for (i, e) in list.into_iter().enumerate() {
            let n = i32::try_from(i).unwrap_or(i32::MAX);
            self.insert(e, SiblingOrder(n))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unordered_siblings_follow_id_order() {
        let mut w = World::new();
        let a = w.spawn_named("a");
        let b = w.spawn_named("b");
        assert_eq!(w.roots_ordered(), vec![a, b]);
        assert_eq!(w.roots_ordered(), w.roots());
    }

    #[test]
    fn move_sibling_reorders_and_new_entities_append() {
        let mut w = World::new();
        let p = w.spawn_named("p");
        let a = w.spawn_named("a");
        let b = w.spawn_named("b");
        let c = w.spawn_named("c");
        for e in [a, b, c] {
            w.set_parent(e, Some(p)).unwrap();
        }
        w.move_sibling(c, Some(p), 0).unwrap();
        assert_eq!(w.children_ordered(p), vec![c, a, b]);
        w.move_sibling(a, Some(p), 99).unwrap();
        assert_eq!(w.children_ordered(p), vec![c, b, a]);
        // Engine order is unaffected.
        assert_eq!(w.children(p), vec![a, b, c]);
        let d = w.spawn_named("d");
        w.set_parent(d, Some(p)).unwrap();
        assert_eq!(w.children_ordered(p), vec![c, b, a, d]);
    }

    #[test]
    fn move_sibling_validates() {
        let mut w = World::new();
        let p = w.spawn_named("p");
        let a = w.spawn_named("a");
        assert!(w.move_sibling(a, Some(p), 0).is_err(), "not a child");
        assert!(w.move_sibling(EntityId(999), None, 0).is_err());
        w.move_sibling(a, None, 0).unwrap();
        assert_eq!(w.roots_ordered(), vec![a, p]);
    }

    #[test]
    fn order_survives_scene_round_trip() {
        let mut w = World::new();
        let a = w.spawn_named("a");
        let b = w.spawn_named("b");
        w.move_sibling(b, None, 0).unwrap();
        let rec = w.record(b).unwrap();
        let text = ron::to_string(&rec).unwrap();
        assert!(text.contains("sibling_order"));
        let mut w2 = World::new();
        w2.spawn_record(&w.record(a).unwrap());
        w2.spawn_record(&w.record(b).unwrap());
        assert_eq!(w2.roots_ordered(), vec![b, a]);
    }
}
