//! Editor-only organisation of a scene: hierarchy folders, locked
//! (unpickable) objects and objects a click selects as a whole.
//!
//! Real levels have hundreds of objects. Designers organise them in
//! folders that must not move anything (Unreal's Outliner folders), lock
//! the floor and the walls so a click in the scene view goes through them
//! to the prop on top (Unity's scene picking toggle), and decide which
//! groups a click picks as a whole (an imported model, a prefab instance,
//! a group made with Ctrl+G) and which are plain parents whose parts are
//! picked directly.
//!
//! The flags are a regular component, so they are saved in scenes and
//! prefabs, undoable and editable over RPC like everything else. The game
//! ignores them: a folder is an empty entity with the identity transform,
//! so it changes nothing about the objects inside it.

use serde::{Deserialize, Serialize};

use crate::{EntityId, World};

/// Editor-only flags of an entity (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorFlags {
    /// A hierarchy folder: it only organises. It keeps the identity
    /// transform and lives at the scene root or inside another folder, so
    /// the objects inside keep their world placement.
    pub folder: bool,
    /// Locked: neither this entity nor anything under it can be picked or
    /// box-selected in the scene view (the hierarchy still selects it).
    pub locked: bool,
    /// A click in the scene view on one of its parts selects this entity
    /// first (click again for the part), like a prefab instance.
    pub select_as_group: bool,
}

impl EditorFlags {
    /// Flags of a new folder.
    pub const FOLDER: EditorFlags = EditorFlags {
        folder: true,
        locked: false,
        select_as_group: false,
    };

    /// Are all flags off (the component can be removed)?
    pub fn is_empty(&self) -> bool {
        *self == EditorFlags::default()
    }
}

impl World {
    /// The entity's editor flags (all off when it has none).
    pub fn editor_flags(&self, id: EntityId) -> EditorFlags {
        self.get::<EditorFlags>(id).map(|f| *f).unwrap_or_default()
    }

    /// Is the entity a hierarchy folder?
    pub fn is_folder(&self, id: EntityId) -> bool {
        self.editor_flags(id).folder
    }

    /// Is the entity, or one of its ancestors, locked against picking in
    /// the scene view?
    pub fn is_pick_locked(&self, id: EntityId) -> bool {
        let mut p = Some(id);
        let mut guard = 0;
        while let Some(e) = p {
            if self.editor_flags(e).locked {
                return true;
            }
            guard += 1;
            if guard > 10_000 {
                break;
            }
            p = self.parent(e);
        }
        false
    }

    /// May `parent` hold a folder? Only the scene root (`None`) and other
    /// folders can: a folder under a moving object would move its contents.
    pub fn may_hold_folder(&self, parent: Option<EntityId>) -> bool {
        parent.is_none_or(|p| self.is_folder(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_default_off_and_locks_reach_descendants() {
        let mut w = World::new();
        let a = w.spawn_named("A");
        let b = w.spawn_named("B");
        w.set_parent(b, Some(a)).unwrap();
        assert!(w.editor_flags(a).is_empty());
        assert!(!w.is_pick_locked(b));
        w.insert(
            a,
            EditorFlags {
                locked: true,
                ..EditorFlags::default()
            },
        )
        .unwrap();
        assert!(w.is_pick_locked(a) && w.is_pick_locked(b));
        assert!(!w.is_folder(a));
        assert!(w.may_hold_folder(None));
        assert!(!w.may_hold_folder(Some(a)));
        w.insert(a, EditorFlags::FOLDER).unwrap();
        assert!(w.is_folder(a) && w.may_hold_folder(Some(a)));
        // Older scenes without the field still load.
        let f: EditorFlags = ron::from_str("(folder: true)").unwrap();
        assert_eq!(f, EditorFlags::FOLDER);
    }
}
