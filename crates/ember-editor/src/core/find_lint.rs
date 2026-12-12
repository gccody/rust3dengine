//! Script-checker warnings the compiler cannot give: a literal entity name
//! (`world.find("Player")`) or tag (`has_tag("player")`,
//! `world.find_tagged("player")`, `world.find_all("coin")`, an
//! `export var target_tag: str = "player"` default) that nothing in the
//! project has, and a literal script field (`rules.get_int("scroe")`,
//! `door.set_bool("open", true)`, `has_field("won")`) that no script of the
//! project exports, or exports with a type the accessor cannot read.
//!
//! Fields are looked up by a string at run time too: `get_float("hp")` on
//! an entity whose script calls the field `health` fails only when that
//! line runs (often in a collision, minutes into a play test), and
//! `has_field("won")` is quietly false forever. The checker knows every
//! `export var` of the project's scripts (and the field values scenes and
//! prefabs store), so it warns with the closest exported name as a quick
//! fix, and names the right accessor when the type is wrong (`get_bool` of
//! a `float` field).
//!
//! `world.find` looks an entity up by name at run time and returns an
//! invalid entity when nothing matches, and a tag nobody carries makes
//! `has_tag` false forever, so a script written for an entity called
//! `Player`, or for a player tagged `player`, compiles cleanly and then does
//! nothing — in a beginner's game whose player is an untagged ball called
//! `Ball`, with "No problems" shown above the code a moment earlier. The
//! editor knows the project's entities, so it checks every literal name and
//! tag against them and warns (with the closest existing one as a quick
//! fix).
//!
//! What counts as existing: the entities of the open worlds (the edited
//! scene, the running game), the project's scene and prefab files, and what
//! the project's scripts create at run time — names they give
//! (`world.spawn("Boss")`, `e.name = "Boss"`, `world.spawn_primitive("cube",
//! …)` names a `Cube`), the root and node names of the models they spawn by
//! a literal path (`world.spawn_model("models/car.glb", …)`) and the tags
//! they add (`e.add_tag("enemy")`). A script that tags or names entities
//! with computed strings (a level builder calling `add_tag(kind)` with
//! `"dirt"` passed down to it) may use any of its string literals, so they
//! all count. Names built from strings elsewhere cannot be known; they give
//! a warning, never an error.
//!
//! The check must stay cheap: the script editor re-checks on every edit, on
//! the GUI thread. Names are first looked up in the open worlds (no I/O).
//! Only a name missing there needs the project, whose facts are gathered
//! into one snapshot that is reused until the editor writes or deletes a
//! project file ([`project_files_changed`]) or another program changes one;
//! each file is parsed once and re-read only when its size or modification
//! time changes. Typing next to an unresolved name therefore costs a set
//! lookup, not a walk of the project.
//!
//! Files other programs change (a text editor, a checkout) are noticed by
//! the editor's disk watcher ([`super::watcher`], started by
//! [`EditorCore::watch_disk`](super::EditorCore::watch_disk) in the GUI and
//! in headless mode alike): it counts every change the operating system
//! reports in the project, and a snapshot is trusted only while the count
//! stands still, so the next check after a change (an RPC client's
//! `script.check` too) reads the project again. The GUI also looks at the
//! files itself ([`NameIndex::watch`], when the watcher wakes it and about
//! once a second, which catches file systems that report nothing): it
//! compares the stamps of the files the snapshot read and of the folders
//! that hold project files (a new or deleted file changes its folder's
//! time), with no walk of the project. Times are coarse (a change in the
//! same clock tick as the read keeps the time the snapshot recorded), so a
//! snapshot or file whose times are within [`RACY_WINDOW`] of its read is
//! read again at the next look. When the names or tags it finds
//! differ, [`NameIndex::version`] moves on and the open scripts are checked
//! again. Without a disk watcher (it could not start, or an `EditorCore`
//! embedded without one) a snapshot is trusted for at most [`MAX_AGE`]
//! (with one, for at most [`WATCHED_MAX_AGE`]).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::scene::{EntityRecord, Prefab, SceneFile};
use ember_runtime::core::{Name, Tags, World};
use ember_runtime::spark::lexer::{Token, TokenKind, tokenize};
use ember_runtime::spark::{self, Span};
use ember_runtime::{ScriptDiagnostic, script_diagnostics};

/// Animation graph files (their parameters and states are names scripts
/// use).
const ANIM_GRAPH_EXTENSION: &str = ".animgraph.ron";

/// Scene, prefab and script files larger than this are not read for names.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// How long a project snapshot is trusted without the editor writing a
/// file while no watcher looks at the files (no disk watcher and no
/// [`NameIndex::watch`]): files changed by other programs are then seen
/// after at most this long.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(5);

/// How long a project snapshot is trusted while the disk watcher counts no
/// change: a backstop for file systems that report no changes (network
/// shares), where nothing else looks at the files in headless mode.
const WATCHED_MAX_AGE: Duration = Duration::from_secs(60);

/// Most folders [`NameIndex::watch`] keeps an eye on; in a project with more,
/// snapshots also age out after [`MAX_AGE`] as without a watcher.
const MAX_WATCHED_FOLDERS: usize = 4096;

/// How close to the moment a snapshot was read a file or folder time must
/// be for [`NameIndex::watch`] not to trust it. File systems keep times
/// coarsely (NTFS takes them from a clock that ticks every 15.6 ms, FAT
/// every 2 s), so a change made in the same tick as the snapshot's read
/// leaves the time as the snapshot recorded it. Such a "racy" snapshot is
/// read again at each look until one is read clearly after its newest time
/// (the same rule as git's racy-clean index entries): at most a few extra
/// reads after a change, never a missed change.
const RACY_WINDOW: Duration = Duration::from_secs(2);

/// Whether a file system time `stamp` is too close to `read_at` to tell a
/// later change apart (see [`RACY_WINDOW`]). Times far in the future (a
/// wrong clock) are not racy, so they cannot make every look a read.
fn racy(stamp: SystemTime, read_at: SystemTime) -> bool {
    let after_start = read_at
        .checked_sub(RACY_WINDOW)
        .is_none_or(|start| stamp >= start);
    let before_end = read_at
        .checked_add(RACY_WINDOW)
        .is_none_or(|end| stamp <= end);
    after_start && before_end
}

