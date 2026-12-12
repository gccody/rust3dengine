//! Hierarchy folders: editor-only organisation that never moves anything
//! (Unreal's Outliner folders).
//!
//! A folder is an entity with [`EditorFlags::folder`] set and the identity
//! transform, at the scene root or inside another folder, so whatever is
//! put into it keeps its world placement and the game never sees a
//! difference. Two rules keep it that way whichever path an edit takes
//! (inspector, gizmo, RPC, undo of something else), checked after every
//! edit by [`settle`]:
//!
//! * a folder that was moved, turned or scaled hands that change to its
//!   children (moving a folder moves what is in it) and returns to the
//!   identity;
//! * a folder may not be put under an object that is not a folder (it
//!   would move with it): such an edit fails.

use ember_runtime::core::{EditorFlags, EntityId, Name, Transform, World};

use super::placement::Nest;
use super::{EditorCore, EditorResult, invalid};

/// Applies the folder rules (see the module docs) after an edit. Returns
/// whether anything was changed, or the message of a broken rule.
pub fn settle(world: &mut World) -> Result<bool, String> {
    let mut folders: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter(|&e| world.is_folder(e))
        .collect();
    folders.sort();
    for &f in &folders {
        if let Some(p) = world.parent(f)
            && !world.is_folder(p)
        {
            return Err(format!(
                "`{}` is a folder: folders can only be at the scene root or inside other folders (an object would carry it along)",
                world.name(f)
            ));
        }
    }
    let mut changed = false;
    for f in folders {
        let t = world.get::<Transform>(f).map(|t| *t);
        let moved = t.is_some_and(|t| t != Transform::IDENTITY);
        if !moved && t.is_some() {
            continue;
        }
        let affine = t.unwrap_or_default().to_affine();
        for c in world.children(f) {
            let local = world.get::<Transform>(c).map(|t| *t).unwrap_or_default();
            let baked = Transform::from_affine(&(affine * local.to_affine()));
            if baked.translation.is_finite() && baked.scale.is_finite() {
                world.insert(c, baked).map_err(|e| e.to_string())?;
            }
        }
        world
            .insert(f, Transform::IDENTITY)
            .map_err(|e| e.to_string())?;
        changed = true;
    }
    Ok(changed)
}

