//! Undo/redo for scene edits.
//!
//! Every edit is captured as the difference between two [`Snapshot`]s: a list
//! of entities whose record changed (with their before/after state) plus the
//! scene settings if they changed. Diff-based history is robust against any
//! kind of edit (inspector, gizmos, RPC calls, prefab instantiation) without
//! each operation needing a hand-written inverse.

use std::collections::BTreeMap;

use ember_core::scene::{EntityRecord, SceneSettings};
use ember_core::{EntityId, World};

/// Full state of a scene at a point in time.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// Every entity's record.
    pub records: BTreeMap<EntityId, EntityRecord>,
    /// Scene settings.
    pub settings: SceneSettings,
}

impl Snapshot {
    /// Captures a world and its settings.
    pub fn capture(world: &World, settings: &SceneSettings) -> Self {
        let records = world
            .entities()
            .into_iter()
            .filter_map(|id| world.record(id).ok().map(|r| (id, r)))
            .collect();
        Self {
            records,
            settings: settings.clone(),
        }
    }
}

/// One entity's change.
#[derive(Clone, Debug, PartialEq)]
struct EntityChange {
    id: EntityId,
    before: Option<EntityRecord>,
    after: Option<EntityRecord>,
}

/// An undoable edit.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// Description shown in the UI (e.g. "Move Cube").
    pub label: String,
    entities: Vec<EntityChange>,
    settings: Option<(SceneSettings, SceneSettings)>,
}

impl Change {
    /// Computes the change between two snapshots; `None` if they are equal.
    pub fn diff(label: impl Into<String>, before: &Snapshot, after: &Snapshot) -> Option<Change> {
        let mut entities = Vec::new();
        for (id, b) in &before.records {
            match after.records.get(id) {
                Some(a) if a == b => {}
                a => entities.push(EntityChange {
                    id: *id,
                    before: Some(b.clone()),
                    after: a.cloned(),
                }),
            }
        }
        for (id, a) in &after.records {
            if !before.records.contains_key(id) {
                entities.push(EntityChange {
                    id: *id,
                    before: None,
                    after: Some(a.clone()),
                });
            }
        }
        let settings = (before.settings != after.settings)
            .then(|| (before.settings.clone(), after.settings.clone()));
        if entities.is_empty() && settings.is_none() {
            return None;
        }
        Some(Change {
            label: label.into(),
            entities,
            settings,
        })
    }

    /// Restores the `before` state of this change (used to roll back an
    /// edit that failed half-way).
    pub fn revert(&self, world: &mut World, settings: &mut SceneSettings) {
        self.apply(world, settings, false);
    }

    /// Number of entities touched.
    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }

    fn apply(&self, world: &mut World, settings: &mut SceneSettings, forward: bool) {
        for c in &self.entities {
            let target = if forward { &c.after } else { &c.before };
            match target {
                Some(rec) => {
                    if let Err(e) = world.set_record(rec) {
                        log::error!("history: cannot restore entity {}: {e}", c.id);
                    }
                }
                None => {
                    let _ = world.despawn_one(c.id);
                }
            }
        }
        if let Some((b, a)) = &self.settings {
            *settings = if forward { a.clone() } else { b.clone() };
        }
        world.update_global_transforms();
    }
}

/// Undo and redo stacks.
#[derive(Clone, Debug, Default)]
pub struct History {
    undo: Vec<Change>,
    redo: Vec<Change>,
    limit: usize,
}

