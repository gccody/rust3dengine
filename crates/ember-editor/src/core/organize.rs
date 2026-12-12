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

/// Position of every entity in the fully expanded hierarchy (depth first,
/// in sibling order).
pub fn display_order(world: &World) -> std::collections::HashMap<EntityId, usize> {
    let mut out = std::collections::HashMap::new();
    let mut stack: Vec<EntityId> = world.roots_ordered();
    stack.reverse();
    while let Some(e) = stack.pop() {
        out.insert(e, out.len());
        let mut kids = world.children_ordered(e);
        kids.reverse();
        stack.extend(kids);
    }
    out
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
    /// first entity's parent, picked as one object in the scene view
    /// ([`ember_runtime::core::EditorFlags::select_as_group`]). Entities
    /// keep their world transforms. Returns the group (one undo step).
    pub fn group_entities(&mut self, ids: &[EntityId], name: &str) -> EditorResult<EntityId> {
        self.group_entities_on_grid(ids, name, 0.0)
    }

    /// [`EditorCore::group_entities`] with the group's pivot rounded to
    /// multiples of `step` in its parent's space (the move snap step: with
    /// snapping on, Ctrl+G puts the pivot on the grid, so pieces placed on
    /// the grid keep on-grid positions inside the group). `step` 0 (or not
    /// finite) leaves the pivot at the centre.
    pub fn group_entities_on_grid(
        &mut self,
        ids: &[EntityId],
        name: &str,
        step: f32,
    ) -> EditorResult<EntityId> {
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
        // The group is a pure translation in the parent's space (no
        // rotation, unit scale): siblings moving into it keep their exact
        // local rotation and scale, shifted by the group's offset, so a
        // rotated, non-uniformly scaled parent cannot shear them.
        let offset = match parent {
            Some(p) => world
                .live_global_transform(p)
                .0
                .inverse()
                .transform_point3(center),
            None => center,
        };
        let offset = if offset.is_finite() {
            offset
        } else {
            Vec3::ZERO
        };
        let offset = if step.is_finite() && step > 0.0 {
            (offset / step).round() * step
        } else {
            offset
        };
        // The group takes the place of the first grouped sibling.
        let siblings = match parent {
            Some(p) => world.children_ordered(p),
            None => world.roots_ordered(),
        };
        let at = siblings.iter().take_while(|s| !all.contains(s)).count();
        self.check_prefab_structure(&roots, None)?;
        self.edit(&format!("Group {}", roots.len()), |w, _| {
            let g = w.spawn_named(name);
            w.insert(g, Transform::from_translation(offset))
                .map_err(|e| invalid(e.to_string()))?;
            // A group is picked as one object in the scene view (click
            // again for a part), like a group in a 3D package.
            w.insert(
                g,
                ember_runtime::core::EditorFlags {
                    select_as_group: true,
                    ..Default::default()
                },
            )
            .map_err(|e| invalid(e.to_string()))?;
            if let Some(p) = parent {
                w.set_parent(g, Some(p))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            for &id in &roots {
                if w.parent(id) == parent {
                    let mut t = w.get::<Transform>(id).map(|t| *t).unwrap_or_default();
                    t.translation -= offset;
                    w.set_parent(id, Some(g))
                        .map_err(|e| invalid(e.to_string()))?;
                    w.insert(id, t).map_err(|e| invalid(e.to_string()))?;
                } else {
                    w.set_parent_keep_world(id, Some(g))
                        .map_err(|e| invalid(e.to_string()))?;
                }
            }
            w.move_sibling(g, parent, at)
                .map_err(|e| invalid(e.to_string()))?;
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
    fn a_group_on_the_grid_keeps_its_pieces_on_the_grid() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let at = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 0.5, 0.0),
            Vec3::new(1.0, 0.0, 2.5),
        ];
        let ids: Vec<EntityId> = at
            .iter()
            .enumerate()
            .map(|(i, &p)| {
                core.create_entity(&format!("P{i}"), None, Some(Transform::from_translation(p)))
                    .unwrap()
            })
            .collect();
        let g = core.group_entities_on_grid(&ids, "G", 0.5).unwrap();
        let w = core.active_world();
        let on_grid = |v: Vec3| (v / 0.5 - (v / 0.5).round()).abs().max_element() < 1e-4;
        let pivot = w.get::<Transform>(g).unwrap().translation;
        assert!(on_grid(pivot), "pivot {pivot}");
        for (&id, &p) in ids.iter().zip(&at) {
            let local = w.get::<Transform>(id).unwrap().translation;
            assert!(on_grid(local), "{local}");
            assert!((w.live_global_transform(id).translation() - p).length() < 1e-4);
        }
        // Without a step the pivot is the plain centre (1/3 here).
        core.undo().unwrap();
        let g = core.group_entities(&ids, "G").unwrap();
        let pivot = core.active_world().get::<Transform>(g).unwrap().translation;
        assert!((pivot.x - 1.0 / 3.0).abs() < 1e-4, "{pivot}");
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

    #[test]
    fn grouping_under_a_rotated_non_uniform_parent_keeps_world_transforms() {
        use ember_runtime::core::glam::Quat;
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let parent = core
            .create_entity(
                "Parent",
                None,
                Some(Transform {
                    translation: Vec3::new(1.0, 2.0, 3.0),
                    rotation: Quat::from_rotation_y(0.7),
                    scale: Vec3::new(2.0, 0.5, 3.0),
                }),
            )
            .unwrap();
        let first = core.create_entity("First", Some(parent), None).unwrap();
        let a = core
            .create_entity(
                "A",
                Some(parent),
                Some(Transform {
                    translation: Vec3::new(1.0, 0.0, 0.0),
                    rotation: Quat::from_rotation_x(0.4) * Quat::from_rotation_z(0.3),
                    scale: Vec3::new(1.0, 2.0, 1.0),
                }),
            )
            .unwrap();
        let b = core
            .create_entity(
                "B",
                Some(parent),
                Some(Transform::from_translation(Vec3::new(-1.0, 1.0, 2.0))),
            )
            .unwrap();
        let last = core.create_entity("Last", Some(parent), None).unwrap();
        let before: Vec<_> = [a, b]
            .iter()
            .map(|&e| core.active_world().live_global_transform(e).0)
            .collect();
        let local_a = *core.active_world().get::<Transform>(a).unwrap();
        let g = core.group_entities(&[a, b], "G").unwrap();
        let w = core.active_world();
        for (e, m) in [a, b].iter().zip(&before) {
            let now = w.live_global_transform(*e).0;
            assert!(
                now.matrix3.abs_diff_eq(m.matrix3, 1e-4)
                    && now.translation.abs_diff_eq(m.translation, 1e-4),
                "{e}: {now:?} vs {m:?}"
            );
        }
        // Exact local rotation and scale, translation shifted.
        let gt = *w.get::<Transform>(g).unwrap();
        assert_eq!(gt.rotation, Quat::IDENTITY);
        assert_eq!(gt.scale, Vec3::ONE);
        let la = *w.get::<Transform>(a).unwrap();
        assert_eq!(la.rotation, local_a.rotation);
        assert_eq!(la.scale, local_a.scale);
        // The group sits where the selection was among its siblings.
        assert_eq!(w.children_ordered(parent), vec![first, g, last]);
        assert_eq!(w.children_ordered(g), vec![a, b]);
    }
}