/// Bumped whenever the editor writes or deletes a project file.
static PROJECT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Tells the name index that a project file changed (the editor wrote or
/// deleted it), so the next check reads the project again.
pub(crate) fn project_files_changed() {
    PROJECT_GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// What the project's files say about entity names and tags.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ProjectNames {
    /// Entity names in scene and prefab files.
    pub(crate) entities: BTreeSet<String>,
    /// Names the project's scripts give entities at run time (see the
    /// module docs).
    pub(crate) given: BTreeSet<String>,
    /// Tags in scene files.
    pub(crate) scene_tags: BTreeSet<String>,
    /// Tags in prefab files (instances can be spawned into any scene).
    pub(crate) prefab_tags: BTreeSet<String>,
    /// Tags the project's scripts add (`add_tag("…")`).
    pub(crate) script_tags: BTreeSet<String>,
    /// The fields the project's scripts export, with every type they are
    /// declared with (`None`: a type no accessor reads, or not known).
    pub(crate) script_fields: BTreeMap<String, BTreeSet<Option<FieldType>>>,
    /// Script fields scene and prefab files store values for.
    pub(crate) stored_fields: BTreeSet<String>,
    /// Every file of the project (asset paths), for checks of the paths
    /// scripts pass to the engine (see [`super::name_check`]).
    pub(crate) files: BTreeSet<String>,
    /// Parameters of the project's animation graphs.
    pub(crate) anim_params: BTreeSet<String>,
    /// States of the project's animation graphs.
    pub(crate) anim_states: BTreeSet<String>,
}

impl ProjectNames {
    /// Every name an entity of the project can have.
    fn names(&self) -> impl Iterator<Item = &String> {
        self.entities.iter().chain(&self.given)
    }

    /// Every tag an entity of the project can carry.
    fn tags(&self) -> impl Iterator<Item = &String> {
        self.scene_tags
            .iter()
            .chain(&self.prefab_tags)
            .chain(&self.script_tags)
    }
}

/// What one file contributes.
#[derive(Debug, Default)]
struct FileFacts {
    /// Entity names (scene, prefab, model) or names a script gives.
    names: BTreeSet<String>,
    /// Tags (scene, prefab) or tags a script adds.
    tags: BTreeSet<String>,
    /// Models a script spawns by a literal path.
    models: BTreeSet<String>,
    /// A script's `export var`s and their types, or the script fields a
    /// scene or prefab stores values for (type unknown).
    fields: BTreeMap<String, Option<FieldType>>,
    /// An animation graph's parameters.
    params: BTreeSet<String>,
    /// An animation graph's states (every layer).
    states: BTreeSet<String>,
}

/// A file's facts with the stamp they were read at.
#[derive(Debug)]
struct Stamped {
    size: Option<u64>,
    modified: Option<SystemTime>,
    /// The time was too close to the read to vouch for the facts
    /// ([`RACY_WINDOW`]): the file is parsed again next time.
    racy: bool,
    facts: Arc<FileFacts>,
}

/// The project's facts as of one moment.
#[derive(Debug)]
struct Snapshot {
    taken: Instant,
    generation: u64,
    names: Arc<ProjectNames>,
    /// Modification times of the folders holding project files when the
    /// snapshot was taken (a file added or removed changes its folder's).
    folders: BTreeMap<String, Option<SystemTime>>,
    /// `false` when the project has more folders than are watched.
    watchable: bool,
    /// A file or folder time was too close to the read to be trusted
    /// ([`RACY_WINDOW`]): the next [`NameIndex::watch`] reads again.
    racy: bool,
    /// The project folder's own time, taken by the first [`NameIndex::watch`].
    root: Option<Option<SystemTime>>,
    /// The disk watcher's change count when the snapshot was taken (`None`
    /// without a watcher).
    disk: Option<u64>,
}

/// Cache of the project's entity names and tags (see the module docs).
#[derive(Debug)]
pub(crate) struct NameIndex {
    files: RefCell<BTreeMap<String, Stamped>>,
    snapshot: RefCell<Option<Snapshot>>,
    /// The counter of project file writes the snapshot follows: the
    /// process-wide [`PROJECT_GENERATION`], or a test's own counter, so tests
    /// that write files in parallel cannot invalidate another test's cache.
    generation: &'static AtomicU64,
    /// Moves on whenever a new snapshot finds different names or tags.
    version: Cell<u64>,
    /// When [`NameIndex::watch`] last looked at the files.
    watched: Cell<Option<Instant>>,
    /// The disk watcher's change counter ([`NameIndex::follow_disk`]).
    disk: Option<Arc<AtomicU64>>,
}

impl Default for NameIndex {
    fn default() -> Self {
        Self {
            files: RefCell::default(),
            snapshot: RefCell::default(),
            generation: &PROJECT_GENERATION,
            version: Cell::new(0),
            watched: Cell::new(None),
            disk: None,
        }
    }
}

impl NameIndex {
    /// An index that follows its own write counter instead of the
    /// process-wide one (tests).
    #[cfg(test)]
    fn with_generation(generation: &'static AtomicU64) -> Self {
        Self {
            generation,
            ..Self::default()
        }
    }

    /// Trusts snapshots while the disk watcher's change counter `changes`
    /// ([`super::watcher::ProjectWatcher::changes`]) stands still. Forgets
    /// the current snapshot: what changed before the watcher started is not
    /// counted.
    pub(crate) fn follow_disk(&mut self, changes: Arc<AtomicU64>) {
        self.disk = Some(changes);
        *self.snapshot.get_mut() = None;
    }

    /// The disk watcher's change count (`None` without a watcher).
    fn disk_count(&self) -> Option<u64> {
        self.disk.as_ref().map(|c| c.load(Ordering::Acquire))
    }

    /// The project's names and tags: the cached snapshot while it is fresh,
    /// otherwise a new one.
    pub(crate) fn project(&self, assets: &dyn AssetSource) -> Arc<ProjectNames> {
        let generation = self.generation.load(Ordering::Relaxed);
        let disk = self.disk_count();
        // A disk watcher vouches for the files until it counts a change (for
        // at most a minute: some file systems report nothing); without one, a
        // look at the files a moment ago does, and otherwise the snapshot
        // ages out.
        let watched = self.watched.get().is_some_and(|w| w.elapsed() < MAX_AGE);
        let fresh = |s: &Snapshot| match disk {
            Some(_) => s.disk == disk && s.taken.elapsed() < WATCHED_MAX_AGE,
            None => (watched && s.watchable) || s.taken.elapsed() < MAX_AGE,
        };
        if let Some(s) = self.snapshot.borrow().as_ref()
            && s.generation == generation
            && fresh(s)
        {
            return s.names.clone();
        }
        self.take_snapshot(assets, generation)
    }

    /// Reads the project into a new snapshot (unchanged files are not
    /// parsed again), moving [`Self::version`] on when its names or tags
    /// differ from the last one's.
    fn take_snapshot(&self, assets: &dyn AssetSource, generation: u64) -> Arc<ProjectNames> {
        // Counted before the files are read, so a change during the read is
        // seen by the next check.
        let disk = self.disk_count();
        let read_at = SystemTime::now();
        let (names, folders) = self.read_project(assets);
        let watchable = folders.len() <= MAX_WATCHED_FOLDERS;
        let racy = folders.values().flatten().any(|&t| racy(t, read_at))
            || self.files.borrow().values().any(|f| f.racy);
        let names = Arc::new(names);
        let mut snapshot = self.snapshot.borrow_mut();
        if snapshot.as_ref().is_none_or(|s| *s.names != *names) {
            self.version.set(self.version.get().wrapping_add(1));
        }
        *snapshot = Some(Snapshot {
            taken: Instant::now(),
            generation,
            names: names.clone(),
            folders,
            watchable,
            racy,
            root: None,
            disk,
        });
        names
    }

    /// Changes whenever the project's names or tags (as far as the checks
    /// have read them) change: the script editor checks open scripts again.
    pub(crate) fn version(&self) -> u64 {
        self.version.get()
    }

    /// A look at the project's files (the GUI calls it when the disk watcher
    /// wakes it and about once a second): when the disk watcher counted a
    /// change, a file the snapshot read, a folder holding project files or
    /// the project folder `root` itself changed, or the editor wrote a file,
    /// the project is read again at once. Costs one `stat` per
    /// file and folder, never a walk. Returns `true` when the names or tags
    /// changed ([`Self::version`] moved on).
    pub(crate) fn watch(&self, assets: &dyn AssetSource, root: &Path) -> bool {
        self.watched.set(Some(Instant::now()));
        let generation = self.generation.load(Ordering::Relaxed);
        // Taken before the files are read, so a change during the read is
        // seen at the next look.
        let root_now = std::fs::metadata(root).and_then(|m| m.modified()).ok();
        let stale = {
            let mut snapshot = self.snapshot.borrow_mut();
            let Some(s) = snapshot.as_mut() else {
                // Nothing read yet: the first check reads the project.
                return false;
            };
            if s.root.is_none() && root_now.is_some_and(|t| racy(t, SystemTime::now())) {
                // The folder's time cannot vouch for this look either.
                s.racy = true;
            }
            let root_moved = *s.root.get_or_insert(root_now) != root_now;
            s.generation != generation
                || s.racy
                || (s.disk.is_some() && s.disk != self.disk_count())
                || root_moved
                || s.folders.iter().any(|(f, t)| assets.modified(f) != *t)
                || self
                    .files
                    .borrow()
                    .iter()
                    .any(|(p, f)| assets.modified(p) != f.modified || assets.size(p) != f.size)
        };
        if !stale {
            return false;
        }
        let before = self.version.get();
        self.take_snapshot(assets, generation);
        if let Some(s) = self.snapshot.borrow_mut().as_mut() {
            s.root = Some(root_now);
            if root_now.is_some_and(|t| racy(t, SystemTime::now())) {
                s.racy = true;
            }
        }
        self.version.get() != before
    }

    /// Forgets the snapshot (the next [`NameIndex::project`] reads the
    /// project again; unchanged files are not parsed again).
    #[cfg(test)]
    pub(crate) fn invalidate(&self) {
        *self.snapshot.borrow_mut() = None;
    }

    /// The project's names and tags, and the times of the folders holding
    /// its files.
    fn read_project(
        &self,
        assets: &dyn AssetSource,
    ) -> (ProjectNames, BTreeMap<String, Option<SystemTime>>) {
        let listed = assets.list();
        let mut folders = BTreeMap::new();
        for path in &listed {
            let mut dir = path.as_str();
            while let Some((parent, _)) = dir.rsplit_once('/') {
                if folders.contains_key(parent) || folders.len() > MAX_WATCHED_FOLDERS {
                    break;
                }
                folders.insert(parent.to_string(), assets.modified(parent));
                dir = parent;
            }
        }
        let mut out = ProjectNames {
            files: listed.iter().cloned().collect(),
            ..ProjectNames::default()
        };
        let paths: Vec<String> = listed
            .into_iter()
            .filter(|p| {
                p.ends_with(".scene.ron")
                    || p.ends_with(".prefab.ron")
                    || p.ends_with(".spk")
                    || p.ends_with(ANIM_GRAPH_EXTENSION)
            })
            .collect();
        let mut models = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for path in &paths {
            let facts = self.facts(assets, path);
            seen.insert(path.clone());
            if path.ends_with(ANIM_GRAPH_EXTENSION) {
                out.anim_params.extend(facts.params.iter().cloned());
                out.anim_states.extend(facts.states.iter().cloned());
            } else if path.ends_with(".spk") {
                out.given.extend(facts.names.iter().cloned());
                out.script_tags.extend(facts.tags.iter().cloned());
                models.extend(facts.models.iter().cloned());
                for (field, ty) in &facts.fields {
                    out.script_fields
                        .entry(field.clone())
                        .or_default()
                        .insert(*ty);
                }
            } else {
                out.stored_fields.extend(facts.fields.keys().cloned());
                out.entities.extend(facts.names.iter().cloned());
                if path.ends_with(".prefab.ron") {
                    out.prefab_tags.extend(facts.tags.iter().cloned());
                } else {
                    out.scene_tags.extend(facts.tags.iter().cloned());
                }
            }
        }
        for model in models {
            if !assets.exists(&model) {
                continue;
            }
            let facts = self.facts(assets, &model);
            seen.insert(model);
            out.given.extend(facts.names.iter().cloned());
        }
        self.files.borrow_mut().retain(|p, _| seen.contains(p));
        (out, folders)
    }

    /// The facts of one file, parsed again only when its stamp changed.
    fn facts(&self, assets: &dyn AssetSource, path: &str) -> Arc<FileFacts> {
        let size = assets.size(path);
        let modified = assets.modified(path);
        if let Some(c) = self.files.borrow().get(path)
            && c.size == size
            && c.modified == modified
            && !c.racy
        {
            return c.facts.clone();
        }
        let read_at = SystemTime::now();
        let facts = Arc::new(read_facts(assets, path, size));
        self.files.borrow_mut().insert(
            path.to_string(),
            Stamped {
                size,
                modified,
                racy: modified.is_some_and(|t| racy(t, read_at)),
                facts: facts.clone(),
            },
        );
        facts
    }
}

/// What a scene, prefab, script or model file says (nothing when it cannot
/// be read or parsed: a broken file is reported elsewhere, not by a lint).
fn read_facts(assets: &dyn AssetSource, path: &str, size: Option<u64>) -> FileFacts {
    if size.is_some_and(|s| s > MAX_FILE_BYTES) {
        return FileFacts::default();
    }
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".glb") || lower.ends_with(".gltf") {
        let Ok(layout) = ember_runtime::render::load_model_nodes(assets, path) else {
            return FileFacts::default();
        };
        let mut names: BTreeSet<String> = layout.nodes.iter().map(|n| n.name.clone()).collect();
        // `world.spawn_model` names the root after the file.
        names.insert(path.rsplit('/').next().unwrap_or(path).to_string());
        return FileFacts {
            names,
            ..FileFacts::default()
        };
    }
    let Ok(text) = assets.read_string(path) else {
        return FileFacts::default();
    };
    if lower.ends_with(ANIM_GRAPH_EXTENSION) {
        let Ok(graph) = ember_runtime::core::anim_graph::parse_graph(&text) else {
            return FileFacts::default();
        };
        return FileFacts {
            params: graph.parameters.into_iter().map(|p| p.name).collect(),
            states: graph
                .layers
                .into_iter()
                .flat_map(|l| l.states)
                .map(|s| s.name)
                .collect(),
            ..FileFacts::default()
        };
    }
    if lower.ends_with(".spk") {
        let s = scan(&text);
        return FileFacts {
            names: s.given_names,
            tags: s.added_tags,
            models: s.models,
            fields: s.exports,
            ..FileFacts::default()
        };
    }
    let records: Option<Vec<EntityRecord>> = if lower.ends_with(".prefab.ron") {
        Prefab::from_ron_with_warnings(&text)
            .ok()
            .map(|(p, _)| p.entities)
    } else {
        SceneFile::from_ron_with_warnings(&text)
            .ok()
            .map(|(s, _)| s.entities)
    };
    let mut facts = FileFacts::default();
    for r in records.unwrap_or_default() {
        if let Some(Name(n)) = r.name {
            facts.names.insert(n);
        }
        if let Some(Tags(t)) = r.tags {
            facts.tags.extend(t);
        }
        if let Some(script) = &r.script {
            for slot in script.slots() {
                for field in slot.fields.keys() {
                    facts.fields.entry(field.clone()).or_insert(None);
                }
            }
        }
    }
    facts
}