impl History {
    /// History keeping at most `limit` undo steps.
    pub fn new(limit: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            limit: limit.max(1),
        }
    }

    /// Records a change (clears the redo stack).
    pub fn push(&mut self, change: Change) {
        self.redo.clear();
        self.undo.push(change);
        if self.undo.len() > self.limit {
            self.undo.remove(0);
        }
    }

    /// Undoes the last change. Returns its label.
    pub fn undo(&mut self, world: &mut World, settings: &mut SceneSettings) -> Option<String> {
        let change = self.undo.pop()?;
        change.apply(world, settings, false);
        let label = change.label.clone();
        self.redo.push(change);
        Some(label)
    }

    /// Redoes the last undone change. Returns its label.
    pub fn redo(&mut self, world: &mut World, settings: &mut SceneSettings) -> Option<String> {
        let change = self.redo.pop()?;
        change.apply(world, settings, true);
        let label = change.label.clone();
        self.undo.push(change);
        Some(label)
    }

    /// Label of the next undo step.
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|c| c.label.as_str())
    }

    /// Label of the next redo step.
    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|c| c.label.as_str())
    }

    /// Number of undo steps available.
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Number of redo steps available.
    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// Drops all history.
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::glam::Vec3;
    use ember_core::{Camera, Transform};

    fn edit(
        world: &mut World,
        settings: &mut SceneSettings,
        history: &mut History,
        label: &str,
        f: impl FnOnce(&mut World, &mut SceneSettings),
    ) {
        let before = Snapshot::capture(world, settings);
        f(world, settings);
        let after = Snapshot::capture(world, settings);
        if let Some(c) = Change::diff(label, &before, &after) {
            history.push(c);
        }
    }

    #[test]
    fn diff_of_identical_snapshots_is_none() {
        let mut w = World::new();
        w.spawn();
        let s = SceneSettings::default();
        let a = Snapshot::capture(&w, &s);
        assert!(Change::diff("x", &a, &a.clone()).is_none());
    }

    #[test]
    fn undo_redo_create_modify_delete() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(100);
        let mut id = EntityId::INVALID;
        edit(&mut w, &mut s, &mut h, "Create", |w, _| {
            id = w.spawn_named("Cube");
        });
        edit(&mut w, &mut s, &mut h, "Move", |w, _| {
            w.insert(id, Transform::from_translation(Vec3::X)).unwrap();
        });
        edit(&mut w, &mut s, &mut h, "Add camera", |w, _| {
            w.insert(id, Camera::default()).unwrap();
        });
        edit(&mut w, &mut s, &mut h, "Delete", |w, _| {
            w.despawn(id).unwrap();
        });
        assert_eq!(h.undo_len(), 4);
        assert!(!w.contains(id));

        assert_eq!(h.undo(&mut w, &mut s).as_deref(), Some("Delete"));
        assert!(w.contains(id));
        assert!(w.has::<Camera>(id));
        assert_eq!(h.undo(&mut w, &mut s).as_deref(), Some("Add camera"));
        assert!(!w.has::<Camera>(id));
        assert_eq!(h.undo(&mut w, &mut s).as_deref(), Some("Move"));
        assert_eq!(w.get::<Transform>(id).unwrap().translation, Vec3::ZERO);
        assert_eq!(h.undo(&mut w, &mut s).as_deref(), Some("Create"));
        assert!(!w.contains(id));
        assert!(h.undo(&mut w, &mut s).is_none());

        assert_eq!(h.redo(&mut w, &mut s).as_deref(), Some("Create"));
        assert_eq!(w.name(id), "Cube");
        h.redo(&mut w, &mut s);
        assert_eq!(w.get::<Transform>(id).unwrap().translation, Vec3::X);
        assert_eq!(h.redo_label(), Some("Add camera"));
        // A new edit clears the redo stack.
        edit(&mut w, &mut s, &mut h, "Rename", |w, _| {
            w.insert(id, ember_core::Name("Box".into())).unwrap();
        });
        assert_eq!(h.redo_len(), 0);
        assert_eq!(h.undo_label(), Some("Rename"));
    }

    #[test]
    fn undo_delete_of_hierarchy_restores_links() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(10);
        let p = w.spawn_named("P");
        let c = w.spawn_named("C");
        w.set_parent(c, Some(p)).unwrap();
        edit(&mut w, &mut s, &mut h, "Delete", |w, _| {
            w.despawn(p).unwrap();
        });
        assert!(w.is_empty());
        h.undo(&mut w, &mut s);
        assert_eq!(w.parent(c), Some(p));
        assert_eq!(w.name(c), "C");
    }

    #[test]
    fn settings_changes_are_undoable() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(10);
        edit(&mut w, &mut s, &mut h, "Gravity", |_, s| {
            s.gravity = Vec3::ZERO
        });
        assert_eq!(s.gravity, Vec3::ZERO);
        h.undo(&mut w, &mut s);
        assert_eq!(s.gravity, SceneSettings::default().gravity);
        h.redo(&mut w, &mut s);
        assert_eq!(s.gravity, Vec3::ZERO);
    }

    #[test]
    fn limit_drops_oldest() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(2);
        for i in 0..5 {
            edit(&mut w, &mut s, &mut h, &format!("{i}"), |w, _| {
                w.spawn();
            });
        }
        assert_eq!(h.undo_len(), 2);
        assert_eq!(h.undo_label(), Some("4"));
        h.clear();
        assert_eq!(h.undo_len(), 0);
    }
}
