//! Undo/redo for scene edits.
//!
//! Every edit is captured as the difference between two [`Snapshot`]s: a list
//! of entities whose record changed (with their before/after state) plus the
//! scene settings if they changed. Diff-based history is robust against any
//! kind of edit (inspector, gizmos, RPC calls, prefab instantiation) without
//! each operation needing a hand-written inverse.
//!
//! **Files are never rolled back blindly.** The scene's own entities only
//! change through this history, so restoring their snapshots is exact. Project
//! files are different: they live on disk, where the script editor, other
//! programs and later editor operations change them too. A step therefore
//! touches files in one of two ways, both of which keep newer content:
//!
//! * Prefab operations (creating a prefab, applying overrides, saving a prefab
//!   opened for editing) record the file's contents before and after
//!   ([`FileChange`]). Undo and redo hand the caller a compare-and-swap
//!   ([`FileWrite`]): the file is written back only while it still holds
//!   exactly what the step left there. A file changed since is kept as it is
//!   (and reported), never overwritten with an older version.
//! * Asset renames are *moves* ([`Change::file_move`]): undo moves the file or
//!   folder back and redo moves it again, and the references to it in other
//!   files are rewritten on their current contents. No snapshot of a moved or
//!   rewritten file is ever restored, so edits made after the rename survive
//!   any number of undos and redos.
//! * Asset deletions are moves into the project's trash
//!   ([`Change::file_trash`], see [`crate::core::trash`]): undo moves the
//!   file back, and references are left alone both ways.
//!
//! **Save point.** The history remembers which state was last saved
//! ([`History::mark_saved`]), so undoing back to it makes the document clean
//! again ([`History::is_dirty`]). Steps that do not change the saved document
//! (a file move that no entity references, instances following a prefab that
//! changed on disk) do not count: undoing or redoing them never makes a saved
//! scene dirty.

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

/// The label of a long edit that is named after what it changed when it
/// ends ([`describe_edit`]): inspector and mini-inspector edits, so the
/// Edit menu reads "Undo Set Door › Script › Open Height".
pub const DESCRIBED_EDIT: &str = "Inspector edit";

/// `snake_case` as words: `open_height` → "Open Height".
fn words(key: &str) -> String {
    let named = match key {
        "translation" => "position",
        "rigid_body" => "rigid body",
        other => other,
    };
    named
        .split(['_', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The changed leaves of two JSON values: for each, the path of object
/// keys leading to it (array indices and enum tags left out).
fn changed_paths(
    before: &serde_json::Value,
    after: &serde_json::Value,
    path: &mut Vec<String>,
    out: &mut Vec<Vec<String>>,
) {
    use serde_json::Value;
    if out.len() > 64 {
        return;
    }
    match (before, after) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            for k in keys {
                let (x, y) = (
                    a.get(k).unwrap_or(&Value::Null),
                    b.get(k).unwrap_or(&Value::Null),
                );
                if x != y {
                    // Enum variant tags ("Float", "Box") are not names of
                    // what changed.
                    let tag = k.chars().next().is_some_and(char::is_uppercase);
                    if !tag {
                        path.push(k.clone());
                    }
                    changed_paths(x, y, path, out);
                    if !tag {
                        path.pop();
                    }
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (x, y) in a.iter().zip(b) {
                if x != y {
                    changed_paths(x, y, path, out);
                }
            }
        }
        _ => {
            if before != after {
                out.push(path.clone());
            }
        }
    }
}

/// Names an edit after what it changed: "Set Door › Script › Open Height"
/// (one field of one component), "Set Door › Transform" (several fields),
/// "Edit Door" (several components), "Set 3 objects › Transform ›
/// Position" (the same field of several objects). `None` when entities
/// were added or removed or nothing changed (the caller keeps its label).
pub fn describe_edit(before: &Snapshot, after: &Snapshot) -> Option<String> {
    if before.records.len() != after.records.len() {
        return None;
    }
    let mut names = Vec::new();
    // (component, field path) changed per entity, merged across entities.
    let mut changes: std::collections::BTreeSet<(String, Vec<String>)> = Default::default();
    for (id, b) in &before.records {
        let a = after.records.get(id)?;
        if a == b {
            continue;
        }
        let (Ok(jb), Ok(ja)) = (serde_json::to_value(b), serde_json::to_value(a)) else {
            return None;
        };
        let mut out = Vec::new();
        changed_paths(&jb, &ja, &mut Vec::new(), &mut out);
        let mut named = false;
        for p in out {
            let Some((component, rest)) = p.split_first() else {
                continue;
            };
            // Sibling order follows other edits, and a prefab instance's
            // override list follows edits of its members: bookkeeping that
            // names nothing (an edit of one field of a door in a prefab
            // instance is "Set Door › Script › Swing", not "Edit 2
            // objects").
            if component == "sibling_order" || component == "prefab_instance" {
                continue;
            }
            changes.insert((component.clone(), rest.to_vec()));
            named = true;
        }
        if !named {
            continue;
        }
        names.push(
            a.name
                .as_ref()
                .map(|n| n.0.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| format!("Entity #{}", id.0)),
        );
    }
    let who = match names.as_slice() {
        [] => return None,
        [one] => one.clone(),
        many => format!("{} objects", many.len()),
    };
    let components: std::collections::BTreeSet<&String> = changes.iter().map(|(c, _)| c).collect();
    match components.into_iter().collect::<Vec<_>>().as_slice() {
        [] => None,
        [component] => {
            let component = component.as_str();
            if component == "name" {
                return Some(format!("Rename {who}"));
            }
            // The field: the last named key of the changed leaves, when
            // they all agree (a script's exported field, a vector).
            let fields: std::collections::BTreeSet<String> = changes
                .iter()
                .filter_map(|(_, rest)| {
                    rest.iter()
                        .rev()
                        .find(|k| k.parse::<usize>().is_err())
                        .cloned()
                })
                .collect();
            let fields: Vec<String> = fields.into_iter().collect();
            Some(match fields.as_slice() {
                [field] if field != component => {
                    format!("Set {who} › {} › {}", words(component), words(field))
                }
                _ => format!("Set {who} › {}", words(component)),
            })
        }
        _ => Some(format!("Edit {who}")),
    }
}

/// One entity's change.
#[derive(Clone, Debug, PartialEq)]
struct EntityChange {
    id: EntityId,
    before: Option<EntityRecord>,
    after: Option<EntityRecord>,
}

/// A project file written by an edit (`None` = the file does not exist).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    /// Project-relative path.
    pub path: String,
    /// Contents before the edit.
    pub before: Option<Vec<u8>>,
    /// Contents after the edit.
    pub after: Option<Vec<u8>>,
}

/// A conditional file write an undo or redo step asks the caller to make:
/// replace the file with `contents` (`None` = delete it) **only if** it
/// currently holds `expected` (`None` = it must not exist). Anything else
/// means the file changed after the step, and it must be left alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileWrite {
    /// Project-relative path.
    pub path: String,
    /// What the file must contain for the write to happen.
    pub expected: Option<Vec<u8>>,
    /// What to write (`None` deletes the file).
    pub contents: Option<Vec<u8>>,
}

impl FileWrite {
    /// May the write replace a file that currently holds `current`?
    pub fn applies_to(&self, current: Option<&[u8]>) -> bool {
        self.expected.as_deref() == current
    }
}

/// The conditional writes of one step, in the order they must be made.
pub type FileWrites = Vec<FileWrite>;

/// The parts of the open document outside its entities and settings that
/// a step can change: the scene's name and leading comments, and the root
/// entity of a prefab open for editing (reloading a prefab from disk can
/// bring another root).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocState {
    /// The document's name.
    pub name: String,
    /// The file's leading comments.
    pub header: String,
    /// The prefab root (`None` for a scene).
    pub root: Option<EntityId>,
}