/// A literal a script looks something up by, with the span of the string
/// literal (quotes included).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lookup {
    /// The name or tag.
    pub(crate) text: String,
    /// Where the string literal is.
    pub(crate) span: Span,
    /// What looks it up.
    pub(crate) by: LookupKind,
}

/// The ways a script looks entities up by a literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookupKind {
    /// `world.find("Name")`.
    Find,
    /// `x.has_tag("tag")`.
    HasTag,
    /// `world.find_tagged("tag")`.
    FindTagged,
    /// `world.find_all("tag")`.
    FindAll,
    /// `export var target_tag: str = "tag"` (a field naming a tag).
    TagField,
}

impl LookupKind {
    fn is_tag(self) -> bool {
        self != Self::Find
    }

    /// What happens at run time when nothing matches.
    fn consequence(self) -> &'static str {
        match self {
            Self::Find => "`world.find` will return an invalid entity",
            Self::HasTag => "`has_tag` will never be true",
            Self::FindTagged => "`world.find_tagged` will return an invalid entity",
            Self::FindAll => "`world.find_all` will return an empty list",
            Self::TagField => "nothing will match this default",
        }
    }
}

/// What a script's source says about names and tags.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Scan {
    /// Literal lookups.
    pub(crate) lookups: Vec<Lookup>,
    /// Names the script gives entities.
    pub(crate) given_names: BTreeSet<String>,
    /// Tags the script adds.
    pub(crate) added_tags: BTreeSet<String>,
    /// Models the script spawns by a literal path.
    pub(crate) models: BTreeSet<String>,
    /// Script fields read or written by a literal name.
    pub(crate) fields: Vec<FieldUse>,
    /// The script's own `export var`s and their declared types.
    pub(crate) exports: BTreeMap<String, Option<FieldType>>,
}

/// The value types the field accessors read and write (`get_float`,
/// `set_vec3`, …), as Spark spells them.
pub(crate) const FIELD_TYPES: [&str; 8] = [
    "float", "int", "bool", "str", "vec2", "vec3", "quat", "entity",
];

/// A field type the accessors know (one of [`FIELD_TYPES`]).
pub(crate) type FieldType = &'static str;

/// Host modules with typed functions named like the field accessors
/// (`save.set_int("score", 3)` stores a save-game key, not a field).
const ACCESSOR_LOOKALIKE_MODULES: [&str; 2] = ["save", "prefs"];

/// How a script uses a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldVerb {
    /// `x.get_float("hp")`.
    Get,
    /// `x.set_float("hp", v)`.
    Set,
    /// `x.has_field("hp")`.
    Has,
}

/// A script field read or written by a literal name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FieldUse {
    /// The field's name.
    pub(crate) text: String,
    /// Where the string literal is.
    pub(crate) span: Span,
    /// What the script does with it.
    pub(crate) verb: FieldVerb,
    /// The accessor's type (`None` for `has_field`).
    pub(crate) ty: Option<FieldType>,
}

impl FieldUse {
    /// The accessor as written (`get_float`).
    fn accessor(&self) -> String {
        match (self.verb, self.ty) {
            (FieldVerb::Get, Some(t)) => format!("get_{t}"),
            (FieldVerb::Set, Some(t)) => format!("set_{t}"),
            _ => "has_field".into(),
        }
    }

    /// Whether the accessor works on a field declared as `declared`: the
    /// same type, an `int` field read as a float, or a float field given an
    /// int (the engine converts ints to floats, never back).
    fn accepts(&self, declared: FieldType) -> bool {
        match (self.verb, self.ty) {
            (FieldVerb::Has, _) | (_, None) => true,
            (FieldVerb::Get, Some(t)) => t == declared || (t == "float" && declared == "int"),
            (FieldVerb::Set, Some(t)) => t == declared || (t == "int" && declared == "float"),
        }
    }
}

