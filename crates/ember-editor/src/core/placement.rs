//! Where new pieces go in the hierarchy, and placing prefabs and blockout
//! pieces there.
//!
//! New objects from the Create menus and the Place bar go to the end of
//! the scene root, as in Unity and Unreal, under a numbered name; the
//! editor selects them and scrolls the hierarchy to them, so they are
//! never hunted for. Putting them next to the selection instead surprised
//! users (a new light landed inside the crate they had selected, and
//! stamping prefabs shuffled the siblings around the selection). The
//! hierarchy's **Create child** menu still creates under an object.
//!
//! A hierarchy folder can be made the *active folder* (Blender's active
//! collection, Unreal's current folder): clicking a folder makes it
//! active, and from then on every new object (Create menus, the Place bar,
//! prefabs, models and Starter Content dropped into the scene view) goes
//! into it until another folder is clicked or it is cleared, however the
//! selection changes in between. Users building a level one area at a time
//! fill that area's folder without dragging every piece in afterwards.
//! Without an active folder a selected folder still receives new objects.
//! [`nest_for`] (beside an object, inside a group) remains for
//! automation (`level.place_prefab` with `beside`).

use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::prefab::membership_of;
use ember_runtime::core::{BlockoutShape, ComponentKind, EntityId, Transform, World, WorldError};

use super::{EditorCore, EditorResult, invalid};
use crate::snapping::{drop_placement, turned_local_rotation};

/// Where a new object goes in the hierarchy: under `parent` (the root list
/// when `None`), at sibling position `index` (the end when `None`). The
/// object keeps its world placement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Nest {
    /// The new object's parent.
    pub parent: Option<EntityId>,
    /// Its position among the parent's children.
    pub index: Option<usize>,
}

impl Nest {
    /// The end of the root list.
    pub const ROOT: Nest = Nest {
        parent: None,
        index: None,
    };
}

/// Components a plain container (a group, a "Level" folder) may have.
const GROUP_KINDS: &[&str] = &[
    "name",
    "tags",
    "transform",
    "parent",
    "inactive",
    "sibling_order",
    "persistent",
    "editor_flags",
];

/// Is `id` a plain group new pieces may go into: active (a piece put into
/// a hidden folder would be invisible), nothing but a name, tags and an
/// unscaled transform (children of a scaled object would stretch), and
/// not part of a linked prefab instance (adding to an instance would be
/// an override of its structure).
pub fn is_group(world: &World, id: EntityId) -> bool {
    if !world.contains(id) || !world.is_active(id) || membership_of(world, id).is_some() {
        return false;
    }
    let plain = world.component_kinds(id).is_ok_and(|kinds| {
        kinds
            .iter()
            .all(|k: &ComponentKind| GROUP_KINDS.contains(&k.name()))
    });
    let unscaled = world
        .global_transform(id)
        .to_transform()
        .scale
        .abs_diff_eq(Vec3::ONE, 1e-3);
    plain && unscaled
}

/// Where a piece placed while `anchor` is selected goes: into `anchor`
/// when it is a group ([`is_group`]); otherwise right after it (or after
/// its outermost ancestor that is not a group, e.g. the stairs a selected
/// step belongs to) among the children of the group it is in; the end of
/// the root list with nothing selected.
pub fn nest_for(world: &World, anchor: Option<EntityId>) -> Nest {
    let Some(anchor) = anchor.filter(|a| world.contains(*a)) else {
        return Nest::ROOT;
    };
    if is_group(world, anchor) {
        return Nest {
            parent: Some(anchor),
            index: None,
        };
    }
    let mut after = anchor;
    let mut parent = world.parent(anchor);
    while let Some(p) = parent {
        if is_group(world, p) {
            break;
        }
        after = p;
        parent = world.parent(p);
    }
    let siblings = match parent {
        Some(p) => world.children_ordered(p),
        None => world.roots_ordered(),
    };
    Nest {
        parent,
        index: siblings.iter().position(|s| *s == after).map(|i| i + 1),
    }
}

/// Puts the freshly created `id` (a root) where `nest` says, keeping its
/// world placement.
pub fn apply_nest(world: &mut World, id: EntityId, nest: Nest) -> Result<(), WorldError> {
    if let Some(p) = nest.parent
        && world.contains(p)
    {
        world.set_parent_keep_world(id, Some(p))?;
    }
    if let Some(i) = nest.index {
        let parent = world.parent(id);
        world.move_sibling(id, parent, i)?;
    }
    world.refresh_global_transform(id);
    Ok(())
}

/// Can new objects go into `id`: an existing, shown hierarchy folder (a
/// piece put into a hidden folder would be invisible)?
fn is_target_folder(world: &World, id: EntityId) -> bool {
    world.contains(id) && world.is_folder(id) && world.is_active(id)
}