/// What [`History::undo`] or [`History::redo`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// The change's label.
    pub label: String,
    /// Files the caller must write (in order, each only if it still holds
    /// what the step expects) to complete the step.
    pub files: FileWrites,
    /// A file move the step performs, as `(old path, new path)`: the caller
    /// moves the file or folder and rewrites references to it, and documents
    /// the editor has open at (or under) the old path now live at the new
    /// one. Set when undoing or redoing an asset rename.
    pub moved: Option<(String, String)>,
    /// `moved` restores a deleted file from the trash or deletes it again:
    /// the caller moves it but rewrites no references and moves no open
    /// documents.
    pub trash: bool,
    /// The document state the step returns to, when it changed (see
    /// [`DocState`]); the caller applies it.
    pub doc: Option<DocState>,
}

/// An undoable edit.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// Description shown in the UI (e.g. "Move Cube").
    pub label: String,
    entities: Vec<EntityChange>,
    settings: Option<(SceneSettings, SceneSettings)>,
    files: Vec<FileChange>,
    /// `(from, to)` of an asset rename this change made.
    renamed: Option<(String, String)>,
    /// The move is a delete into the trash (references are not rewritten).
    trash: bool,
    /// `(before, after)` of the document state, when it changed.
    doc: Option<(DocState, DocState)>,
    /// Does the change alter the saved document (see the module docs)?
    document: bool,
    /// Identity given by [`History::push`] (0 until pushed).
    id: u64,
}

impl Change {
    fn new(
        label: String,
        entities: Vec<EntityChange>,
        settings: Option<(SceneSettings, SceneSettings)>,
        files: Vec<FileChange>,
    ) -> Self {
        let document = !entities.is_empty() || settings.is_some();
        Self {
            label,
            entities,
            settings,
            files,
            renamed: None,
            trash: false,
            doc: None,
            document,
            id: 0,
        }
    }

    fn entity_diff(
        before: &Snapshot,
        after: &Snapshot,
    ) -> (Vec<EntityChange>, Option<(SceneSettings, SceneSettings)>) {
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
        (entities, settings)
    }

