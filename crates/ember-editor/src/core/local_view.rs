//! Local view: the scene view shows only a few objects (Blender's Local View, Unity's
//! Isolation, Maya's Isolate Select), for lighting or modelling one prop without the level
//! around it in the way.
//!
//! A lighting artist asked for a way to look at one asset under the scene's lighting
//! without hiding half the level by hand (the hierarchy's eye changes the scene, is undone
//! with it and is easy to forget to switch back). Local view is view state, like the
//! camera: it never touches the scene, takes no undo step and is not saved. The isolated
//! objects and everything under them are drawn; every light still lights them, the sky
//! and exposure stay, and picking, box selection and framing see only them. Entering it
//! frames the isolated objects; leaving it puts the camera back where it was. Opening
//! another scene leaves it, and so does deleting everything it showed.

use std::collections::BTreeSet;

use ember_runtime::core::{EntityId, IdSet, World};

use super::{EditorCore, EditorError, EditorResult};
use crate::camera::EditorCamera;

/// The scene view's local view: what it isolates and where the camera was before.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalView {
    /// The isolated entities (as chosen; their descendants are shown too).
    roots: BTreeSet<EntityId>,
    /// The world the entities belong to ([`World::generation`]): another scene ends it.
    generation: u64,
    /// The editor camera when the local view began, restored when it ends.
    camera: EditorCamera,
}

impl LocalView {
    /// The isolated entities as chosen.
    #[must_use]
    pub fn roots(&self) -> &BTreeSet<EntityId> {
        &self.roots
    }
}

/// The entities a local view of `roots` shows in `world`: each root that still exists and
/// everything under it.
#[must_use]
pub fn shown_entities(world: &World, roots: &BTreeSet<EntityId>) -> IdSet {
    let mut shown = IdSet::default();
    for &root in roots {
        if world.contains(root) {
            shown.insert(root);
            shown.extend(world.descendants(root));
        }
    }
    shown
}

impl EditorCore {
    /// Isolates `ids` in the scene view (see the module docs): only they and their
    /// descendants are drawn and can be picked until [`Self::leave_local_view`]. Replaces
    /// an isolation already on (keeping the camera it saved). Returns how many entities
    /// the view now shows. Not an undo step.
    pub fn enter_local_view(&mut self, ids: &[EntityId]) -> EditorResult<usize> {
        if self.play.is_some() {
            return Err(EditorError::Invalid(
                "local view is for editing: stop the game first".into(),
            ));
        }
        let world = &self.world;
        let roots: BTreeSet<EntityId> = ids
            .iter()
            .copied()
            .filter(|&id| world.contains(id))
            .collect();
        if roots.is_empty() {
            return Err(EditorError::Invalid(
                "nothing to isolate: select one or more objects first".into(),
            ));
        }
        let camera = self
            .local_view
            .as_ref()
            .filter(|v| v.generation == world.generation())
            .map_or(self.editor_camera, |v| v.camera);
        let shown = shown_entities(world, &roots).len();
        self.local_view = Some(LocalView {
            roots,
            generation: world.generation(),
            camera,
        });
        Ok(shown)
    }

    /// Ends the local view and puts the camera back where it was when it began. Returns
    /// whether one was on.
    pub fn leave_local_view(&mut self) -> bool {
        match self.local_view.take() {
            Some(v) => {
                if v.generation == self.world.generation() {
                    self.editor_camera = v.camera;
                }
                true
            }
            None => false,
        }
    }

    /// The local view in force, if any: it ends by itself once another scene is open or
    /// none of its entities is left.
    #[must_use]
    pub fn local_view(&self) -> Option<&LocalView> {
        self.local_view.as_ref().filter(|v| {
            self.play.is_none()
                && v.generation == self.world.generation()
                && v.roots.iter().any(|&id| self.world.contains(id))
        })
    }

    /// The editor camera outside the local view: the one leaving it goes back to, else the
    /// current one. The session saves this, so the next start does not open on a close-up
    /// of an isolated prop without the local view around it.
    #[must_use]
    pub fn camera_outside_local_view(&self) -> EditorCamera {
        self.local_view().map_or(self.editor_camera, |v| v.camera)
    }