/// The type of an accessor name: `Some((verb, type))` for `get_float`,
/// `set_vec3`, `has_field`.
fn field_accessor(name: &str) -> Option<(FieldVerb, Option<FieldType>)> {
    if name == "has_field" {
        return Some((FieldVerb::Has, None));
    }
    let (verb, ty) = if let Some(t) = name.strip_prefix("get_") {
        (FieldVerb::Get, t)
    } else {
        (FieldVerb::Set, name.strip_prefix("set_")?)
    };
    FIELD_TYPES
        .iter()
        .find(|f| **f == ty)
        .map(|f| (verb, Some(*f)))
}

/// The accessor type of a declared export type (`float`; an asset type such
/// as `prefab` is a `str` path); `None` for types no accessor reads (enums,
/// structs, arrays).
fn field_type_of(declared: &str) -> Option<FieldType> {
    FIELD_TYPES
        .iter()
        .find(|f| **f == declared)
        .copied()
        .or_else(|| ember_runtime::bindings::asset_type_extensions(declared).map(|_| "str"))
        .or_else(|| {
            ember_runtime::bindings::VALUE_TYPES
                .iter()
                .find(|(n, _)| *n == declared)
                .and_then(|(_, t)| FIELD_TYPES.iter().find(|f| **f == t.to_string()).copied())
        })
}

/// The type of an export declared without one, from its initializer's
/// first tokens (`= 10.0`, `= -3`, `= vec3(…)`, `= "x"`).
fn inferred_type(tokens: &[Token]) -> Option<FieldType> {
    let first = match tokens.first().map(|t| &t.kind) {
        Some(TokenKind::Minus) => tokens.get(1).map(|t| &t.kind),
        k => k,
    };
    match first? {
        TokenKind::Float(_) => Some("float"),
        TokenKind::Int(_) => Some("int"),
        TokenKind::True | TokenKind::False => Some("bool"),
        TokenKind::Str(_) => Some("str"),
        TokenKind::Ident(f) if tokens.get(1).is_some_and(|t| t.kind == TokenKind::LParen) => {
            ["vec2", "vec3", "quat"].into_iter().find(|t| t == f)
        }
        _ => None,
    }
}

/// `ns . f ( "text"` starting at token `i`: the string token.
fn literal_arg<'a>(tokens: &'a [Token], i: usize, ns: Option<&str>, f: &str) -> Option<&'a Token> {
    let t = tokens.get(i..i + 5)?;
    let receiver = match (&t[0].kind, ns) {
        (TokenKind::Ident(a), Some(ns)) => a == ns,
        // Any receiver (`other.has_tag`): the dot is what matters.
        (_, None) => true,
        _ => false,
    };
    match (&t[1].kind, &t[2].kind, &t[3].kind, &t[4].kind) {
        (TokenKind::Dot, TokenKind::Ident(b), TokenKind::LParen, TokenKind::Str(_))
            if receiver && b == f =>
        {
            Some(&t[4])
        }
        _ => None,
    }
}

/// Like [`literal_arg`], but the call has only the literal argument.
fn only_literal_arg<'a>(
    tokens: &'a [Token],
    i: usize,
    ns: Option<&str>,
    f: &str,
) -> Option<&'a Token> {
    literal_arg(tokens, i, ns, f).filter(|_| {
        tokens
            .get(i + 5)
            .is_some_and(|t| t.kind == TokenKind::RParen)
    })
}

fn str_of(t: &Token) -> Option<&str> {
    match &t.kind {
        TokenKind::Str(s) => Some(s),
        _ => None,
    }
}

/// The literal lookups of `source` and the names, tags and models it
/// creates (see the module docs).
pub(crate) fn scan(source: &str) -> Scan {
    let (tokens, _) = tokenize(source);
    let mut out = Scan::default();
    let mut lookup = |t: &Token, by| {
        if let Some(text) = str_of(t)
            && !text.is_empty()
        {
            out.lookups.push(Lookup {
                text: text.to_string(),
                span: t.span,
                by,
            });
        }
    };
    let mut given = BTreeSet::new();
    let mut added = BTreeSet::new();
    let mut models = BTreeSet::new();
    for i in 0..tokens.len() {
        for (ns, f, by) in [
            (Some("world"), "find", LookupKind::Find),
            (Some("world"), "find_tagged", LookupKind::FindTagged),
            (Some("world"), "find_all", LookupKind::FindAll),
            (None, "has_tag", LookupKind::HasTag),
        ] {
            if let Some(t) = only_literal_arg(&tokens, i, ns, f) {
                lookup(t, by);
            }
        }
        if let Some(t) = only_literal_arg(&tokens, i, Some("world"), "spawn")
            .or_else(|| only_literal_arg(&tokens, i, None, "add_tag"))
            && let Some(text) = str_of(t)
        {
            if matches!(&tokens[i + 2].kind, TokenKind::Ident(f) if f == "add_tag") {
                added.insert(text.to_string());
            } else {
                given.insert(text.to_string());
            }
        }
        if let Some(t) = literal_arg(&tokens, i, Some("world"), "spawn_primitive")
            && let Some(p) =
                str_of(t).and_then(|s| ember_runtime::bindings::parse_primitive(s).ok())
        {
            given.insert(format!("{p:?}"));
        }
        if let Some(t) = literal_arg(&tokens, i, Some("world"), "spawn_model")
            && let Some(path) = str_of(t)
            && let Ok(path) = ember_runtime::core::assets::normalize_path(path)
        {
            models.insert(path);
        }
        // `.name = "Boss"`
        if let Some(t) = tokens.get(i..i + 4)
            && t[0].kind == TokenKind::Dot
            && t[1].kind == TokenKind::Ident("name".into())
            && t[2].kind == TokenKind::Assign
            && let Some(text) = str_of(&t[3])
        {
            given.insert(text.to_string());
        }
        // `x.get_float("hp")`, `x.set_int("score", …)`, `x.has_field("won")`
        if let Some(t) = tokens.get(i..i + 6)
            && t[1].kind == TokenKind::Dot
            && let TokenKind::Ident(f) = &t[2].kind
            && t[3].kind == TokenKind::LParen
            && let TokenKind::Str(field) = &t[4].kind
            && !field.is_empty()
            && !matches!(&t[0].kind, TokenKind::Ident(m) if ACCESSOR_LOOKALIKE_MODULES.contains(&m.as_str()))
            && let Some((verb, ty)) = field_accessor(f)
            && t[5].kind
                == if verb == FieldVerb::Set {
                    TokenKind::Comma
                } else {
                    TokenKind::RParen
                }
        {
            out.fields.push(FieldUse {
                text: field.clone(),
                span: t[4].span,
                verb,
                ty,
            });
        }
        // `export var hp: float = 10.0`, `export var hp = 10.0`
        if let Some(t) = tokens.get(i..i + 4)
            && t[0].kind == TokenKind::Export
            && t[1].kind == TokenKind::Var
            && let TokenKind::Ident(field) = &t[2].kind
        {
            let ty = match (&t[3].kind, tokens.get(i + 4).map(|t| &t.kind)) {
                (TokenKind::Colon, Some(TokenKind::Ident(declared))) => field_type_of(declared),
                (TokenKind::Assign, _) => inferred_type(&tokens[i + 4..]),
                _ => None,
            };
            out.exports.insert(field.clone(), ty);
        }
        // `export var target_tag: str = "player"`
        if let Some(t) = tokens.get(i..i + 7)
            && t[0].kind == TokenKind::Export
            && t[1].kind == TokenKind::Var
            && let TokenKind::Ident(field) = &t[2].kind
            && (field == "tag" || field.ends_with("_tag"))
            && t[3].kind == TokenKind::Colon
            && t[4].kind == TokenKind::Ident("str".into())
            && t[5].kind == TokenKind::Assign
        {
            lookup(&t[6], LookupKind::TagField);
        }
    }
    // A script that tags or names entities with computed strings (`e.add_tag(kind)`, a
    // level builder passing "dirt" down to it) may use any of its string literals:
    // they all count, so its tags and names are not reported as missing.
    let computed = |i: usize, f: &str| {
        i > 0
            && tokens.get(i..i + 4).is_some_and(|t| {
                t[0].kind == TokenKind::Dot
                    && t[1].kind == TokenKind::Ident(f.into())
                    && t[2].kind == TokenKind::LParen
                    && only_literal_arg(&tokens, i - 1, None, f).is_none()
            })
    };
    let named_computed = |i: usize| {
        tokens.get(i..i + 4).is_some_and(|t| {
            t[0].kind == TokenKind::Dot
                && t[1].kind == TokenKind::Ident("name".into())
                && t[2].kind == TokenKind::Assign
                && str_of(&t[3]).is_none()
        })
    };
    let literals = || {
        tokens
            .iter()
            .filter_map(str_of)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    if (0..tokens.len()).any(|i| computed(i, "add_tag")) {
        added.extend(literals());
    }
    if (0..tokens.len()).any(|i| computed(i, "spawn") || named_computed(i)) {
        given.extend(literals());
    }
    out.given_names = given;
    out.added_tags = added;
    out.models = models;
    out
}

/// The literal tags a script reacts to (`has_tag("…")`): what a trigger
/// script waits for.
pub(crate) fn checked_tags(source: &str) -> Vec<String> {
    scan(source)
        .lookups
        .into_iter()
        .filter(|l| l.by == LookupKind::HasTag)
        .map(|l| l.text)
        .collect()
}

/// Every tag carried by an entity of `world`.
pub(crate) fn world_tags(world: &World) -> BTreeSet<String> {
    world
        .ecs()
        .query::<&Tags>()
        .iter()
        .flat_map(|t| t.0.iter().cloned())
        .collect()
}

/// Warnings for the literal lookups of `source` (at `path`) that nothing
/// matches: no entity of `worlds` (the open scene, the running game), of
/// the project's scene and prefab files or created by the project's scripts
/// (this one included) has the name or tag.
pub(crate) fn find_warnings(
    index: &NameIndex,
    assets: &dyn AssetSource,
    worlds: &[&World],
    path: &str,
    source: &str,
) -> Vec<ScriptDiagnostic> {
    let scan = scan(source);
    let mut tags_here: Option<BTreeSet<String>> = None;
    let mut world_has = |l: &Lookup| {
        if l.by.is_tag() {
            if scan.added_tags.contains(&l.text) {
                return true;
            }
            tags_here
                .get_or_insert_with(|| worlds.iter().flat_map(|w| world_tags(w)).collect())
                .contains(&l.text)
        } else {
            scan.given_names.contains(&l.text)
                || worlds.iter().any(|w| w.find_by_name(&l.text).is_some())
        }
    };
    let missing: Vec<&Lookup> = scan.lookups.iter().filter(|l| !world_has(l)).collect();
    // A field this script exports itself, with a type the accessor reads,
    // needs no look at the project.
    let fields: Vec<&FieldUse> = scan
        .fields
        .iter()
        .filter(|f| {
            !scan
                .exports
                .get(&f.text)
                .is_some_and(|t| t.is_none_or(|t| f.accepts(t)))
        })
        .collect();
    if missing.is_empty() && fields.is_empty() {
        return Vec::new();
    }
    let project = index.project(assets);
    let mut names: BTreeSet<&str> = project.names().map(String::as_str).collect();
    let world_names: Vec<String> = worlds
        .iter()
        .flat_map(|w| {
            w.ecs()
                .query::<&Name>()
                .iter()
                .map(|n| n.0.clone())
                .collect::<Vec<_>>()
        })
        .collect();
    names.extend(world_names.iter().map(String::as_str));
    let mut tags: BTreeSet<&str> = project.tags().map(String::as_str).collect();
    let here = tags_here.unwrap_or_default();
    tags.extend(here.iter().map(String::as_str));
    let mut diags: Vec<spark::Diagnostic> = missing
        .into_iter()
        .filter(|l| {
            if l.by.is_tag() {
                !tags.contains(l.text.as_str())
            } else {
                !names.contains(l.text.as_str())
            }
        })
        .map(|l| {
            let (what, known) = if l.by.is_tag() {
                (
                    format!(
                        "no entity is tagged \"{}\" in this project's scenes and prefabs, and no script adds the tag",
                        l.text
                    ),
                    &tags,
                )
            } else {
                (
                    format!(
                        "no entity is named \"{}\" in this project's scenes and prefabs, and no script gives that name",
                        l.text
                    ),
                    &names,
                )
            };
            let mut d = spark::Diagnostic::warning(
                format!("{what}; {}", l.by.consequence()),
                l.span,
            );
            if let Some(close) = spark::did_you_mean(&l.text, known.iter().copied()) {
                d = d
                    .with_note(format!("help: did you mean \"{close}\"?"))
                    .with_replacement(format!("{close:?}"));
            }
            d.with_note(if l.by.is_tag() {
                format!(
                    "help: select the entity and type `{}` into + add tag in the inspector header",
                    l.text
                )
            } else {
                "help: rename the entity, or tag it and use `world.find_tagged(\"tag\")`, \
                 which keeps working when the entity is renamed"
                    .to_string()
            })
        })
        .collect();
    diags.extend(field_warnings(&fields, &project, &scan));
    script_diagnostics(path, source, &diags)
}

/// The fields the built-in script templates export (see [`field_warnings`]).
fn template_fields() -> &'static BTreeSet<String> {
    static FIELDS: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
    FIELDS.get_or_init(|| {
        crate::script_templates::SCRIPT_TEMPLATES
            .iter()
            .flat_map(|t| scan(t.source).exports.into_keys())
            .collect()
    })
}