    /// Computes the change between two snapshots; `None` if they are equal.
    pub fn diff(label: impl Into<String>, before: &Snapshot, after: &Snapshot) -> Option<Change> {
        let (entities, settings) = Self::entity_diff(before, after);
        if entities.is_empty() && settings.is_none() {
            return None;
        }
        Some(Change::new(label.into(), entities, settings, Vec::new()))
    }

    /// The change between two snapshots plus written files; `None` if
    /// nothing changed at all.
    pub fn diff_with_files(
        label: impl Into<String>,
        before: &Snapshot,
        after: &Snapshot,
        files: Vec<FileChange>,
    ) -> Option<Change> {
        let files: Vec<FileChange> = files.into_iter().filter(|f| f.before != f.after).collect();
        let (entities, settings) = Self::entity_diff(before, after);
        if entities.is_empty() && settings.is_none() && files.is_empty() {
            return None;
        }
        Some(Change::new(label.into(), entities, settings, files))
    }

    /// A rename (move) of the file or folder `from` to `to`, with the
    /// entities that changed between the snapshots (references in the open
    /// scene). Always a step, even when no entity changed: undo moves the
    /// file back (see [`Step::moved`]).
    pub fn file_move(
        label: impl Into<String>,
        before: &Snapshot,
        after: &Snapshot,
        from: impl Into<String>,
        to: impl Into<String>,
    ) -> Change {
        let (entities, settings) = Self::entity_diff(before, after);
        let mut change = Change::new(label.into(), entities, settings, Vec::new());
        change.renamed = Some((from.into(), to.into()));
        change
    }

    /// A delete of the file or folder `from`, moved to `to` in the trash.
    /// Undo moves it back; references to it are not touched either way,
    /// and the document does not change (see [`Step::trash`]).
    pub fn file_trash(
        label: impl Into<String>,
        snapshot: &Snapshot,
        from: impl Into<String>,
        to: impl Into<String>,
    ) -> Change {
        let mut change = Change::file_move(label, snapshot, snapshot, from, to).non_document();
        change.trash = true;
        change
    }

    /// A change that only writes files (e.g. saving a material asset); `None`
    /// when no file actually changed. It does not alter the scene document.
    pub fn files_only(label: impl Into<String>, files: Vec<FileChange>) -> Option<Change> {
        let files: Vec<FileChange> = files.into_iter().filter(|f| f.before != f.after).collect();
        (!files.is_empty()).then(|| Change::new(label.into(), Vec::new(), None, files))
    }

    /// The change between two snapshots plus a change of the document
    /// state (name, leading comments, prefab root); `None` if nothing
    /// changed at all.
    pub fn diff_with_doc(
        label: impl Into<String>,
        before: &Snapshot,
        after: &Snapshot,
        doc_before: DocState,
        doc_after: DocState,
    ) -> Option<Change> {
        let (entities, settings) = Self::entity_diff(before, after);
        let doc = (doc_before != doc_after).then_some((doc_before, doc_after));
        if entities.is_empty() && settings.is_none() && doc.is_none() {
            return None;
        }
        let mut change = Change::new(label.into(), entities, settings, Vec::new());
        if doc.is_some() {
            change.document = true;
        }
        change.doc = doc;
        Some(change)
    }

    /// Marks the change as not altering the saved document (see the module
    /// docs): undoing or redoing it leaves the dirty state alone.
    #[must_use]
    pub fn non_document(mut self) -> Self {
        self.document = false;
        self
    }

    /// Does the change alter the saved document?
    pub fn is_document_change(&self) -> bool {
        self.document
    }

    /// The document state a step applying this change returns to.
    fn doc_state(&self, forward: bool) -> Option<DocState> {
        self.doc
            .as_ref()
            .map(|(b, a)| if forward { a.clone() } else { b.clone() })
    }

    /// The file move a step applying this change performs.
    fn moved(&self, forward: bool) -> Option<(String, String)> {
        self.renamed.as_ref().map(|(from, to)| {
            if forward {
                (from.clone(), to.clone())
            } else {
                (to.clone(), from.clone())
            }
        })
    }

    /// Restores the `before` state of this change (used to roll back an
    /// edit that failed half-way). Returns the file writes that restore the
    /// files.
    pub fn revert(&self, world: &mut World, settings: &mut SceneSettings) -> FileWrites {
        self.apply(world, settings, false)
    }

    /// Number of entities touched.
    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }

    /// Files written by this change.
    pub fn files(&self) -> &[FileChange] {
        &self.files
    }

    fn apply(&self, world: &mut World, settings: &mut SceneSettings, forward: bool) -> FileWrites {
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
        let mut files: FileWrites = self
            .files
            .iter()
            .map(|f| {
                let (expected, contents) = if forward {
                    (&f.before, &f.after)
                } else {
                    (&f.after, &f.before)
                };
                FileWrite {
                    path: f.path.clone(),
                    expected: expected.clone(),
                    contents: contents.clone(),
                }
            })
            .collect();
        if !forward {
            files.reverse();
        }
        files
    }
}