impl EditorCore {
    /// The document the active folder belongs to: the prefab open for
    /// editing, else the scene (entity ids are per document).
    fn folder_document(&self) -> String {
        self.prefab_mode()
            .map_or_else(|| self.scene_path.clone(), str::to_string)
    }

    /// The active folder new objects go into, if one is set for the edited
    /// document and is still a shown folder (a deleted or hidden one is
    /// ignored until it comes back, as after an undo).
    pub fn active_folder(&self) -> Option<EntityId> {
        let (doc, id) = self.active_folder.as_ref()?;
        (*doc == self.folder_document() && is_target_folder(self.active_world(), *id))
            .then_some(*id)
    }

    /// Makes `id` the active folder (see the module docs), or clears it
    /// (`None`: new objects go to the scene root again). Fails for an
    /// entity that is not a shown folder.
    pub fn set_active_folder(&mut self, id: Option<EntityId>) -> EditorResult<()> {
        match id {
            None => self.active_folder = None,
            Some(f) => {
                let world = self.active_world();
                if !world.contains(f) {
                    return Err(invalid(format!("entity {f} does not exist")));
                }
                if !world.is_folder(f) {
                    return Err(invalid(format!(
                        "`{}` is not a folder: only hierarchy folders can be active",
                        world.name(f)
                    )));
                }
                if !world.is_active(f) {
                    return Err(invalid(format!(
                        "`{}` is hidden: new objects in it would be invisible",
                        world.name(f)
                    )));
                }
                self.active_folder = Some((self.folder_document(), f));
            }
        }
        Ok(())
    }

    /// Where an object created or placed now goes: into the active folder,
    /// else into the selected hierarchy folder, else at the end of the
    /// scene root (see the module docs).
    pub fn placement_nest(&self) -> Nest {
        let world = self.active_world();
        let folder = self.active_folder().or_else(|| {
            self.selection
                .primary()
                .filter(|&f| is_target_folder(world, f))
        });
        match folder {
            Some(f) => Nest {
                parent: Some(f),
                index: None,
            },
            None => Nest::ROOT,
        }
    }

    /// Instantiates the prefab at `path` with its root at `position` (the
    /// prefab's own rotation and scale), nested at `nest` and named
    /// uniquely: a prefab dropped into the scene view. One undo step.
    pub fn drop_prefab_in(
        &mut self,
        path: &str,
        position: Vec3,
        nest: Nest,
    ) -> EditorResult<EntityId> {
        if !position.is_finite() {
            return Err(invalid("position must be finite"));
        }
        self.check_nest(nest)?;
        let (path, mut t, _) = self.prefab_points(path)?;
        t.translation = position;
        self.instantiate_prefab_placed(&path, t, nest)
    }

    /// Places a linked instance of the prefab at `path` resting on the
    /// surface at `point` (normal `normal`), turned by `yaw` radians about
    /// +Y from the prefab's own orientation, nested at `nest` and named
    /// uniquely (`Crate (2)`); with `align` it tilts with the surface
    /// ([`drop_placement`]). One undo step. Returns the instance root.
    pub fn place_prefab_in(
        &mut self,
        path: &str,
        point: Vec3,
        normal: Vec3,
        yaw: f32,
        nest: Nest,
        align: bool,
    ) -> EditorResult<EntityId> {
        if !point.is_finite() || !normal.is_finite() || !yaw.is_finite() {
            return Err(invalid(
                "the placement point, normal and yaw must be finite",
            ));
        }
        self.check_nest(nest)?;
        let (path, start, points) = self.prefab_points(path)?;
        let turn = Quat::from_rotation_y(yaw);
        let rotation = (turn * start.rotation).normalize();
        let points: Vec<Vec3> = points.iter().map(|p| turn * *p).collect();
        let (pos, rotation) = drop_placement(point, normal, rotation, align, &points);
        let mut t = start;
        t.translation = pos;
        t.rotation = rotation;
        self.instantiate_prefab_placed(&path, t, nest)
    }

