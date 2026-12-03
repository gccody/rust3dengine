//! Cut and paste that *moves* entities.
//!
//! Copy and paste creates new entities, so their ids are new and whatever
//! referenced the originals (joint targets, entity fields of scripts, UI
//! widget parts, prefab instance maps) keeps pointing at the old ids. That
//! is right for a copy, but a cut followed by a paste in the same scene is a
//! move: users expect the moved objects to stay the objects the rest of the
//! scene refers to.
//!
//! A cut therefore puts the complete records of the cut subtrees, with their
//! ids, on the clipboard next to the ordinary copy. Pasting into the scene
//! they were cut from, while none of those ids exists again, restores the
//! records exactly (only the roots get the paste target as parent), so every
//! reference to them is valid again. A second paste of the same clipboard,
//! a paste into another scene or a clipboard that does not describe a sound
//! hierarchy falls back to the ordinary copy.

use std::collections::{BTreeMap, BTreeSet};

use ember_runtime::core::scene::EntityRecord;
use ember_runtime::core::{EntityId, World};
use serde::{Deserialize, Serialize};

use super::{EditorCore, EditorResult, invalid};

/// The original records of cut subtrees (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct CutRecords {
    /// The cut roots, in selection order.
    pub(crate) roots: Vec<EntityId>,
    /// Every record of the cut subtrees (roots and descendants).
    pub(crate) records: Vec<EntityRecord>,
}

impl CutRecords {
    /// The records of the subtrees rooted at `roots` in `world`.
    fn capture(world: &World, roots: &[EntityId]) -> EditorResult<Self> {
        let mut records = Vec::new();
        let mut seen = BTreeSet::new();
        for &root in roots {
            for id in std::iter::once(root).chain(world.descendants(root)) {
                if seen.insert(id) {
                    records.push(world.record(id).map_err(|e| invalid(e.to_string()))?);
                }
            }
        }
        Ok(Self {
            roots: roots.to_vec(),
            records,
        })
    }

    /// Can the records be restored into `world` with their own ids: none of
    /// them exists, the roots are among them, every other record's parent
    /// is in the set, and the parent links form no cycle? (The clipboard is
    /// untrusted input.)
    fn restorable_into(&self, world: &World) -> bool {
        if self.roots.is_empty() || self.records.is_empty() {
            return false;
        }
        let parents: BTreeMap<EntityId, Option<EntityId>> = self
            .records
            .iter()
            .map(|r| (r.id, r.parent.as_ref().map(|p| p.0)))
            .collect();
        if parents.len() != self.records.len()
            || self.records.iter().any(|r| world.contains(r.id))
            || self.roots.iter().any(|r| !parents.contains_key(r))
        {
            return false;
        }
        let roots: BTreeSet<EntityId> = self.roots.iter().copied().collect();
        for (&id, parent) in &parents {
            if roots.contains(&id) {
                continue;
            }
            // Walk up to a root; more steps than records means a cycle.
            let mut at = *parent;
            let mut steps = 0;
            loop {
                match at {
                    Some(p) if roots.contains(&p) => break,
                    Some(p) if steps <= parents.len() => match parents.get(&p) {
                        Some(next) => at = *next,
                        None => return false,
                    },
                    _ => return false,
                }
                steps += 1;
            }
        }
        true
    }

    /// Restores the records with their ids, the roots under `parent`.
    /// Returns the roots.
    fn restore(&self, world: &mut World, parent: Option<EntityId>) -> EditorResult<Vec<EntityId>> {
        let roots: BTreeSet<EntityId> = self.roots.iter().copied().collect();
        for record in &self.records {
            let mut record = record.clone();
            if roots.contains(&record.id) {
                record.parent = None;
            }
            world
                .set_record(&record)
                .map_err(|e| invalid(e.to_string()))?;
        }
        if let Some(p) = parent {
            for &root in &self.roots {
                world
                    .set_parent(root, Some(p))
                    .map_err(|e| invalid(e.to_string()))?;
            }
        }
        world.update_global_transforms();
        Ok(self.roots.clone())
    }
}

/// The top-level entities among `ids`, in their order, each once: an entity
/// whose ancestor is also listed travels with that ancestor's subtree (so
/// cutting a parent together with its child keeps the child under it).
pub(crate) fn top_level(world: &World, ids: &[EntityId]) -> Vec<EntityId> {
    let set: BTreeSet<EntityId> = ids.iter().copied().collect();
    let mut seen = BTreeSet::new();
    ids.iter()
        .copied()
        .filter(|&id| {
            let mut p = world.parent(id);
            // Bounded walk: a broken hierarchy cannot loop forever.
            for _ in 0..=set.len().max(world.len()) {
                let Some(pid) = p else {
                    break;
                };
                if set.contains(&pid) {
                    return false;
                }
                p = world.parent(pid);
            }
            true
        })
        .filter(|id| seen.insert(*id))
        .collect()
}

impl EditorCore {
    /// Cuts entity subtrees: returns clipboard text like
    /// [`EditorCore::copy_entities`] that also remembers the entities' ids,
    /// then deletes them (one undo step). Pasting the text back into this
    /// scene restores the same entities, ids and all, so references to them
    /// stay valid (see the module docs).
    pub fn cut_entities(&mut self, ids: &[EntityId]) -> EditorResult<String> {
        let ids = top_level(self.active_world(), ids);
        let cut = CutRecords::capture(self.active_world(), &ids)?;
        let text = self.clipboard_text(&ids, Some(cut))?;
        self.delete_entities(&ids)?;
        Ok(text)
    }

    /// Pastes the cut records of a clipboard if they can keep their ids
    /// (see the module docs): `None` means "paste as a copy".
    pub(crate) fn paste_cut(
        &mut self,
        cut: &CutRecords,
        parent: Option<EntityId>,
    ) -> Option<EditorResult<Vec<EntityId>>> {
        if let Some(p) = parent
            && (!self.active_world().contains(p) || cut.records.iter().any(|r| r.id == p))
        {
            return None;
        }
        if !cut.restorable_into(self.active_world()) {
            return None;
        }
        Some(self.edit("Paste", |w, _| cut.restore(w, parent)))
    }
}