/// Undo and redo stacks, and the save point.
#[derive(Clone, Debug)]
pub struct History {
    undo: Vec<Change>,
    redo: Vec<Change>,
    limit: usize,
    /// Next change identity.
    next_id: u64,
    /// Document version of the state below the undo stack (see
    /// [`History::document_version`]).
    base: u64,
    /// Document version that was last saved (`None`: no reachable state is
    /// the saved one).
    saved: Option<u64>,
    /// Something changed the document outside the history.
    unsaved: bool,
    /// Counts every change of the history's state (see
    /// [`History::revision`]).
    revision: u64,
}

impl Default for History {
    fn default() -> Self {
        Self::new(256)
    }
}

impl History {
    /// History keeping at most `limit` undo steps. The current state counts
    /// as saved.
    pub fn new(limit: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            limit: limit.max(1),
            next_id: 1,
            base: 0,
            saved: Some(0),
            unsaved: false,
            revision: 0,
        }
    }

    /// Identifies the document state: the identity of the last applied
    /// change that altered the document (or the state below the stack).
    fn document_version(&self) -> u64 {
        self.undo
            .iter()
            .rev()
            .find(|c| c.document)
            .map_or(self.base, |c| c.id)
    }

    /// Records a change (clears the redo stack).
    pub fn push(&mut self, mut change: Change) {
        change.id = self.next_id;
        self.next_id += 1;
        self.redo.clear();
        self.undo.push(change);
        self.revision += 1;
        if self.undo.len() > self.limit {
            let dropped = self.undo.remove(0);
            if dropped.document {
                self.base = dropped.id;
            }
        }
    }

    /// The id of the newest undo step, unless a step was undone since it
    /// (then nothing can be added to it): see [`History::amend_last_file`].
    pub fn last_id(&self) -> Option<u64> {
        if self.redo.is_empty() {
            self.undo.last().map(|c| c.id)
        } else {
            None
        }
    }

    /// Makes the newest step (if it is still step `id`) also cover a later
    /// write of `path`: undo then restores what the file held before the
    /// step, redo writes `after`. Edits of one field made in quick
    /// succession (a dragged number) are one undo step this way. Returns
    /// false, changing nothing, when step `id` is not the newest or did not
    /// write `path`.
    pub fn amend_last_file(&mut self, id: u64, path: &str, after: Option<Vec<u8>>) -> bool {
        if !self.redo.is_empty() {
            return false;
        }
        let Some(change) = self.undo.last_mut().filter(|c| c.id == id) else {
            return false;
        };
        let Some(file) = change.files.iter_mut().find(|f| f.path == path) else {
            return false;
        };
        file.after = after;
        self.revision += 1;
        true
    }

    /// A marker for [`History::merge_since`]: steps pushed after this call
    /// come after it.
    pub fn mark(&self) -> u64 {
        self.next_id
    }

    /// Replaces the steps pushed since `mark` (two or more) by `change`,
    /// one undo step for edits made together (an asset dropped on several
    /// selected objects, overrides applied from several prefab instances).
    /// The files those steps wrote go with it: each file goes back to what
    /// it held before the first of them and forward to what the last one
    /// wrote. Steps that moved or trashed files or edited a text document
    /// stay as they are: returns false and changes nothing then.
    pub fn merge_since(&mut self, mark: u64, mut change: Change) -> bool {
        let start = self
            .undo
            .iter()
            .position(|c| c.id >= mark)
            .unwrap_or(self.undo.len());
        let steps = &self.undo[start..];
        let plain = |c: &Change| {
            c.renamed.is_none()
                && !c.trash
                && c.doc.is_none()
                && (c.document || !c.files.is_empty())
        };
        if steps.len() < 2
            || !steps.iter().all(plain)
            || !change.files.is_empty()
            || !plain(&change)
        {
            return false;
        }
        let mut files: Vec<FileChange> = Vec::new();
        for f in steps.iter().flat_map(|c| &c.files) {
            match files.iter_mut().find(|m| m.path == f.path) {
                Some(m) => m.after = f.after.clone(),
                None => files.push(f.clone()),
            }
        }
        // A file written back to what it held changes nothing.
        files.retain(|f| f.before != f.after);
        change.files = files;
        self.undo.truncate(start);
        self.push(change);
        true
    }

    /// Replaces the last `count` changes with one: the difference between
    /// `before` (the state below them) and `after` (the current state),
    /// labelled like the first of them, so one action that took several
    /// edits undoes in one step. Changes that touched files, renamed or
    /// trashed assets or switched documents are left alone (their file
    /// steps cannot be merged into a world diff); returns whether it
    /// squashed.
    pub fn squash_last(&mut self, count: usize, before: &Snapshot, after: &Snapshot) -> bool {
        if count < 2 || count > self.undo.len() {
            return false;
        }
        let tail = &self.undo[self.undo.len() - count..];
        if tail
            .iter()
            .any(|c| !c.files.is_empty() || c.renamed.is_some() || c.trash || c.doc.is_some())
        {
            return false;
        }
        let label = tail[0].label.clone();
        let Some(change) = Change::diff(label, before, after) else {
            return false;
        };
        self.undo.truncate(self.undo.len() - count);
        self.push(change);
        true
    }

    /// Undoes the last change. The caller must perform the returned file
    /// writes (each only if the file still holds what it expects) and move.
    pub fn undo(&mut self, world: &mut World, settings: &mut SceneSettings) -> Option<Step> {
        let change = self.undo.pop()?;
        let files = change.apply(world, settings, false);
        let label = change.label.clone();
        let moved = change.moved(false);
        let doc = change.doc_state(false);
        let trash = change.trash;
        self.redo.push(change);
        self.revision += 1;
        Some(Step {
            label,
            files,
            moved,
            trash,
            doc,
        })
    }

    /// Redoes the last undone change. The caller must perform the returned
    /// file writes (each only if the file still holds what it expects) and
    /// move.
    pub fn redo(&mut self, world: &mut World, settings: &mut SceneSettings) -> Option<Step> {
        let change = self.redo.pop()?;
        let files = change.apply(world, settings, true);
        let label = change.label.clone();
        let moved = change.moved(true);
        let doc = change.doc_state(true);
        let trash = change.trash;
        self.undo.push(change);
        self.revision += 1;
        Some(Step {
            label,
            files,
            moved,
            trash,
            doc,
        })
    }

    /// The file move the next undo would perform (`(old path, new path)`),
    /// so the caller can check it is possible before undoing.
    pub fn undo_move(&self) -> Option<(String, String)> {
        self.undo.last().and_then(|c| c.moved(false))
    }

    /// The file move the next redo would perform.
    pub fn redo_move(&self) -> Option<(String, String)> {
        self.redo.last().and_then(|c| c.moved(true))
    }

    /// Did the next undo step (`redo`: redo step) write the file `path`
    /// with exactly `content` (undo: as its result; redo: as what it
    /// replaced)? Then that step, not the text editor's own undo, is what
    /// Undo means in the file's editor (a rename or a replace across files
    /// is undone everywhere at once).
    pub fn next_step_wrote(&self, path: &str, content: &[u8], redo: bool) -> bool {
        let step = if redo {
            self.redo.last()
        } else {
            self.undo.last()
        };
        step.is_some_and(|c| {
            c.files.iter().any(|f| {
                let written = if redo { &f.before } else { &f.after };
                f.path == path && written.as_deref() == Some(content)
            })
        })
    }

    /// Label of the next undo step.
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|c| c.label.as_str())
    }

    /// Label of the next redo step.
    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|c| c.label.as_str())
    }

    /// Labels of the undo steps, oldest first (the last is what Undo
    /// undoes).
    pub fn undo_labels(&self) -> Vec<&str> {
        self.undo.iter().map(|c| c.label.as_str()).collect()
    }

    /// Labels of the redo steps in the order Redo applies them (the first
    /// is what Redo redoes).
    pub fn redo_labels(&self) -> Vec<&str> {
        self.redo.iter().rev().map(|c| c.label.as_str()).collect()
    }

    /// Number of undo steps available.
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Number of redo steps available.
    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// Drops all history; the current state counts as saved (a document
    /// was just opened).
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.base = self.next_id;
        self.next_id += 1;
        self.saved = Some(self.base);
        self.unsaved = false;
        self.revision += 1;
    }

    /// The current state was saved: it is the save point from now on.
    pub fn mark_saved(&mut self) {
        self.saved = Some(self.document_version());
        self.unsaved = false;
        self.revision += 1;
    }

    /// The document changed outside the history (so no undo makes it match
    /// the saved file again until it is saved).
    pub fn mark_unsaved(&mut self) {
        self.unsaved = true;
        self.revision += 1;
    }

    /// Changes whenever a step is pushed, undone or redone, the history is
    /// cleared or the document is marked changed outside it: while it
    /// stays the same, so does the document (autosave skips copying an
    /// unchanged one again).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Does the document differ from the last saved state?
    pub fn is_dirty(&self) -> bool {
        self.unsaved || self.saved != Some(self.document_version())
    }

    /// Where the saved state is in the history: the number of done steps
    /// (the undo stack's length) at which the document is the saved one,
    /// the nearest to the current state when several are (steps that do
    /// not change the document). `None` when no reachable state is saved
    /// (an edit after undoing past it, or a change made outside the
    /// history). Undo and redo crossing it say so (see
    /// `gui::commands::undo_note`), and the Undo History panel marks it.
    pub fn saved_at(&self) -> Option<usize> {
        let saved = self.saved?;
        if self.unsaved {
            return None;
        }
        // Every state in order: the undo stack, then the redo stack (whose
        // next step is its last).
        let steps: Vec<&Change> = self.undo.iter().chain(self.redo.iter().rev()).collect();
        let mut version = self.base;
        let mut matches = Vec::new();
        for done in 0..=steps.len() {
            if done > 0 && steps[done - 1].document {
                version = steps[done - 1].id;
            }
            if version == saved {
                matches.push(done);
            }
        }
        let here = self.undo.len();
        matches.into_iter().min_by_key(|&d| d.abs_diff(here))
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
    fn steps_made_together_merge_into_one() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(100);
        let a = w.spawn_named("A");
        let b = w.spawn_named("B");
        edit(&mut w, &mut s, &mut h, "Earlier", |w, _| {
            w.insert(a, Camera::default()).unwrap();
        });
        let mark = h.mark();
        let before = Snapshot::capture(&w, &s);
        for id in [a, b] {
            edit(&mut w, &mut s, &mut h, "Move", |w, _| {
                w.insert(id, Transform::from_translation(Vec3::X)).unwrap();
            });
        }
        let after = Snapshot::capture(&w, &s);
        assert!(h.merge_since(mark, Change::diff("Move both", &before, &after).unwrap()));
        assert_eq!(h.undo_labels(), vec!["Earlier", "Move both"]);
        assert_eq!(
            h.undo(&mut w, &mut s).map(|s| s.label).as_deref(),
            Some("Move both")
        );
        for id in [a, b] {
            assert_ne!(w.get::<Transform>(id).map(|t| t.translation), Some(Vec3::X));
        }
        assert!(w.has::<Camera>(a), "the earlier step stays");
        // Steps that wrote files merge with their files: each file goes
        // back to before the first write and forward to the last one.
        let mark = h.mark();
        let before = Snapshot::capture(&w, &s);
        edit(&mut w, &mut s, &mut h, "Move", |w, _| {
            w.insert(a, Transform::from_translation(Vec3::Y)).unwrap();
        });
        for (old, new) in [(None, b"x".to_vec()), (Some(b"x".to_vec()), b"y".to_vec())] {
            h.push(
                Change::files_only(
                    "Write",
                    vec![FileChange {
                        path: "x.txt".into(),
                        before: old,
                        after: Some(new),
                    }],
                )
                .unwrap(),
            );
        }
        let after = Snapshot::capture(&w, &s);
        assert!(h.merge_since(mark, Change::diff("Both", &before, &after).unwrap()));
        assert_eq!(h.undo_len(), 2);
        let step = h.undo(&mut w, &mut s).unwrap();
        assert_eq!(step.label, "Both");
        assert_eq!(
            step.files,
            vec![FileWrite {
                path: "x.txt".into(),
                expected: Some(b"y".to_vec()),
                contents: None,
            }]
        );
        assert_ne!(w.get::<Transform>(a).map(|t| t.translation), Some(Vec3::Y));
        h.redo(&mut w, &mut s).unwrap();
        // A step that moved a file keeps its own step.
        let mark = h.mark();
        let before = Snapshot::capture(&w, &s);
        edit(&mut w, &mut s, &mut h, "Move", |w, _| {
            w.insert(a, Transform::from_translation(Vec3::Z)).unwrap();
        });
        let mut renamed = Change::files_only(
            "Rename",
            vec![FileChange {
                path: "x.txt".into(),
                before: Some(b"y".to_vec()),
                after: None,
            }],
        )
        .unwrap();
        renamed.renamed = Some(("x.txt".into(), "z.txt".into()));
        h.push(renamed);
        let after = Snapshot::capture(&w, &s);
        assert!(!h.merge_since(mark, Change::diff("Both", &before, &after).unwrap()));
        assert_eq!(h.undo_len(), 4);
        // A single step is left as it is.
        let mark = h.mark();
        let before = Snapshot::capture(&w, &s);
        edit(&mut w, &mut s, &mut h, "Move", |w, _| {
            w.insert(b, Transform::from_translation(Vec3::Z)).unwrap();
        });
        let after = Snapshot::capture(&w, &s);
        assert!(!h.merge_since(mark, Change::diff("One", &before, &after).unwrap()));
        assert_eq!(h.undo_label(), Some("Move"));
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

        assert_eq!(
            h.undo(&mut w, &mut s).map(|s| s.label).as_deref(),
            Some("Delete")
        );
        assert!(w.contains(id));
        assert!(w.has::<Camera>(id));
        assert_eq!(
            h.undo(&mut w, &mut s).map(|s| s.label).as_deref(),
            Some("Add camera")
        );
        assert!(!w.has::<Camera>(id));
        assert_eq!(
            h.undo(&mut w, &mut s).map(|s| s.label).as_deref(),
            Some("Move")
        );
        assert_eq!(w.get::<Transform>(id).unwrap().translation, Vec3::ZERO);
        assert_eq!(
            h.undo(&mut w, &mut s).map(|s| s.label).as_deref(),
            Some("Create")
        );
        assert!(!w.contains(id));
        assert!(h.undo(&mut w, &mut s).is_none());

        assert_eq!(
            h.redo(&mut w, &mut s).map(|s| s.label).as_deref(),
            Some("Create")
        );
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
    fn file_changes_are_undone_and_redone_with_the_entities() {
        let mut w = World::new();
        let s = SceneSettings::default();
        let mut h = History::new(10);
        let before = Snapshot::capture(&w, &s);
        let id = w.spawn_named("Linked");
        let after = Snapshot::capture(&w, &s);
        let files = vec![
            FileChange {
                path: "prefabs/a.prefab.ron".into(),
                before: None,
                after: Some(b"new".to_vec()),
            },
            FileChange {
                path: "prefabs/b.prefab.ron".into(),
                before: Some(b"old".to_vec()),
                after: Some(b"old".to_vec()),
            },
        ];
        let change = Change::diff_with_files("Create prefab", &before, &after, files).unwrap();
        assert_eq!(change.files().len(), 1, "unchanged files are dropped");
        h.push(change);
        let mut s = s;
        let step = h.undo(&mut w, &mut s).unwrap();
        assert!(!w.contains(id));
        assert_eq!(
            step.files,
            vec![FileWrite {
                path: "prefabs/a.prefab.ron".into(),
                expected: Some(b"new".to_vec()),
                contents: None,
            }]
        );
        // Undo deletes the file only while it still holds what the step wrote.
        assert!(step.files[0].applies_to(Some(b"new")));
        assert!(!step.files[0].applies_to(Some(b"edited later")));
        assert!(!step.files[0].applies_to(None));
        let step = h.redo(&mut w, &mut s).unwrap();
        assert!(w.contains(id));
        assert_eq!(
            step.files,
            vec![FileWrite {
                path: "prefabs/a.prefab.ron".into(),
                expected: None,
                contents: Some(b"new".to_vec()),
            }]
        );
        // Redo recreates it only if nothing appeared there meanwhile.
        assert!(step.files[0].applies_to(None));
        assert!(!step.files[0].applies_to(Some(b"someone else's file")));
        // A change that only writes files is still a step.
        let snap = Snapshot::capture(&w, &s);
        let only = Change::diff_with_files(
            "Apply",
            &snap,
            &snap,
            vec![FileChange {
                path: "p".into(),
                before: Some(b"1".to_vec()),
                after: Some(b"2".to_vec()),
            }],
        );
        assert!(only.is_some());
        assert!(Change::diff_with_files("Nothing", &snap, &snap, Vec::new()).is_none());
    }

    #[test]
    fn renames_report_the_move_in_each_direction() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(10);
        let snap = Snapshot::capture(&w, &s);
        // A move is a step even when no entity references the file.
        let change = Change::file_move(
            "Rename",
            &snap,
            &snap,
            "scenes/a.scene.ron",
            "scenes/b.scene.ron",
        );
        assert!(!change.is_document_change());
        assert!(change.files().is_empty(), "moves keep no file snapshots");
        h.push(change);
        assert_eq!(
            h.undo_move(),
            Some(("scenes/b.scene.ron".into(), "scenes/a.scene.ron".into()))
        );
        let undo = h.undo(&mut w, &mut s).unwrap();
        assert_eq!(
            undo.moved,
            Some(("scenes/b.scene.ron".into(), "scenes/a.scene.ron".into()))
        );
        assert_eq!(
            h.redo_move(),
            Some(("scenes/a.scene.ron".into(), "scenes/b.scene.ron".into()))
        );
        let redo = h.redo(&mut w, &mut s).unwrap();
        assert!(redo.files.is_empty());
        assert_eq!(
            redo.moved,
            Some(("scenes/a.scene.ron".into(), "scenes/b.scene.ron".into()))
        );
        // Ordinary edits move nothing.
        edit(&mut w, &mut s, &mut h, "Spawn", |w, _| {
            w.spawn();
        });
        assert_eq!(h.undo(&mut w, &mut s).unwrap().moved, None);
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

    #[test]
    fn undoing_back_to_the_save_point_makes_the_document_clean() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(10);
        assert!(!h.is_dirty(), "a fresh history is the saved state");
        edit(&mut w, &mut s, &mut h, "A", |w, _| {
            w.spawn();
        });
        assert!(h.is_dirty());
        h.mark_saved();
        assert!(!h.is_dirty());
        edit(&mut w, &mut s, &mut h, "B", |w, _| {
            w.spawn();
        });
        edit(&mut w, &mut s, &mut h, "C", |w, _| {
            w.spawn();
        });
        assert!(h.is_dirty());
        h.undo(&mut w, &mut s);
        assert!(h.is_dirty());
        h.undo(&mut w, &mut s);
        assert!(!h.is_dirty(), "back at the saved state");
        h.undo(&mut w, &mut s);
        assert!(h.is_dirty(), "before the saved state");
        h.redo(&mut w, &mut s);
        assert!(!h.is_dirty(), "redo returns to the saved state");
        h.redo(&mut w, &mut s);
        assert!(h.is_dirty());
        // A new edit after undoing past the save point makes it unreachable.
        h.undo(&mut w, &mut s);
        h.undo(&mut w, &mut s);
        edit(&mut w, &mut s, &mut h, "D", |w, _| {
            w.spawn();
        });
        assert!(h.is_dirty());
        h.undo(&mut w, &mut s);
        assert!(h.is_dirty(), "the saved state was the one with A only");
        h.redo(&mut w, &mut s);
        assert!(h.is_dirty());
        assert_eq!(h.saved_at(), None, "the saved state is gone");
    }

    #[test]
    fn the_save_point_is_found_on_either_side() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(10);
        assert_eq!(h.saved_at(), Some(0), "opened: the saved state");
        for l in ["A", "B", "C"] {
            edit(&mut w, &mut s, &mut h, l, |w, _| {
                w.spawn();
            });
        }
        assert_eq!(h.saved_at(), Some(0), "three undos away");
        h.undo(&mut w, &mut s);
        h.mark_saved();
        assert_eq!(h.saved_at(), Some(2), "here");
        h.undo(&mut w, &mut s);
        assert_eq!(h.saved_at(), Some(2), "one redo away");
        h.mark_unsaved();
        assert_eq!(h.saved_at(), None);
    }

    #[test]
    fn steps_that_keep_the_document_do_not_change_the_dirty_state() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(10);
        let snap = Snapshot::capture(&w, &s);
        h.push(Change::file_move("Rename", &snap, &snap, "a.spk", "b.spk"));
        assert!(!h.is_dirty(), "moving an unreferenced file keeps the scene");
        let before = Snapshot::capture(&w, &s);
        w.spawn();
        let after = Snapshot::capture(&w, &s);
        h.push(
            Change::diff("Reload prefab", &before, &after)
                .unwrap()
                .non_document(),
        );
        assert!(!h.is_dirty());
        h.undo(&mut w, &mut s);
        h.undo(&mut w, &mut s);
        assert!(!h.is_dirty());
        h.redo(&mut w, &mut s);
        assert!(!h.is_dirty());
        // A change made outside the history sticks until the next save.
        h.mark_unsaved();
        assert!(h.is_dirty());
        h.undo(&mut w, &mut s);
        assert!(h.is_dirty());
        h.mark_saved();
        assert!(!h.is_dirty());
        // Opening a document clears the history and counts as saved.
        h.mark_unsaved();
        h.clear();
        assert!(!h.is_dirty());
    }

    #[test]
    fn trimming_the_history_keeps_the_save_point_honest() {
        let mut w = World::new();
        let mut s = SceneSettings::default();
        let mut h = History::new(2);
        for i in 0..4 {
            edit(&mut w, &mut s, &mut h, &format!("{i}"), |w, _| {
                w.spawn();
            });
        }
        // The saved (empty) state fell off the stack: undoing everything
        // that is left never claims to be at it.
        h.undo(&mut w, &mut s);
        h.undo(&mut w, &mut s);
        assert_eq!(h.undo_len(), 0);
        assert!(h.is_dirty());
        h.redo(&mut w, &mut s);
        h.mark_saved();
        h.redo(&mut w, &mut s);
        h.undo(&mut w, &mut s);
        assert!(!h.is_dirty());
    }

    #[test]
    fn edits_are_named_after_what_changed() {
        use ember_core::{FieldValue, Script};
        let fresh = || {
            let mut w = World::new();
            let door = w.spawn_named("Door");
            w.insert(door, Transform::default()).unwrap();
            w.insert(door, Script::new("scripts/door.spk")).unwrap();
            let other = w.spawn_named("Other");
            w.insert(other, Transform::default()).unwrap();
            (w, door, other)
        };
        let (w, door, other) = fresh();
        let settings = SceneSettings::default();
        let before = Snapshot::capture(&w, &settings);
        let edit = |f: &dyn Fn(&mut World)| {
            let (mut w2, _, _) = fresh();
            f(&mut w2);
            describe_edit(&before, &Snapshot::capture(&w2, &settings))
        };
        assert_eq!(
            edit(&|w| {
                w.get_mut::<Script>(door)
                    .unwrap()
                    .fields
                    .insert("open_height".into(), FieldValue::Float(2.0));
            })
            .as_deref(),
            Some("Set Door › Script › Open Height")
        );
        assert_eq!(
            edit(&|w| w.get_mut::<Transform>(door).unwrap().translation.x = 1.0).as_deref(),
            Some("Set Door › Transform › Position")
        );
        assert_eq!(
            edit(&|w| {
                let mut t = w.get_mut::<Transform>(door).unwrap();
                t.translation.x = 1.0;
                t.scale.y = 2.0;
            })
            .as_deref(),
            Some("Set Door › Transform")
        );
        assert_eq!(
            edit(&|w| {
                w.get_mut::<Transform>(door).unwrap().scale.y = 2.0;
                w.get_mut::<Transform>(other).unwrap().scale.y = 2.0;
            })
            .as_deref(),
            Some("Set 2 objects › Transform › Scale")
        );
        assert_eq!(
            edit(&|w| {
                w.get_mut::<Transform>(door).unwrap().scale.y = 2.0;
                w.get_mut::<Script>(door).unwrap().disabled = true;
            })
            .as_deref(),
            Some("Edit Door")
        );
        assert_eq!(edit(&|_| {}), None, "nothing changed");
        assert_eq!(
            edit(&|w| {
                w.spawn_named("New");
            }),
            None,
            "entities added: the caller names it"
        );
    }
}