    /// What the scene view draws while a local view is on (`None`: everything).
    #[must_use]
    pub fn local_view_entities(&self) -> Option<IdSet> {
        self.local_view()
            .map(|v| shown_entities(&self.world, &v.roots))
    }

    /// Whether entity `id` can be seen (and picked) in the scene view: always, unless a
    /// local view leaves it out.
    #[must_use]
    pub fn shown_in_local_view(&self, id: EntityId) -> bool {
        match self.local_view() {
            None => true,
            Some(v) => {
                let mut at = Some(id);
                // The entity or one of its ancestors is isolated (bounded by the depth
                // of the hierarchy; a cycle cannot exist in a world).
                for _ in 0..4096 {
                    match at {
                        Some(e) if v.roots.contains(&e) => return true,
                        Some(e) => at = self.world.parent(e),
                        None => return false,
                    }
                }
                false
            }
        }
    }

    /// Drops a local view that no longer applies (another scene, its entities gone, play
    /// started), so the GUI's state matches [`Self::local_view`].
    pub fn prune_local_view(&mut self) {
        if self.local_view.is_some() && self.local_view().is_none() {
            let stale = self.local_view.take();
            // The camera goes back only within the same scene.
            if let Some(v) = stale
                && v.generation == self.world.generation()
                && self.play.is_none()
            {
                self.editor_camera = v.camera;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{MeshRenderer, Parent};

    fn core() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    /// Isolating shows the chosen objects and their children, takes no undo step, and
    /// leaving puts the camera back.
    #[test]
    fn a_local_view_shows_the_chosen_subtrees_and_leaves_the_scene_alone() {
        let (_dir, mut core) = core();
        let (table, cup, chair) = {
            let w = &mut core.world;
            let table = w.spawn_named("Table");
            let cup = w.spawn_named("Cup");
            w.insert(cup, Parent(table)).unwrap();
            let chair = w.spawn_named("Chair");
            for id in [table, cup, chair] {
                w.insert(id, MeshRenderer::default()).unwrap();
            }
            (table, cup, chair)
        };
        let undo = core.history.undo_label().map(str::to_owned);
        let before = core.editor_camera;
        assert!(
            core.shown_in_local_view(chair),
            "everything without a local view"
        );
        assert_eq!(
            core.enter_local_view(&[table]).unwrap(),
            2,
            "the table and its cup"
        );
        let shown = core.local_view_entities().unwrap();
        assert!(shown.contains(&table) && shown.contains(&cup) && !shown.contains(&chair));
        assert!(core.shown_in_local_view(cup));
        assert!(!core.shown_in_local_view(chair));
        assert_eq!(
            core.history.undo_label().map(str::to_owned),
            undo,
            "no undo step"
        );
        assert!(!core.dirty);

        core.editor_camera.distance = 1.5;
        assert_eq!(
            core.camera_outside_local_view(),
            before,
            "what a session saves"
        );
        // Isolating something else keeps the camera to go back to.
        assert_eq!(core.enter_local_view(&[chair]).unwrap(), 1);
        assert!(core.leave_local_view());
        assert_eq!(core.editor_camera, before, "the camera is back");
        assert!(core.local_view().is_none());
        assert!(!core.leave_local_view(), "nothing to leave");
    }

    /// Nothing to isolate is an error; deleting what was isolated or opening another
    /// scene ends the local view.
    #[test]
    fn a_local_view_ends_when_its_objects_or_its_scene_go() {
        let (_dir, mut core) = core();
        assert!(core.enter_local_view(&[]).is_err());
        assert!(core.enter_local_view(&[EntityId(9999)]).is_err());
        let lamp = core.world.spawn_named("Lamp");
        core.enter_local_view(&[lamp]).unwrap();
        assert!(core.local_view().is_some());
        core.world.despawn(lamp).unwrap();
        assert!(core.local_view().is_none(), "nothing of it is left");
        core.prune_local_view();
        assert!(core.local_view.is_none());

        let lamp = core.world.spawn_named("Lamp");
        core.enter_local_view(&[lamp]).unwrap();
        core.world.clear();
        assert!(core.local_view().is_none(), "another scene");
    }
}