impl EditorCore {
    /// Creates a hierarchy folder called `name` (a unique "Folder" when
    /// empty) at `parent` (the scene root or another folder) and moves
    /// `contents` into it, keeping their world placement (Unreal's "Create
    /// Folder" with actors selected). One undo step; returns the folder.
    pub fn create_scene_folder(
        &mut self,
        name: &str,
        parent: Option<EntityId>,
        contents: &[EntityId],
    ) -> EditorResult<EntityId> {
        if self.is_playing() {
            return Err(invalid("stop the game to organise the hierarchy"));
        }
        let world = self.active_world();
        if let Some(p) = parent {
            if !world.contains(p) {
                return Err(invalid(format!("entity {p} does not exist")));
            }
            if !world.is_folder(p) {
                return Err(invalid(format!(
                    "`{}` is not a folder: folders go at the scene root or inside other folders",
                    world.name(p)
                )));
            }
        }
        for &c in contents {
            if !world.contains(c) {
                return Err(invalid(format!("entity {c} does not exist")));
            }
        }
        // Only the outermost of the given entities move (children follow).
        let set: std::collections::BTreeSet<EntityId> = contents.iter().copied().collect();
        let mut roots: Vec<EntityId> = set
            .iter()
            .copied()
            .filter(|&c| {
                let mut p = world.parent(c);
                while let Some(x) = p {
                    if set.contains(&x) {
                        return false;
                    }
                    p = world.parent(x);
                }
                true
            })
            .collect();
        let order = super::organize::display_order(world);
        roots.sort_by_key(|e| order.get(e).copied().unwrap_or(usize::MAX));
        self.check_prefab_structure(&roots, None)?;
        let trimmed = name.trim();
        let name = if trimmed.is_empty() {
            super::organize::unique_instance_name(world, "Folder")
        } else {
            trimmed.chars().take(200).collect()
        };
        let label = if roots.is_empty() {
            "Create Folder".to_string()
        } else {
            format!("Move {} into Folder", roots.len())
        };
        self.edit(&label, |w, _| {
            let f = w.spawn();
            w.insert(f, Name(name.clone()))
                .and_then(|_| w.insert(f, Transform::IDENTITY))
                .and_then(|_| w.insert(f, EditorFlags::FOLDER))
                .map_err(|e| invalid(e.to_string()))?;
            super::placement::apply_nest(
                w,
                f,
                Nest {
                    parent,
                    index: None,
                },
            )
            .map_err(|e| invalid(e.to_string()))?;
            for &c in &roots {
                w.set_parent_keep_world(c, Some(f))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            Ok(f)
        })
    }

    /// Sets editor flags of entities through `f` (lock, select as group),
    /// as one undo step labelled `label`. Folders cannot stop being
    /// folders this way.
    pub fn set_editor_flags(
        &mut self,
        ids: &[EntityId],
        label: &str,
        f: impl Fn(&mut EditorFlags),
    ) -> EditorResult<()> {
        for &id in ids {
            if !self.active_world().contains(id) {
                return Err(invalid(format!("entity {id} does not exist")));
            }
        }
        self.edit(label, |w, _| {
            for &id in ids {
                let before = w.editor_flags(id);
                let mut flags = before;
                f(&mut flags);
                flags.folder = before.folder;
                if flags.is_empty() {
                    let _ = w.remove::<EditorFlags>(id);
                } else if flags != before || !w.has::<EditorFlags>(id) {
                    w.insert(id, flags).map_err(|e| invalid(e.to_string()))?;
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use ember_runtime::core::glam::{Quat, Vec3};

    use super::*;

    fn core() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    fn pos(core: &EditorCore, id: EntityId) -> Vec3 {
        core.active_world().live_global_transform(id).translation()
    }

    #[test]
    fn folders_organise_without_moving_anything() {
        let (_d, mut core) = core();
        let holder = core
            .create_entity(
                "Holder",
                None,
                Some(
                    Transform::from_translation(Vec3::new(0.0, 0.0, 10.0))
                        .with_rotation(Quat::from_rotation_y(1.0)),
                ),
            )
            .unwrap();
        let a = core
            .create_entity(
                "A",
                Some(holder),
                Some(Transform::from_translation(Vec3::X * 2.0)),
            )
            .unwrap();
        let b = core
            .create_entity("B", None, Some(Transform::from_translation(Vec3::Y)))
            .unwrap();
        let (pa, pb) = (pos(&core, a), pos(&core, b));
        let f = core.create_scene_folder("", None, &[a, b]).unwrap();
        let w = core.active_world();
        assert_eq!(w.name(f), "Folder");
        assert!(w.is_folder(f));
        assert_eq!(w.parent(a), Some(f));
        assert_eq!(w.parent(b), Some(f));
        assert!((pos(&core, a) - pa).length() < 1e-4);
        assert!((pos(&core, b) - pb).length() < 1e-4);
        // One undo step.
        core.undo().unwrap();
        assert!(!core.active_world().contains(f));
        assert_eq!(core.active_world().parent(a), Some(holder));
        core.redo().unwrap();
        // Moving the folder moves its contents; the folder stays put.
        core.edit("Move", |w, _| {
            w.insert(f, Transform::from_translation(Vec3::new(5.0, 0.0, 0.0)))
                .unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(
            *core.active_world().get::<Transform>(f).unwrap(),
            Transform::IDENTITY
        );
        assert!((pos(&core, b) - (pb + Vec3::X * 5.0)).length() < 1e-4);
        // A long edit (a gizmo drag) too.
        core.begin_edit("Drag");
        core.active_world_mut()
            .insert(f, Transform::from_translation(Vec3::Z))
            .unwrap();
        core.end_edit();
        assert_eq!(
            *core.active_world().get::<Transform>(f).unwrap(),
            Transform::IDENTITY
        );
        assert!((pos(&core, b) - (pb + Vec3::new(5.0, 0.0, 1.0))).length() < 1e-4);
        // Folders nest in folders, never in objects.
        let inner = core.create_scene_folder("Inner", Some(f), &[]).unwrap();
        assert_eq!(core.active_world().parent(inner), Some(f));
        assert!(core.create_scene_folder("X", Some(holder), &[]).is_err());
        assert!(core.move_entities(&[inner], Some(holder), None).is_err());
        assert_eq!(core.active_world().parent(inner), Some(f), "rolled back");
        assert!(
            core.create_scene_folder("X", Some(EntityId(999_999)), &[])
                .is_err()
        );
    }

    #[test]
    fn editor_flags_toggle_as_one_undo_step() {
        let (_d, mut core) = core();
        let a = core.create_entity("A", None, None).unwrap();
        let b = core.create_entity("B", None, None).unwrap();
        core.set_editor_flags(&[a, b], "Lock", |f| f.locked = true)
            .unwrap();
        assert!(core.active_world().is_pick_locked(a));
        assert!(core.active_world().is_pick_locked(b));
        core.set_editor_flags(&[a], "Unlock", |f| f.locked = false)
            .unwrap();
        assert!(
            !core.active_world().has::<EditorFlags>(a),
            "no empty component left"
        );
        core.undo().unwrap();
        assert!(core.active_world().is_pick_locked(a));
        core.undo().unwrap();
        assert!(!core.active_world().is_pick_locked(b));
        // A folder stays a folder.
        let f = core.create_scene_folder("F", None, &[]).unwrap();
        core.set_editor_flags(&[f], "x", |fl| *fl = EditorFlags::default())
            .unwrap();
        assert!(core.active_world().is_folder(f));
    }
}