    /// Settles an object just dropped into the scene view onto the surface
    /// at `point` with normal `normal`: with `align` it tilts with the
    /// surface and rests on it along the normal ([`drop_placement`]);
    /// without, it keeps its rotation and moves straight up or down until
    /// its lowest point is at the point's height. Written into the drop's
    /// own undo step (the world is changed directly, like the drop's
    /// lift), so call it right after the drop. Objects without geometry
    /// rest their origin on the point.
    pub fn settle_dropped(
        &mut self,
        root: EntityId,
        point: Vec3,
        normal: Vec3,
        align: bool,
    ) -> EditorResult<()> {
        if !point.is_finite() || !normal.is_finite() {
            return Err(invalid("the drop point and normal must be finite"));
        }
        if !self.active_world().contains(root) {
            return Err(invalid(format!("entity {root} does not exist")));
        }
        let world = self.active_world();
        let parent = world.parent(root);
        let parent_world = parent
            .map(|p| world.compute_global_transform(p).0)
            .unwrap_or_default();
        let pivot = Vec3::from(world.compute_global_transform(root).0.translation);
        let start = world.get::<Transform>(root).map(|t| *t).unwrap_or_default();
        let parent_rot = super::level::orientation(world, parent);
        let start_rot = (parent_rot * start.rotation).normalize();
        let points: Vec<Vec3> = self
            .subtree_vertices(&[root])
            .into_iter()
            .map(|p| p - pivot)
            .collect();
        let (pos, rot) = if align {
            drop_placement(point, normal, start_rot, true, &points)
        } else {
            let lowest = points.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
            let lowest = if lowest.is_finite() { lowest } else { 0.0 };
            (Vec3::new(pivot.x, point.y - lowest, pivot.z), start_rot)
        };
        let turn = (rot * start_rot.inverse()).normalize();
        let local = Transform {
            translation: parent_world.inverse().transform_point3(pos),
            rotation: turned_local_rotation(start.rotation, parent_rot, turn),
            scale: start.scale,
        };
        let world = self.active_world_mut();
        world
            .insert(root, local)
            .map_err(|e| invalid(e.to_string()))?;
        world.update_global_transforms();
        Ok(())
    }

    /// Creates a parametric blockout piece at the world placement
    /// `transform`, nested at `nest`, named uniquely (`Stairs (2)`). One
    /// undo step. Returns the piece.
    pub fn create_blockout_in(
        &mut self,
        shape: BlockoutShape,
        transform: Transform,
        nest: Nest,
    ) -> EditorResult<EntityId> {
        self.check_nest(nest)?;
        let id = self.create_blockout_with(
            ember_runtime::core::Blockout::new(shape),
            None,
            transform,
            Some(nest),
        )?;
        Ok(id)
    }

