//! Entity activation: switching a whole subtree off and back on.
//!
//! Games constantly need things that exist but are "switched off": pooled
//! projectiles, a pause menu's 3D props, a level section that is not loaded
//! yet, an enemy waiting for its spawn trigger. Destroying and re-spawning
//! them loses their state and costs allocations; hiding the mesh alone
//! still leaves colliders and scripts running.
//!
//! The [`Inactive`] marker component solves this at the hierarchy level: an
//! entity is *active in the hierarchy* when neither it nor any ancestor
//! carries `Inactive`. Every system honours that one rule:
//!
//! * rendering skips inactive meshes, lights and cameras;
//! * physics removes their bodies and colliders (so no contacts, no ray
//!   hits) and rebuilds them from the current transform and `Velocity` when
//!   the entity becomes active again;
//! * scripts receive no hooks (`on_start` is deferred until the entity is
//!   first active; `on_update`, `on_fixed_update` and collision hooks
//!   pause), while the script instance and its variables are kept, so the
//!   entity resumes exactly where it stopped;
//! * audio: `play_on_start` sources wait until the entity is active; sounds
//!   already playing are not interrupted (stop them from the script before
//!   deactivating if needed).
//!
//! Being a regular component, `Inactive` is saved in scenes and prefabs,
//! undoable in the editor and editable over RPC like everything else.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::world::Uid;
use crate::{EntityId, Parent, World, WorldError};

/// Marks an entity, and with it its whole subtree, inactive (see the module
/// docs). Remove it to reactivate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Inactive {}

impl World {
    /// Does the entity itself carry [`Inactive`]? (`false` for unknown
    /// entities.)
    pub fn is_inactive_self(&self, id: EntityId) -> bool {
        self.has::<Inactive>(id)
    }

    /// Is the entity active in the hierarchy: it exists and neither it nor
    /// any ancestor is [`Inactive`]?
    pub fn is_active(&self, id: EntityId) -> bool {
        if !self.contains(id) {
            return false;
        }
        let mut cursor = Some(id);
        let mut guard = 0usize;
        while let Some(c) = cursor {
            if self.has::<Inactive>(c) {
                return false;
            }
            guard += 1;
            if guard > self.len() {
                // A parent cycle (only possible through direct ECS edits).
                break;
            }
            cursor = self.parent(c);
        }
        true
    }

    /// Activates (removes [`Inactive`]) or deactivates (adds it) an entity.
    /// Descendants follow unless they are themselves marked inactive.
    pub fn set_active(&mut self, id: EntityId, active: bool) -> Result<(), WorldError> {
        if !self.contains(id) {
            return Err(WorldError::NoSuchEntity(id));
        }
        if active {
            self.remove::<Inactive>(id);
            Ok(())
        } else {
            self.insert(id, Inactive {})
        }
    }

    /// Every entity that is not active in the hierarchy (inactive entities
    /// and all their descendants). Cheap when nothing is inactive, so
    /// per-frame systems call it once and filter against the set.
    pub fn inactive_entities(&self) -> HashSet<EntityId> {
        let mut stack: Vec<EntityId> = self
            .ecs()
            .query::<(&Uid, &Inactive)>()
            .iter()
            .map(|(u, _)| u.0)
            .collect();
        if stack.is_empty() {
            return HashSet::new();
        }
        let mut children: HashMap<EntityId, Vec<EntityId>> = HashMap::new();
        for (u, p) in self.ecs().query::<(&Uid, &Parent)>().iter() {
            children.entry(p.0).or_default().push(u.0);
        }
        let mut out = HashSet::new();
        while let Some(id) = stack.pop() {
            if out.insert(id)
                && let Some(kids) = children.get(&id)
            {
                stack.extend(kids.iter().copied());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ComponentKind;

    #[test]
    fn subtree_activation() {
        let mut w = World::new();
        let root = w.spawn_named("root");
        let child = w.spawn_named("child");
        let grandchild = w.spawn_named("grandchild");
        let other = w.spawn_named("other");
        w.set_parent(child, Some(root)).unwrap();
        w.set_parent(grandchild, Some(child)).unwrap();
        assert!(w.inactive_entities().is_empty());
        assert!(w.is_active(grandchild));

        w.set_active(root, false).unwrap();
        assert!(!w.is_active(root) && !w.is_active(child) && !w.is_active(grandchild));
        assert!(w.is_active(other));
        assert!(w.is_inactive_self(root) && !w.is_inactive_self(child));
        assert_eq!(
            w.inactive_entities(),
            HashSet::from([root, child, grandchild])
        );

        // A child marked inactive itself stays inactive when the parent
        // comes back.
        w.set_active(child, false).unwrap();
        w.set_active(root, true).unwrap();
        assert!(w.is_active(root));
        assert!(!w.is_active(child) && !w.is_active(grandchild));
        w.set_active(child, true).unwrap();
        assert!(w.is_active(grandchild));
        w.set_active(child, true).unwrap();

        assert!(!w.is_active(EntityId(999)));
        assert_eq!(
            w.set_active(EntityId(999), false),
            Err(WorldError::NoSuchEntity(EntityId(999)))
        );
    }

    #[test]
    fn reflected_like_any_component() {
        let mut w = World::new();
        let e = w.spawn();
        let kind = ComponentKind::from_name("inactive").unwrap();
        w.set_component_json(e, kind, serde_json::json!({}))
            .unwrap();
        assert!(!w.is_active(e));
        let record = w.record(e).unwrap();
        assert_eq!(record.inactive, Some(Inactive {}));
        w.remove_component(e, kind).unwrap();
        assert!(w.is_active(e));
        let text = ron::to_string(&record).unwrap();
        let back: crate::world::EntityRecord = ron::from_str(&text).unwrap();
        assert_eq!(back.inactive, Some(Inactive {}));
    }
}