/// Warnings for field accesses by a literal name (see the module docs): a
/// field no script of the project exports and no scene stores, or one every
/// script declares with a type the accessor cannot read. `scan` is the
/// script being checked (its unsaved text): its own exports count, and a
/// field it guards with `has_field("…")` is optional by design (a Door
/// template whose Switch is not in the project yet), so a missing one is
/// reported only when another exported name is close enough to be the
/// one meant. The fields of the built-in script templates count as known
/// (a Checkpoint sets the Spawn point's `respawn_position` before the
/// level has a Spawn point, behind a check that one exists), but only for
/// whether a field exists: their types are not this project's.
fn field_warnings(
    uses: &[&FieldUse],
    project: &ProjectNames,
    scan: &Scan,
) -> Vec<spark::Diagnostic> {
    let own = &scan.exports;
    let guarded: BTreeSet<&str> = scan
        .fields
        .iter()
        .filter(|f| f.verb == FieldVerb::Has)
        .map(|f| f.text.as_str())
        .collect();
    let mut out = Vec::new();
    for f in uses {
        let mut types: BTreeSet<Option<FieldType>> = project
            .script_fields
            .get(&f.text)
            .cloned()
            .unwrap_or_default();
        if let Some(t) = own.get(&f.text) {
            types.insert(*t);
        }
        let accessor = f.accessor();
        if types.is_empty()
            && !project.stored_fields.contains(&f.text)
            && !template_fields().contains(&f.text)
        {
            let consequence = match f.verb {
                FieldVerb::Has => "`has_field` will always be false".to_string(),
                _ => format!("`{accessor}` will fail when it runs"),
            };
            let known = project
                .script_fields
                .keys()
                .chain(&project.stored_fields)
                .chain(own.keys())
                .chain(template_fields())
                .map(String::as_str);
            let close = spark::did_you_mean(&f.text, known);
            if close.is_none() && guarded.contains(f.text.as_str()) {
                continue;
            }
            let mut d = spark::Diagnostic::warning(
                format!(
                    "no script in this project exports a field \"{}\"; {consequence}",
                    f.text
                ),
                f.span,
            );
            if let Some(close) = close {
                d = d
                    .with_note(format!("help: did you mean \"{close}\"?"))
                    .with_replacement(format!("{close:?}"));
            }
            out.push(d.with_note(format!(
                "help: fields are the other script's `export var`s, e.g. `export var {}: {} = …`",
                f.text,
                f.ty.unwrap_or("float")
            )));
            continue;
        }
        // Every script that exports it declares a type the accessor cannot
        // read or write (types no accessor knows, enums or structs, are
        // left alone).
        let declared: BTreeSet<FieldType> = types.iter().flatten().copied().collect();
        if declared.is_empty() || types.contains(&None) || declared.iter().any(|t| f.accepts(t)) {
            continue;
        }
        let list: Vec<&str> = declared.iter().copied().collect();
        let first = list[0];
        let right = match f.verb {
            FieldVerb::Set => format!("set_{first}"),
            _ => format!("get_{first}"),
        };
        out.push(
            spark::Diagnostic::warning(
                format!(
                    "the field \"{}\" is {} {} in this project's scripts; `{accessor}` will fail when it runs",
                    f.text,
                    article(first),
                    list.join(" or ")
                ),
                f.span,
            )
            .with_note(format!("help: use `{right}(\"{}\")`", f.text)),
        );
    }
    out
}