    /// Fails for a nest whose parent does not exist.
    pub(crate) fn check_nest(&self, nest: Nest) -> EditorResult<()> {
        match nest.parent {
            Some(p) if !self.active_world().contains(p) => {
                Err(invalid(format!("entity {p} does not exist")))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{Blockout, MeshRenderer, Primitive};

    fn world() -> World {
        World::new()
    }

    #[test]
    fn groups_are_plain_unscaled_containers() {
        let mut w = world();
        let group = w.spawn_named("Level");
        w.insert(group, Transform::from_translation(Vec3::X))
            .unwrap();
        assert!(is_group(&w, group));
        let cube = w.spawn_named("Cube");
        w.insert(
            cube,
            MeshRenderer::primitive(Primitive::Cube, Default::default()),
        )
        .unwrap();
        assert!(!is_group(&w, cube), "a mesh is not a group");
        let scaled = w.spawn_named("Scaled");
        let t = Transform::default().with_scale(Vec3::new(2.0, 1.0, 1.0));
        w.insert(scaled, t).unwrap();
        w.update_global_transforms();
        assert!(!is_group(&w, scaled), "children of a scaled object stretch");
        let stairs = w.spawn_named("Stairs");
        w.insert(stairs, Blockout::default()).unwrap();
        assert!(!is_group(&w, stairs));
        assert!(!is_group(&w, EntityId(999)));
        w.set_active(group, false).unwrap();
        assert!(!is_group(&w, group), "a hidden folder is not a target");
    }

    #[test]
    fn pieces_go_next_to_a_hidden_folder_not_into_it() {
        let mut w = world();
        let shown = w.spawn_named("Shown");
        let hidden = w.spawn_named("Hidden");
        let inside = w.spawn_named("Inside");
        w.set_parent(inside, Some(hidden)).unwrap();
        w.set_active(hidden, false).unwrap();
        w.update_global_transforms();
        let nest = nest_for(&w, Some(hidden));
        assert_eq!(
            nest,
            Nest {
                parent: None,
                index: Some(2)
            },
            "after the folder in the root list"
        );
        // Its (hidden) child selected: next to the folder too.
        assert_eq!(nest_for(&w, Some(inside)), nest);
        let piece = w.spawn_named("Piece");
        apply_nest(&mut w, piece, nest).unwrap();
        assert!(w.is_active(piece), "the new piece is visible");
        assert_eq!(w.roots_ordered(), vec![shown, hidden, piece]);
    }

    #[test]
    fn pieces_nest_into_groups_and_next_to_the_selection() {
        let mut w = world();
        let a = w.spawn_named("A");
        let level = w.spawn_named("Level");
        let wall = w.spawn_named("Wall");
        w.insert(
            wall,
            MeshRenderer::primitive(Primitive::Cube, Default::default()),
        )
        .unwrap();
        w.set_parent(wall, Some(level)).unwrap();
        let wall2 = w.spawn_named("Wall 2");
        w.insert(
            wall2,
            MeshRenderer::primitive(Primitive::Cube, Default::default()),
        )
        .unwrap();
        w.set_parent(wall2, Some(level)).unwrap();
        let b = w.spawn_named("B");
        w.insert(
            b,
            MeshRenderer::primitive(Primitive::Cube, Default::default()),
        )
        .unwrap();
        w.update_global_transforms();
        assert_eq!(nest_for(&w, None), Nest::ROOT);
        // A selected group: inside it, at the end.
        assert_eq!(
            nest_for(&w, Some(level)),
            Nest {
                parent: Some(level),
                index: None
            }
        );
        // A selected piece in a group: right after it, in that group.
        assert_eq!(
            nest_for(&w, Some(wall)),
            Nest {
                parent: Some(level),
                index: Some(1)
            }
        );
        // A piece at the root: right after it in the root list.
        let roots = w.roots_ordered();
        let at = roots.iter().position(|r| *r == b).unwrap();
        assert_eq!(
            nest_for(&w, Some(b)),
            Nest {
                parent: None,
                index: Some(at + 1)
            }
        );
        // A part of a piece (a step of stairs): after the piece.
        let step = w.spawn_named("Step");
        w.insert(
            step,
            MeshRenderer::primitive(Primitive::Cube, Default::default()),
        )
        .unwrap();
        w.set_parent(step, Some(wall2)).unwrap();
        assert_eq!(
            nest_for(&w, Some(step)),
            Nest {
                parent: Some(level),
                index: Some(2)
            }
        );
        // Applying a nest keeps the world placement and the order.
        let new = w.spawn_named("New");
        w.insert(new, Transform::from_translation(Vec3::new(3.0, 0.0, 0.0)))
            .unwrap();
        w.insert(level, Transform::from_translation(Vec3::new(1.0, 0.0, 0.0)))
            .unwrap();
        w.update_global_transforms();
        let nest = nest_for(&w, Some(wall));
        apply_nest(&mut w, new, nest).unwrap();
        assert_eq!(w.parent(new), Some(level));
        assert_eq!(w.children_ordered(level), vec![wall, new, wall2]);
        assert!(
            w.compute_global_transform(new)
                .translation()
                .abs_diff_eq(Vec3::new(3.0, 0.0, 0.0), 1e-5)
        );
        let _ = a;
    }

    #[test]
    fn new_objects_go_into_the_active_folder_whatever_is_selected() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let level = core.create_scene_folder("Level", None, &[]).unwrap();
        let other = core.create_scene_folder("Other", None, &[]).unwrap();
        let cube = core.create_entity("Cube", None, None).unwrap();
        assert_eq!(core.active_folder(), None);
        // Not a folder, or missing: refused.
        assert!(core.set_active_folder(Some(cube)).is_err());
        assert!(core.set_active_folder(Some(EntityId(999_999))).is_err());
        core.set_active_folder(Some(level)).unwrap();
        assert_eq!(core.active_folder(), Some(level));
        // Selecting something else (even another folder) keeps it.
        core.selection.set(Some(cube));
        assert_eq!(core.placement_nest().parent, Some(level));
        core.selection.set(Some(other));
        assert_eq!(core.placement_nest().parent, Some(level));
        // A prefab dropped into the scene view lands in it, where dropped.
        let made = core.create_entity("Crate", None, None).unwrap();
        core.create_prefab(made, "prefabs/crate.prefab.ron")
            .unwrap();
        let at = Vec3::new(4.0, 0.0, -2.0);
        let nest = core.placement_nest();
        let inst = core
            .drop_prefab_in("prefabs/crate.prefab.ron", at, nest)
            .unwrap();
        assert_eq!(core.active_world().parent(inst), Some(level));
        let p = core
            .active_world()
            .live_global_transform(inst)
            .translation();
        assert!(p.abs_diff_eq(at, 1e-5), "{p}");
        assert!(
            core.drop_prefab_in("prefabs/crate.prefab.ron", Vec3::NAN, nest)
                .is_err()
        );
        // Deleted: ignored (new objects go to the root), back after undo.
        core.delete_entity(level).unwrap();
        assert_eq!(core.active_folder(), None);
        core.selection.clear();
        assert_eq!(core.placement_nest(), Nest::ROOT);
        core.undo().unwrap();
        assert_eq!(core.active_folder(), Some(level));
        // Cleared: the selected folder rule again.
        core.set_active_folder(None).unwrap();
        core.selection.set(Some(other));
        assert_eq!(core.placement_nest().parent, Some(other));
        // A new scene starts without one.
        core.set_active_folder(Some(other)).unwrap();
        core.new_scene("scenes/b.scene.ron", "B").unwrap();
        assert_eq!(core.active_folder(), None);
    }
}
