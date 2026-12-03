//! Hierarchy organisation shared by the GUI and RPC: grouping entities
//! under a new parent, and unique names for placed instances.
//!
//! Grouping places the new parent at the centre of the grouped entities'
//! *current* world positions, computed from their local transforms (not
//! from the cached `GlobalTransform`s, which lag behind edits made since
//! the last frame and do not exist yet for freshly created entities — which
//! put groups at the origin).

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EntityId, Transform, World};

use super::{EditorCore, EditorResult, invalid};

/// The name for a new instance called `base` in `world`: `base` itself
/// when no entity uses it yet, otherwise `base (2)`, `base (3)`, …
pub fn unique_instance_name(world: &World, base: &str) -> String {
    let taken = world.entities().into_iter().any(|e| world.name(e) == base);
    if taken {
        super::unique_copy_name(world, base)
    } else {
        base.to_string()
    }
}

/// The centre of the entities' current world positions.
pub fn selection_center(world: &World, ids: &[EntityId]) -> Option<Vec3> {
    if ids.is_empty() {
        return None;
    }
    let sum: Vec3 = ids
        .iter()
        .map(|&id| world.live_global_transform(id).translation())
        .sum();
    Some(sum / ids.len() as f32)
}

impl EditorCore {
    /// Groups the subtrees rooted at `ids` under a new entity called `name`,
    /// placed at the centre of their current world positions and under the
    /// first entity's parent. Entities keep their world transforms. Returns
    /// the group (one undo step).
    pub fn group_entities(&mut self, ids: &[EntityId], name: &str) -> EditorResult<EntityId> {
        let world = self.active_world();
        let mut all = std::collections::BTreeSet::new();
        for &id in ids {
            if !world.contains(id) {
                return Err(invalid(format!("entity {id} does not exist")));
            }
            all.insert(id);
        }
        // Entities whose ancestor is grouped too move with it.
        let mut roots: Vec<EntityId> = all.iter().copied().collect();
        roots.retain(|&id| {
            let mut p = world.parent(id);
            while let Some(pid) = p {
                if all.contains(&pid) {
                    return false;
                }
                p = world.parent(pid);
            }
            true
        });
        roots.sort();
        let Some(center) = selection_center(world, &roots) else {
            return Err(invalid("nothing to group"));
        };
        let name = name.trim();
        let name = if name.is_empty() { "Group" } else { name };
        let parent = world.parent(roots[0]);
        self.check_prefab_structure(&roots, None)?;
        self.edit(&format!("Group {}", roots.len()), |w, _| {
            let g = w.spawn_named(name);
            w.insert(g, Transform::from_translation(center))
                .map_err(|e| invalid(e.to_string()))?;
            if let Some(p) = parent {
                w.set_parent_keep_world(g, Some(p))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            for &id in &roots {
                w.set_parent_keep_world(id, Some(g))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            w.refresh_global_transform(g);
            Ok(g)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names_are_unique() {
        let mut w = World::new();
        assert_eq!(unique_instance_name(&w, "Crate"), "Crate");
        w.spawn_named("Crate");
        assert_eq!(unique_instance_name(&w, "Crate"), "Crate (2)");
        w.spawn_named("Crate (2)");
        assert_eq!(unique_instance_name(&w, "Crate"), "Crate (3)");
    }

    #[test]
    fn groups_sit_at_the_selection_centre_even_before_a_frame_ran() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let holder = core
            .create_entity(
                "Holder",
                None,
                Some(Transform::from_translation(Vec3::new(0.0, 0.0, 10.0))),
            )
            .unwrap();
        let a = core
            .create_entity(
                "A",
                Some(holder),
                Some(Transform::from_translation(Vec3::new(2.0, 0.0, 0.0))),
            )
            .unwrap();
        let b = core
            .create_entity(
                "B",
                Some(holder),
                Some(Transform::from_translation(Vec3::new(4.0, 2.0, 0.0))),
            )
            .unwrap();
        // Moved after creation: cached global transforms are stale now.
        core.edit("move", |w, _| {
            w.insert(b, Transform::from_translation(Vec3::new(6.0, 2.0, 0.0)))
                .unwrap();
            Ok(())
        })
        .unwrap();
        let g = core.group_entities(&[b, a, a], "  ").unwrap();
        let w = core.active_world();
        assert_eq!(w.name(g), "Group");
        assert_eq!(w.parent(g), Some(holder));
        let gp = w.live_global_transform(g).translation();
        assert!((gp - Vec3::new(4.0, 1.0, 10.0)).length() < 1e-4, "{gp}");
        assert_eq!(w.parent(a), Some(g));
        assert_eq!(w.parent(b), Some(g));
        // World positions are kept.
        let ap = w.live_global_transform(a).translation();
        assert!((ap - Vec3::new(2.0, 0.0, 10.0)).length() < 1e-4, "{ap}");
        // One undo step.
        core.undo().unwrap();
        assert!(!core.active_world().contains(g));
        assert_eq!(core.active_world().parent(a), Some(holder));

        assert!(core.group_entities(&[], "G").is_err());
        assert!(core.group_entities(&[EntityId(999_999)], "G").is_err());
    }

    #[test]
    fn grouping_a_parent_and_its_child_keeps_the_child_under_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let p = core.create_entity("P", None, None).unwrap();
        let c = core.create_entity("C", Some(p), None).unwrap();
        let g = core.group_entities(&[p, c], "G").unwrap();
        assert_eq!(core.active_world().parent(p), Some(g));
        assert_eq!(core.active_world().parent(c), Some(p));
    }
}