/// "an" before `int`, "a" before the other type names.
fn article(ty: &str) -> &'static str {
    if ty.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::assets::FsAssetSource;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn scan_finds_literal_lookups_and_what_scripts_create() {
        let src = "export var target_tag: str = \"hero\"\nexport var title: str = \"x\"\nfn on_start() {\n    let p = world.find(\"Player\")\n    let q = world.find(name)\n    let e = world.spawn(\"Enemy\")\n    e.name = \"Boss\"\n    e.add_tag(\"enemy\")\n    // world.find(\"Comment\")\n    let c = world.spawn_primitive(\"cube\", vec3(0, 0, 0))\n    let m = world.spawn_model(\"models/car.glb\", vec3(0, 0, 0))\n    let a = world.find_all(\"coin\")\n    let t = world.find_tagged(\"goal\")\n    if p.has_tag(\"player\") { print(\"x\") }\n    if p.has_tag(target_tag) { print(\"y\") }\n}\n";
        let s = scan(src);
        let lookups: Vec<(&str, LookupKind)> =
            s.lookups.iter().map(|l| (l.text.as_str(), l.by)).collect();
        assert_eq!(
            lookups,
            [
                ("hero", LookupKind::TagField),
                ("Player", LookupKind::Find),
                ("coin", LookupKind::FindAll),
                ("goal", LookupKind::FindTagged),
                ("player", LookupKind::HasTag),
            ]
        );
        assert_eq!((s.lookups[1].span.line, s.lookups[1].span.col), (4, 24));
        let set = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<BTreeSet<_>>();
        assert_eq!(s.given_names, set(&["Boss", "Cube", "Enemy"]));
        assert_eq!(s.added_tags, set(&["enemy"]));
        assert_eq!(s.models, set(&["models/car.glb"]));
        assert_eq!(checked_tags(src), ["player"]);
        // Tags and names computed at run time: every literal of the script may be one.
        let builder = "fn on_start() {\n    slab(\"dirt\")\n    let e = world.spawn(label(\"Gate\"))\n}\nfn slab(tag: str) {\n    world.spawn(\"Slab\").add_tag(tag)\n}\nfn label(s: str) -> str {\n    return s\n}\n";
        let s = scan(builder);
        assert!(s.added_tags.contains("dirt"), "{:?}", s.added_tags);
        assert!(s.given_names.contains("Gate"), "{:?}", s.given_names);
        let named = scan(
            "fn on_start() {\n    let e = world.spawn(\"A\")\n    e.name = \"Enemy \" + str(1)\n}\n",
        );
        assert!(
            named.given_names.contains("Enemy "),
            "{:?}",
            named.given_names
        );
    }

    fn write(dir: &Path, path: &str, text: &str) {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }

    #[test]
    fn warns_only_for_names_nobody_has() {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        let mut other = World::new();
        other.spawn_named("Exit Door");
        let scene = SceneFile::from_world(&other, "Level 2", Default::default());
        write(
            dir.path(),
            "scenes/level2.scene.ron",
            &scene.to_ron().unwrap(),
        );
        let mut open = World::new();
        open.spawn_named("Ball");
        open.spawn_named("Score");
        let index = NameIndex::default();
        let src = "fn on_start() {\n    let a = world.find(\"Score\")\n    let b = world.find(\"Exit Door\")\n    let c = world.find(\"Player\")\n    let d = world.find(\"Bal\")\n    let e = world.spawn(\"Ghost\")\n    let f = world.find(\"Ghost\")\n}\n";
        let d = find_warnings(&index, &assets, &[&open], "scripts/game.spk", src);
        assert_eq!(d.len(), 2, "{d:#?}");
        assert_eq!(d[0].line, 4);
        assert!(d[0].message.contains("\"Player\""), "{}", d[0].message);
        assert!(d[0].suggestion.is_none(), "nothing close to Player");
        assert!(
            d[0].help.iter().any(|h| h.contains("world.find_tagged")),
            "{:?}",
            d[0].help
        );
        assert_eq!(d[1].line, 5);
        assert_eq!(d[1].suggestion.as_deref(), Some("\"Ball\""));
        assert_eq!(d[1].replaces.as_deref(), Some("\"Bal\""));
        assert_eq!(d[0].severity, ember_runtime::ScriptSeverity::Warning);

        // A prefab added later is picked up once the editor wrote a file
        // (or the snapshot aged).
        let mut p = World::new();
        let root = p.spawn_named("Player");
        let prefab = Prefab::from_world(&p, root).unwrap();
        write(
            dir.path(),
            "prefabs/player.prefab.ron",
            &prefab.to_ron().unwrap(),
        );
        project_files_changed();
        let d = find_warnings(&index, &assets, &[&open], "scripts/game.spk", src);
        assert_eq!(d.len(), 1, "{d:#?}");
        assert_eq!(d[0].line, 5);
        // A broken scene file does not break the check.
        write(dir.path(), "scenes/broken.scene.ron", "(oops");
        index.invalidate();
        assert_eq!(
            find_warnings(&index, &assets, &[&open], "scripts/game.spk", src).len(),
            1
        );
    }

    #[test]
    fn names_and_tags_other_scripts_create_are_known() {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
        std::fs::create_dir_all(dir.path().join("models")).unwrap();
        std::fs::write(dir.path().join("models/arm.glb"), &glb).unwrap();
        let nodes = ember_runtime::render::load_model_nodes(&assets, "models/arm.glb").unwrap();
        let node = nodes.nodes.last().unwrap().name.clone();
        write(
            dir.path(),
            "scripts/spawner.spk",
            "fn on_start() {\n    let b = world.spawn(\"Holder\")\n    b.name = \"Boss\"\n    b.add_tag(\"enemy\")\n    let s = world.spawn_primitive(\"sphere\", vec3(0, 0, 0))\n    let m = world.spawn_model(\"models/arm.glb\", vec3(0, 0, 0))\n}\n",
        );
        let index = NameIndex::default();
        let src = format!(
            "fn on_update(dt: float) {{\n    let a = world.find(\"Boss\")\n    let b = world.find(\"Sphere\")\n    let c = world.find(\"arm.glb\")\n    let d = world.find(\"{node}\")\n    let e = world.find_all(\"enemy\")\n    let f = world.find(\"Nobody\")\n}}\n"
        );
        let d = find_warnings(&index, &assets, &[&World::new()], "scripts/a.spk", &src);
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(d[0].message.contains("\"Nobody\""), "{}", d[0].message);
    }

    #[test]
    fn tags_nobody_carries_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        let mut p = World::new();
        let root = p.spawn_named("Enemy");
        p.insert(root, Tags(vec!["enemy".into()])).unwrap();
        let prefab = Prefab::from_world(&p, root).unwrap();
        write(
            dir.path(),
            "prefabs/enemy.prefab.ron",
            &prefab.to_ron().unwrap(),
        );
        let mut open = World::new();
        let coin = open.spawn_named("Coin");
        open.insert(coin, Tags(vec!["coin".into()])).unwrap();
        // The tutorial's ball, never tagged.
        open.spawn_named("Ball");
        let index = NameIndex::default();
        let src = "export var target_tag: str = \"player\"\nfn on_collision(other: entity) {\n    if other.has_tag(\"player\") { print(\"a\") }\n    if other.has_tag(\"enemy\") { print(\"b\") }\n    let c = world.find_all(\"coins\")\n    let p = world.find_tagged(\"player\")\n    self.add_tag(\"done\")\n    if other.has_tag(\"done\") { print(\"c\") }\n}\n";
        let d = find_warnings(&index, &assets, &[&open], "scripts/lava.spk", src);
        let lines: Vec<u32> = d.iter().map(|d| d.line).collect();
        assert_eq!(lines, [1, 3, 5, 6], "{d:#?}");
        assert!(d[0].message.contains("no entity is tagged \"player\""));
        assert!(
            d[0].message.contains("nothing will match"),
            "{}",
            d[0].message
        );
        assert!(d[1].message.contains("`has_tag` will never be true"));
        assert!(
            d[1].help.iter().any(|h| h.contains("+ add tag")),
            "{:?}",
            d[1].help
        );
        assert_eq!(d[2].suggestion.as_deref(), Some("\"coin\""));
        assert!(d[3].message.contains("invalid entity"));
        // Tagging the ball silences them.
        let ball = open.find_by_name("Ball").unwrap();
        open.insert(ball, Tags(vec!["player".into()])).unwrap();
        let d = find_warnings(&index, &assets, &[&open], "scripts/lava.spk", src);
        assert_eq!(d.len(), 1, "{d:#?}");
        assert_eq!(d[0].line, 5);
    }

    /// An asset source that counts project walks.
    #[derive(Debug)]
    struct Counting {
        inner: FsAssetSource,
        lists: AtomicUsize,
    }

    impl AssetSource for Counting {
        fn read(&self, path: &str) -> Result<Vec<u8>, ember_runtime::core::assets::AssetError> {
            self.inner.read(path)
        }
        fn exists(&self, path: &str) -> bool {
            self.inner.exists(path)
        }
        fn list(&self) -> Vec<String> {
            self.lists.fetch_add(1, Ordering::Relaxed);
            self.inner.list()
        }
        fn modified(&self, path: &str) -> Option<SystemTime> {
            self.inner.modified(path)
        }
        fn file_path(&self, path: &str) -> Option<PathBuf> {
            self.inner.file_path(path)
        }
    }

    /// Opens a file or folder so its times can be set (Windows opens
    /// folders only with backup semantics, and needs the right to write
    /// attributes).
    fn open_for_times(path: &Path) -> std::fs::File {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            std::fs::OpenOptions::new()
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
                .unwrap()
        }
        #[cfg(not(windows))]
        std::fs::File::open(path).unwrap()
    }

    /// Sets the modification time of each path (files before the folders
    /// holding them).
    fn set_times(paths: &[PathBuf], time: SystemTime) {
        for p in paths {
            open_for_times(p).set_modified(time).unwrap();
        }
    }

    #[test]
    fn times_close_to_a_read_are_racy() {
        let read = SystemTime::now();
        let ms = Duration::from_millis;
        assert!(racy(read, read));
        assert!(racy(read - ms(15), read), "same NTFS tick");
        assert!(racy(read - RACY_WINDOW, read));
        assert!(!racy(read - RACY_WINDOW - ms(1), read));
        assert!(racy(read + ms(500), read), "a little ahead");
        assert!(
            !racy(read + Duration::from_secs(3600), read),
            "a wrong clock"
        );
        assert!(racy(SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH));
    }

    #[test]
    fn a_change_within_the_time_resolution_is_seen() {
        // File systems keep coarse times: two writes in one clock tick (15.6
        // ms on NTFS) leave the same time behind. Simulated by a change of
        // the same size whose times are written back afterwards.
        let dir = tempfile::tempdir().unwrap();
        let spawner = |name: &str| format!("fn on_start() {{\n    world.spawn(\"{name}\")\n}}\n");
        write(dir.path(), "scripts/game.spk", "fn on_start() {\n}\n");
        write(dir.path(), "scripts/spawner.spk", &spawner("Bxss"));
        let stamped = [
            dir.path().join("scripts/game.spk"),
            dir.path().join("scripts/spawner.spk"),
            dir.path().join("scripts"),
            dir.path().to_path_buf(),
        ];
        let tick = SystemTime::now() - Duration::from_millis(100);
        set_times(&stamped, tick);
        let assets = FsAssetSource::new(dir.path());
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        let index = NameIndex::with_generation(&GENERATION);
        let open = World::new();
        let src = "fn on_start() {\n    let b = world.find(\"Boss\")\n}\n";
        let check = || find_warnings(&index, &assets, &[&open], "scripts/game.spk", src).len();
        assert_eq!(check(), 1);
        // Same size, same times, a new name.
        write(dir.path(), "scripts/spawner.spk", &spawner("Boss"));
        set_times(&stamped, tick);
        assert!(
            index.watch(&assets, dir.path()),
            "the racy snapshot is read again"
        );
        assert_eq!(check(), 0);
    }

    #[test]
    fn the_watcher_sees_files_other_programs_change_without_walking() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "scripts/game.spk", "fn on_start() {\n}\n");
        // Times well before the snapshot, which they can vouch for (see
        // `a_change_within_the_time_resolution_is_seen` for times close to it).
        set_times(
            &[
                dir.path().join("scripts/game.spk"),
                dir.path().join("scripts"),
                dir.path().to_path_buf(),
            ],
            SystemTime::now() - Duration::from_secs(60),
        );
        let assets = Counting {
            inner: FsAssetSource::new(dir.path()),
            lists: AtomicUsize::new(0),
        };
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        let index = NameIndex::with_generation(&GENERATION);
        let open = World::new();
        let src = "fn on_start() {\n    let b = world.find(\"Boss\")\n    let g = world.find(\"Ghost\")\n}\n";
        let check = || find_warnings(&index, &assets, &[&open], "scripts/game.spk", src).len();
        // Nothing read yet: nothing to watch.
        assert!(!index.watch(&assets, dir.path()));
        assert_eq!(check(), 2);
        let version = index.version();
        // Nothing changed: one look, no walk, no new version.
        let walks = assets.lists.load(Ordering::Relaxed);
        assert!(!index.watch(&assets, dir.path()));
        assert_eq!(assets.lists.load(Ordering::Relaxed), walks);
        assert_eq!(index.version(), version);
        // Another program adds a script naming a "Boss": seen at the next look,
        // long before the snapshot would age out.
        write(
            dir.path(),
            "scripts/spawner.spk",
            "fn on_start() {\n    world.spawn(\"Boss\")\n}\n",
        );
        assert!(index.watch(&assets, dir.path()));
        assert_ne!(index.version(), version);
        assert_eq!(check(), 1);
        // ... edits it ...
        write(
            dir.path(),
            "scripts/spawner.spk",
            "fn on_start() {\n    world.spawn(\"Bossy\")\n}\n",
        );
        assert!(index.watch(&assets, dir.path()));
        assert_eq!(check(), 2);
        // ... adds a scene in a new top-level folder ...
        let mut level = World::new();
        level.spawn_named("Ghost");
        let scene = SceneFile::from_world(&level, "Level", Default::default());
        write(dir.path(), "levels/one.scene.ron", &scene.to_ron().unwrap());
        assert!(index.watch(&assets, dir.path()));
        assert_eq!(check(), 1);
        // ... and deletes it.
        std::fs::remove_file(dir.path().join("levels/one.scene.ron")).unwrap();
        assert!(index.watch(&assets, dir.path()));
        assert_eq!(check(), 2);
        // A change that leaves the names as they were is no new version.
        let version = index.version();
        write(
            dir.path(),
            "scripts/game.spk",
            "fn on_start() {\n    print(1)\n}\n",
        );
        assert!(!index.watch(&assets, dir.path()));
        assert_eq!(index.version(), version);
    }

    /// Headless mode and RPC clients: no look at the files, only the disk
    /// watcher. A script another program saves is seen as soon as the system
    /// reports it, not when the snapshot ages out, and nothing is walked
    /// while nothing changes.
    #[test]
    fn the_disk_watcher_makes_other_programs_changes_count_at_once() {
        use super::super::watcher::ProjectWatcher;
        use std::sync::mpsc;
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "scripts/game.spk", "fn on_start() {\n}\n");
        let assets = Counting {
            inner: FsAssetSource::new(dir.path()),
            lists: AtomicUsize::new(0),
        };
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        let mut index = NameIndex::with_generation(&GENERATION);
        let (tx, rx) = mpsc::channel();
        let watcher = ProjectWatcher::start(dir.path(), move || {
            let _ = tx.send(());
        })
        .unwrap();
        let count = watcher.changes();
        index.follow_disk(count.clone());
        let open = World::new();
        let src = "fn on_start() {\n    let b = world.find(\"Boss\")\n}\n";
        let check = || find_warnings(&index, &assets, &[&open], "scripts/game.spk", src).len();
        // While the watcher reports nothing, checks walk nothing. The system may
        // still report writes made before the watcher started (Windows updates
        // a folder's entry in its parent lazily and reports that later), so this
        // retries until a check ran with the counter standing still: such a
        // check must not walk.
        let quiet_checks_walk_nothing = |warnings: usize| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while Instant::now() < deadline {
                let before = count.load(Ordering::Acquire);
                // Takes a snapshot at `before` (walking if a report moved it).
                assert_eq!(check(), warnings);
                let walks = assets.lists.load(Ordering::Relaxed);
                assert_eq!(check(), warnings);
                if count.load(Ordering::Acquire) == before {
                    assert_eq!(
                        assets.lists.load(Ordering::Relaxed),
                        walks,
                        "nothing changed"
                    );
                    return;
                }
                // A report arrived meanwhile: try again.
                std::thread::yield_now();
            }
            panic!("the watcher never stopped reporting changes");
        };
        quiet_checks_walk_nothing(1);
        // Saved the way editors save: written aside (hidden) and moved in.
        write(
            dir.path(),
            "scripts/.spawner.spk.tmp",
            "fn on_start() {\n    world.spawn(\"Boss\")\n}\n",
        );
        std::fs::rename(
            dir.path().join("scripts/.spawner.spk.tmp"),
            dir.path().join("scripts/spawner.spk"),
        )
        .unwrap();
        // Blocks until the notification arrives (no sleeps); the hidden file
        // alone wakes nothing.
        loop {
            let _ = watcher.take();
            if check() == 0 {
                break;
            }
            rx.recv_timeout(Duration::from_secs(30)).unwrap();
        }
        quiet_checks_walk_nothing(0);
    }

    #[test]
    fn typing_next_to_an_unknown_name_does_not_walk_the_project_again() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..50 {
            write(dir.path(), &format!("assets/tex/t{i}.png"), "x");
        }
        let assets = Counting {
            inner: FsAssetSource::new(dir.path()),
            lists: AtomicUsize::new(0),
        };
        // Its own write counter: tests running in parallel save project
        // files, which bumps the process-wide one.
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        let index = NameIndex::with_generation(&GENERATION);
        let open = World::new();
        for i in 0..20 {
            let src = format!("fn on_start() {{\n    let w = world.find(\"Wheel_FL{i}\")\n}}\n");
            let d = find_warnings(&index, &assets, &[&open], "scripts/car.spk", &src);
            assert_eq!(d.len(), 1);
        }
        // Twenty keystrokes within the snapshot's lifetime walk once.
        assert_eq!(assets.lists.load(Ordering::Relaxed), 1, "project walks");
        // A name every world has needs no walk at all.
        let before = assets.lists.load(Ordering::Relaxed);
        index.invalidate();
        let mut w = World::new();
        w.spawn_named("Wheel");
        let d = find_warnings(
            &index,
            &assets,
            &[&w],
            "scripts/car.spk",
            "fn on_start() {\n    let w = world.find(\"Wheel\")\n}\n",
        );
        assert!(d.is_empty());
        assert_eq!(assets.lists.load(Ordering::Relaxed), before);
    }

    #[test]
    fn scan_finds_field_accesses_and_typed_exports() {
        let src = "export var hp: float = 3.0\nexport var lives = 3\nexport var name = \"Bob\"\nexport var spot = vec3(0, 1, 0)\nexport var drop = -2.5\nexport var enemy: prefab = \"prefabs/a.prefab.ron\"\nexport var mode = Mode.Idle\nfn hit(other: entity) {\n    let a = other.get_float(\"hp\")\n    other.set_int(\"lives\", 2)\n    let b = other.has_field(\"won\")\n    save.set_int(\"best\", 3)\n    let c = prefs.get_float(\"volume\", 1.0)\n    let d = other.get_float(name)\n    let e = other.get_thing(\"x\")\n}\n";
        let s = scan(src);
        let uses: Vec<(&str, FieldVerb, Option<&str>)> = s
            .fields
            .iter()
            .map(|f| (f.text.as_str(), f.verb, f.ty))
            .collect();
        assert_eq!(
            uses,
            [
                ("hp", FieldVerb::Get, Some("float")),
                ("lives", FieldVerb::Set, Some("int")),
                ("won", FieldVerb::Has, None),
            ],
            "save/prefs keys, computed names and other methods are not fields"
        );
        assert_eq!((s.fields[0].span.line, s.fields[0].span.col), (9, 29));
        let types: Vec<(&str, Option<&str>)> =
            s.exports.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        assert_eq!(
            types,
            [
                ("drop", Some("float")),
                ("enemy", Some("str")),
                ("hp", Some("float")),
                ("lives", Some("int")),
                ("mode", None),
                ("name", Some("str")),
                ("spot", Some("vec3")),
            ]
        );
    }

    #[test]
    fn warns_for_fields_no_script_exports_or_reads_with_the_wrong_type() {
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        write(
            dir.path(),
            "scripts/health.spk",
            "export var health: float = 3.0\nexport var won = false\n",
        );
        // A scene stores a value for a field of a script not in the project.
        let mut w = World::new();
        let e = w.spawn_named("Keeper");
        let mut script = ember_runtime::core::Script::new("scripts/gone.spk");
        script
            .slot_mut(0)
            .unwrap()
            .fields
            .insert("lives".into(), ember_runtime::core::FieldValue::Int(3));
        w.insert(e, script).unwrap();
        let scene = SceneFile::from_world(&w, "Main", Default::default());
        write(
            dir.path(),
            "scenes/main.scene.ron",
            &scene.to_ron().unwrap(),
        );
        let index = NameIndex::with_generation(&GENERATION);
        let src = "export var count = 3\nfn hit(other: entity) {\n    let a = other.get_float(\"health\")\n    let b = other.get_float(\"helth\")\n    let c = other.get_bool(\"health\")\n    let d = other.get_int(\"lives\")\n    let e = other.has_field(\"trophy\") and other.get_bool(\"trophy\")\n    save.set_int(\"helth\", 3)\n    other.set_int(\"health\", 3)\n    other.set_float(\"count\", 1.0)\n    let g = other.get_float(\"count\")\n    let h = other.get_bool(\"won\")\n    let k = other.has_field(\"helht\")\n}\n";
        let d = find_warnings(&index, &assets, &[], "scripts/game.spk", src);
        let lines: Vec<u32> = d.iter().map(|d| d.line).collect();
        // Line 7 guards an optional field with `has_field` (no warning);
        // line 13 guards a misspelt one (a warning).
        assert_eq!(lines, [4, 5, 10, 13], "{d:#?}");
        let msg = |i: usize| d[i].message.as_str();
        assert!(msg(0).contains("no script in this project exports a field \"helth\""));
        assert!(msg(0).contains("`get_float` will fail"), "{}", msg(0));
        assert_eq!(d[0].suggestion.as_deref(), Some("\"health\""));
        assert!(
            msg(1).contains("\"health\" is a float") && msg(1).contains("`get_bool`"),
            "{}",
            msg(1)
        );
        assert!(
            d[1].help
                .iter()
                .any(|h| h.contains("get_float(\"health\")"))
        );
        assert!(msg(2).contains("\"count\" is an int"), "{}", msg(2));
        assert!(d[2].help.iter().any(|h| h.contains("set_int(\"count\")")));
        assert!(
            msg(3).contains("`has_field` will always be false"),
            "{}",
            msg(3)
        );
        assert_eq!(d[3].suggestion.as_deref(), Some("\"health\""));
        // Exporting the field fixes it.
        write(
            dir.path(),
            "scripts/trophy.spk",
            "export var trophy = true\nexport var helth = 1.0\n",
        );
        GENERATION.fetch_add(1, Ordering::Relaxed);
        let d = find_warnings(&index, &assets, &[], "scripts/game.spk", src);
        let lines: Vec<u32> = d.iter().map(|d| d.line).collect();
        assert_eq!(lines, [5, 10, 13], "{d:#?}");
    }

    #[test]
    fn the_example_projects_use_only_fields_their_scripts_export() {
        // No false alarms on real games: every field the example projects
        // and templates read or write by name is exported with a type the
        // accessor reads.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects");
        let mut checked = 0;
        for project in std::fs::read_dir(&root).unwrap().flatten() {
            let dir = project.path();
            if !dir.join("ember.project.ron").is_file() {
                continue;
            }
            let assets = FsAssetSource::new(&dir);
            let index = NameIndex::default();
            for path in assets.list().into_iter().filter(|p| p.ends_with(".spk")) {
                let source = assets.read_string(&path).unwrap();
                let s = scan(&source);
                checked += s.fields.len();
                let project_names = index.project(&assets);
                let uses: Vec<&FieldUse> = s.fields.iter().collect();
                let d = field_warnings(&uses, &project_names, &s);
                assert!(
                    d.is_empty(),
                    "{}/{path}: {:#?}",
                    dir.display(),
                    d.iter().map(|d| &d.message).collect::<Vec<_>>()
                );
            }
        }
        assert!(checked > 0, "the examples read fields by name");
        // The script templates, all in one project (they talk to each
        // other through fields).
        let all = tempfile::tempdir().unwrap();
        for (i, t) in crate::script_templates::SCRIPT_TEMPLATES.iter().enumerate() {
            write(all.path(), &format!("scripts/t{i}.spk"), t.source);
        }
        let assets = FsAssetSource::new(all.path());
        let project = NameIndex::default().project(&assets);
        for t in crate::script_templates::SCRIPT_TEMPLATES {
            let s = scan(t.source);
            let uses: Vec<&FieldUse> = s.fields.iter().collect();
            let d = field_warnings(&uses, &project, &s);
            assert!(
                d.is_empty(),
                "{}: {:#?}",
                t.name,
                d.iter().map(|d| &d.message).collect::<Vec<_>>()
            );
        }
    }
}
