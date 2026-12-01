//! Linked prefab instances: overrides, propagation and nested prefabs.
//!
//! A plain copy of a prefab forgets where it came from, so fixing the prefab
//! never fixes the copies. Ember keeps every placed prefab *linked*, the way
//! Unity and Godot do:
//!
//! * The instance root carries a [`PrefabInstance`]: the prefab path, the
//!   entity of this document chosen for every prefab entity (by a stable
//!   **key**), the instance's **overrides**, and prefab entities the
//!   instance deleted.
//! * A key is the prefab-local entity id as a string (`"3"`). Entities that
//!   come from a prefab nested inside the prefab are keyed by the nested
//!   root's id and their key inside the nested prefab (`"7/2"`, `"7/9/1"`),
//!   so keys never depend on how ids happen to be allocated and stay stable
//!   when any prefab in the chain gains or loses entities.
//! * Overrides are minimal per-component JSON patches relative to the
//!   prefab: a map from a field path (`"translation"`,
//!   `"material/base_color"`; `""` is the whole component) to the value the
//!   instance uses, plus the prefab components the instance removed. Object
//!   fields are only descended into when both sides have the same keys, so
//!   an enum switching variant or a script field map gaining a key is stored
//!   as one whole value and a patch can always be applied exactly. Numbers
//!   that are `f32` in the engine are written in their shortest form.
//! * The entity state is the truth while editing: [`PrefabCache::sync_instance`]
//!   recomputes the overrides from the instance's entities, and
//!   [`PrefabCache::rebuild_instance`] rebuilds the entities from the
//!   (possibly changed) prefab plus the overrides. Prefab entities added or
//!   removed propagate; children an instance added under prefab entities
//!   are kept.
//! * Scene and prefab files store an instance compactly (the root with its
//!   [`PrefabInstance`] only, see [`document_records`]) and
//!   [`PrefabCache::materialize_instances`] expands them on load.
//! * Nested prefabs are stored the same way inside prefab files and expanded
//!   recursively, with cycle detection ([`PrefabError::Cycle`]) and depth
//!   and size limits.
//!
//! **Entity references.** Parent links, joint targets and entity script
//! fields are remapped from prefab ids to instance ids. A reference from a
//! prefab entity to an entity *outside* the prefab has no meaning in another
//! document and is cleared (set to the invalid entity) when a prefab is
//! created, expanded or instantiated; an instance that points such a field
//! at an entity of its own scene keeps that as an override, which can never
//! be applied back to the prefab (it is cleared there too).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::assets::{AssetSource, normalize_path};
use crate::scene::{Prefab, SceneError};
use crate::world::EntityRecord;
use crate::{ComponentKind, EntityId, Parent, Transform, World, WorldError};

/// Deepest allowed chain of prefabs nested in prefabs.
pub const MAX_NESTING: usize = 16;

/// Largest number of entities one prefab may expand to (nesting multiplies
/// quickly; this keeps a malicious or accidental explosion bounded).
pub const MAX_EXPANDED_ENTITIES: usize = 1 << 18;

/// Largest prefab file read, in bytes.
pub const MAX_PREFAB_BYTES: usize = 64 << 20;

/// Marks the root of a linked prefab instance (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrefabInstance {
    /// Project-relative prefab asset path.
    pub path: String,
    /// The entity of this document used for each prefab entity key.
    pub entities: BTreeMap<String, EntityId>,
    /// Overrides per prefab entity key.
    pub overrides: BTreeMap<String, EntityOverride>,
    /// Keys of prefab entities deleted from this instance.
    pub removed: BTreeSet<String>,
}

/// The overrides of one prefab entity.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EntityOverride {
    /// Component name → field path → value. The empty path holds a whole
    /// component (one the prefab entity does not have, or a non-object
    /// value such as a name).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, BTreeMap<String, Value>>,
    /// Names of prefab components removed from this instance.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub removed: BTreeSet<String>,
}

impl EntityOverride {
    /// `true` if nothing is overridden.
    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.removed.is_empty()
    }
}

/// Errors produced by prefab operations.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PrefabError {
    /// The prefab file could not be read or parsed.
    #[error("prefab `{path}`: {message}")]
    Load {
        /// Prefab path.
        path: String,
        /// What went wrong.
        message: String,
    },
    /// A prefab (indirectly) contains an instance of itself.
    #[error("prefab cycle: {}", .0.join(" -> "))]
    Cycle(Vec<String>),
    /// Prefabs are nested deeper than [`MAX_NESTING`].
    #[error("prefabs are nested more than {MAX_NESTING} levels deep ({})", .0.join(" -> "))]
    TooDeep(Vec<String>),
    /// A prefab expands to more than [`MAX_EXPANDED_ENTITIES`] entities.
    #[error("prefab `{0}` expands to more than {MAX_EXPANDED_ENTITIES} entities")]
    TooLarge(String),
    /// The entity is not the root of a prefab instance.
    #[error("entity {0} is not a prefab instance root")]
    NotAnInstance(EntityId),
    /// The entity does not exist.
    #[error("entity {0} does not exist")]
    NoSuchEntity(EntityId),
    /// The request is not valid for this entity or prefab.
    #[error("{0}")]
    Invalid(String),
    /// A world operation failed.
    #[error(transparent)]
    World(#[from] WorldError),
}

impl From<SceneError> for PrefabError {
    fn from(e: SceneError) -> Self {
        match e {
            SceneError::World(w) => PrefabError::World(w),
            other => PrefabError::Invalid(other.to_string()),
        }
    }
}

/// One entity of an expanded prefab.
#[derive(Clone, Debug, PartialEq)]
pub struct ExpandedEntity {
    /// Stable key (see the module docs).
    pub key: String,
    /// The fully resolved record in prefab-local ids. The root has no
    /// parent. Roots of nested instances keep their (complete)
    /// [`PrefabInstance`], which is stripped when the prefab is placed.
    pub record: EntityRecord,
}

/// A prefab with every nested prefab expanded.
#[derive(Clone, Debug, PartialEq)]
pub struct ExpandedPrefab {
    /// Prefab path.
    pub path: String,
    /// Key of the root entity.
    pub root_key: String,
    /// Root first, then its descendants depth-first.
    pub entities: Vec<ExpandedEntity>,
    /// Every prefab this one depends on, itself included.
    pub dependencies: BTreeSet<String>,
    /// Problems found while expanding (missing nested prefabs, stale
    /// overrides); the expansion still succeeded.
    pub warnings: Vec<String>,
    by_key: HashMap<String, usize>,
    by_id: HashMap<EntityId, usize>,
}

impl ExpandedPrefab {
    /// The entity with `key`.
    pub fn get(&self, key: &str) -> Option<&ExpandedEntity> {
        self.by_key.get(key).map(|&i| &self.entities[i])
    }

    /// The key of the prefab-local entity `id`.
    pub fn key_of(&self, id: EntityId) -> Option<&str> {
        self.by_id.get(&id).map(|&i| self.entities[i].key.as_str())
    }

    /// The root entity.
    pub fn root(&self) -> Option<&ExpandedEntity> {
        self.get(&self.root_key)
    }
}

/// What a single override entry is, as listed by
/// [`PrefabCache::list_overrides`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum OverrideKind {
    /// Fields of a prefab component differ.
    Modified {
        /// Changed field paths (`""` = the whole value).
        fields: Vec<String>,
    },
    /// The instance added a component the prefab entity lacks.
    Added,
    /// The instance removed a prefab component.
    Removed,
    /// The instance deleted the prefab entity.
    EntityRemoved,
    /// The instance added this entity (and its subtree) under a prefab
    /// entity.
    EntityAdded,
}

/// One override of an instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OverrideInfo {
    /// Key of the prefab entity concerned (for added entities: the key of
    /// the prefab entity they were added under).
    pub key: String,
    /// The instance entity, if it exists.
    pub entity: Option<EntityId>,
    /// Component name (`None` for entity-level entries).
    pub component: Option<String>,
    /// What changed.
    #[serde(flatten)]
    pub kind: OverrideKind,
}

/// Selects overrides by entity key and/or component (`None` = all).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverrideFilter {
    /// Prefab entity key.
    pub key: Option<String>,
    /// Component.
    pub component: Option<ComponentKind>,
}

impl OverrideFilter {
    /// Everything.
    pub fn all() -> Self {
        Self::default()
    }

    fn is_all(&self) -> bool {
        self.key.is_none() && self.component.is_none()
    }

    fn key_matches(&self, key: &str) -> bool {
        self.key.as_deref().is_none_or(|k| k == key)
    }

    fn component_matches(&self, kind: ComponentKind) -> bool {
        self.component.is_none_or(|c| c == kind)
    }
}

/// The result of [`PrefabCache::apply_to_prefab`]: the new prefab document,
/// to be written by the caller and then finished with
/// [`PrefabCache::finish_apply`].
#[derive(Clone, Debug)]
pub struct AppliedPrefab {
    /// Prefab path.
    pub path: String,
    /// The updated prefab.
    pub prefab: Prefab,
    /// The updated prefab as text.
    pub text: String,
    /// Number of overrides applied.
    pub applied: usize,
    /// Instance entities that became prefab entities (instance-added
    /// entities applied to the prefab), with their new prefab ids.
    pub adopted: Vec<(EntityId, EntityId)>,
    /// Notes for the user (references that could not be applied).
    pub warnings: Vec<String>,
}

/// The result of [`PrefabCache::create_prefab`].
#[derive(Clone, Debug)]
pub struct CreatedPrefab {
    /// Prefab path.
    pub path: String,
    /// The new prefab.
    pub prefab: Prefab,
    /// The prefab as text.
    pub text: String,
    /// World entity for every prefab-local id.
    pub ids: BTreeMap<EntityId, EntityId>,
    /// Notes for the user (cleared outside references).
    pub warnings: Vec<String>,
}

struct CachedPrefab {
    prefab: Arc<Prefab>,
    modified: Option<SystemTime>,
    hash: u64,
}

/// Loads, caches and expands prefabs, and implements every operation on
/// linked instances. Holds parsed documents and expansions; both are
/// invalidated per path ([`PrefabCache::invalidate`]) when files change
/// ([`PrefabCache::changed_paths`]).
pub struct PrefabCache {
    assets: Arc<dyn AssetSource>,
    docs: HashMap<String, CachedPrefab>,
    expanded: HashMap<String, Arc<ExpandedPrefab>>,
    overlay: HashMap<String, Arc<Prefab>>,
    /// Prefabs that failed to load, with the file time at that moment, so
    /// that fixing (or creating) the file is noticed by
    /// [`PrefabCache::changed_paths`].
    failed: HashMap<String, Option<SystemTime>>,
    warnings: Vec<String>,
}

impl std::fmt::Debug for PrefabCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrefabCache")
            .field("docs", &self.docs.len())
            .field("expanded", &self.expanded.len())
            .finish_non_exhaustive()
    }
}

fn load_error(path: &str, message: impl std::fmt::Display) -> PrefabError {
    PrefabError::Load {
        path: path.to_string(),
        message: message.to_string(),
    }
}

/// Components that are never overrides: the hierarchy link (fixed by the
/// prefab structure for prefab entities, the placement for the root), the
/// instance bookkeeping itself, and the root's sibling order (placement).
fn structural(kind: ComponentKind, is_root: bool) -> bool {
    matches!(kind, ComponentKind::Parent | ComponentKind::PrefabInstance)
        || (is_root && kind == ComponentKind::SiblingOrder)
}

impl PrefabCache {
    /// A cache reading prefabs from `assets`.
    pub fn new(assets: Arc<dyn AssetSource>) -> Self {
        Self {
            assets,
            docs: HashMap::new(),
            expanded: HashMap::new(),
            overlay: HashMap::new(),
            failed: HashMap::new(),
            warnings: Vec::new(),
        }
    }

    /// The asset source.
    pub fn assets(&self) -> &Arc<dyn AssetSource> {
        &self.assets
    }

    /// Warnings collected while parsing prefab files (unknown fields,
    /// migrations), each returned once.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    /// Paths of every cached prefab document.
    pub fn cached_paths(&self) -> Vec<String> {
        let mut v: Vec<String> = self.docs.keys().cloned().collect();
        v.sort();
        v
    }

    /// Loads (and caches) a prefab document.
    pub fn load(&mut self, path: &str) -> Result<Arc<Prefab>, PrefabError> {
        let path = normalize_path(path).map_err(|e| load_error(path, e))?;
        if let Some(p) = self.overlay.get(&path) {
            return Ok(p.clone());
        }
        if let Some(c) = self.docs.get(&path) {
            return Ok(c.prefab.clone());
        }
        let modified = self.assets.modified(&path);
        let parsed = self
            .assets
            .read(&path)
            .map_err(|e| load_error(&path, e))
            .and_then(|bytes| {
                if bytes.len() > MAX_PREFAB_BYTES {
                    return Err(load_error(&path, "file is too large"));
                }
                let hash = crate::pak::fnv1a64(&bytes);
                let text = String::from_utf8(bytes).map_err(|_| load_error(&path, "not UTF-8"))?;
                Prefab::from_ron_with_warnings(&text)
                    .map(|(p, w)| (p, w, hash))
                    .map_err(|e| load_error(&path, e))
            });
        let (prefab, warnings, hash) = match parsed {
            Ok(v) => v,
            Err(e) => {
                self.failed.insert(path, modified);
                return Err(e);
            }
        };
        self.failed.remove(&path);
        self.warnings
            .extend(warnings.into_iter().map(|w| format!("{path}: {w}")));
        let prefab = Arc::new(prefab);
        self.docs.insert(
            path,
            CachedPrefab {
                prefab: prefab.clone(),
                modified,
                hash,
            },
        );
        Ok(prefab)
    }

    /// Replaces the cached document of `path` (after the caller wrote it),
    /// invalidating every expansion that depends on it.
    pub fn store(&mut self, path: &str, prefab: Prefab, text: &str) {
        let Ok(path) = normalize_path(path) else {
            return;
        };
        self.invalidate(&path);
        let modified = self.assets.modified(&path);
        self.docs.insert(
            path,
            CachedPrefab {
                prefab: Arc::new(prefab),
                modified,
                hash: crate::pak::fnv1a64(text.as_bytes()),
            },
        );
    }

    /// Forgets the document of `path` and every expansion depending on it.
    pub fn invalidate(&mut self, path: &str) {
        self.docs.remove(path);
        self.expanded
            .retain(|_, e| !e.dependencies.contains(path) && e.path != path);
    }

    /// Forgets everything.
    pub fn clear(&mut self) {
        self.docs.clear();
        self.expanded.clear();
        self.failed.clear();
    }

    /// Cached prefabs whose file changed (content differs) or disappeared
    /// since it was loaded, and prefabs that failed to load whose file
    /// changed or appeared since (so they are retried). Sources without
    /// modification times never report changes. Cached documents are kept;
    /// call [`PrefabCache::invalidate`] once the old version is no longer
    /// needed.
    pub fn changed_paths(&mut self) -> Vec<String> {
        let mut changed = Vec::new();
        for (path, known) in self.failed.iter_mut() {
            let now = self.assets.modified(path);
            if now != *known {
                *known = now;
                changed.push(path.clone());
            }
        }
        let mut refreshed = Vec::new();
        for (path, c) in &self.docs {
            let now = self.assets.modified(path);
            if now == c.modified {
                continue;
            }
            match self.assets.read(path) {
                Ok(bytes) if crate::pak::fnv1a64(&bytes) == c.hash => {
                    refreshed.push((path.clone(), now));
                }
                _ => changed.push(path.clone()),
            }
        }
        for (path, now) in refreshed {
            if let Some(c) = self.docs.get_mut(&path) {
                c.modified = now;
            }
        }
        changed.sort();
        changed
    }

    /// The fully expanded prefab (cached).
    pub fn expand(&mut self, path: &str) -> Result<Arc<ExpandedPrefab>, PrefabError> {
        let path = normalize_path(path).map_err(|e| load_error(path, e))?;
        let mut stack = Vec::new();
        self.expand_with_stack(&path, &mut stack)
    }

    /// Expands `prefab` as if it were stored at `path`, without caching it
    /// (used to reject cycles before a prefab is written).
    pub fn expand_candidate(
        &mut self,
        path: &str,
        prefab: &Prefab,
    ) -> Result<Arc<ExpandedPrefab>, PrefabError> {
        let path = normalize_path(path).map_err(|e| load_error(path, e))?;
        let saved: Vec<(String, Arc<ExpandedPrefab>)> = self
            .expanded
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.expanded.clear();
        self.overlay.insert(path.clone(), Arc::new(prefab.clone()));
        let result = self.expand(&path);
        self.overlay.remove(&path);
        self.expanded = saved.into_iter().collect();
        result
    }

    fn expand_with_stack(
        &mut self,
        path: &str,
        stack: &mut Vec<String>,
    ) -> Result<Arc<ExpandedPrefab>, PrefabError> {
        if stack.iter().any(|p| p == path) {
            let mut chain = stack.clone();
            chain.push(path.to_string());
            return Err(PrefabError::Cycle(chain));
        }
        if let Some(e) = self.expanded.get(path) {
            return Ok(e.clone());
        }
        if stack.len() >= MAX_NESTING {
            let mut chain = stack.clone();
            chain.push(path.to_string());
            return Err(PrefabError::TooDeep(chain));
        }
        let doc = self.load(path)?;
        stack.push(path.to_string());
        let result = self.expand_doc(path, &doc, stack);
        stack.pop();
        let expanded = Arc::new(result?);
        self.expanded.insert(path.to_string(), expanded.clone());
        Ok(expanded)
    }

    fn expand_doc(
        &mut self,
        path: &str,
        doc: &Prefab,
        stack: &mut Vec<String>,
    ) -> Result<ExpandedPrefab, PrefabError> {
        let mut world = document_world(&doc.entities)?;
        let mut dependencies = BTreeSet::from([path.to_string()]);
        let mut warnings = Vec::new();
        let roots = instance_roots(&world);
        reserve_instance_ids(&mut world, &roots);
        for r in roots {
            if !world.has::<PrefabInstance>(r) {
                continue;
            }
            match self.rebuild_inner(&mut world, r, stack) {
                Ok((exp, w)) => {
                    dependencies.extend(exp.dependencies.iter().cloned());
                    warnings.extend(w);
                }
                Err(e @ (PrefabError::Cycle(_) | PrefabError::TooDeep(_))) => return Err(e),
                Err(e @ PrefabError::TooLarge(_)) => return Err(e),
                Err(e) => {
                    // The nested prefab stays an empty placeholder; it is
                    // still a dependency so that fixing it propagates.
                    if let Some(inst) = world.get::<PrefabInstance>(r) {
                        dependencies.insert(inst.path.clone());
                    }
                    warnings.push(format!("nested instance {r}: {e}"));
                }
            }
            if world.len() > MAX_EXPANDED_ENTITIES {
                return Err(PrefabError::TooLarge(path.to_string()));
            }
        }
        let root = doc.root;
        if !world.contains(root) {
            return Err(PrefabError::Invalid(format!(
                "prefab `{path}` has no root entity {root}"
            )));
        }
        let mut ids = vec![root];
        ids.extend(world.descendants(root));
        let in_prefab: HashSet<EntityId> = ids.iter().copied().collect();
        let stray = world.len() - ids.len();
        if stray > 0 {
            warnings.push(format!(
                "{stray} entities are not under the root and were ignored"
            ));
        }
        // Keys: nested members are keyed by their nested root and key.
        let mut keys: HashMap<EntityId, String> = HashMap::new();
        for r in instance_roots(&world) {
            if let Some(inst) = world.get::<PrefabInstance>(r) {
                for (k, id) in &inst.entities {
                    if *id != r {
                        keys.insert(*id, format!("{}/{k}", r.0));
                    }
                }
            }
        }
        let mut entities = Vec::with_capacity(ids.len());
        let mut by_key = HashMap::new();
        let mut by_id = HashMap::new();
        for id in ids {
            let mut record = world.record(id)?;
            record.remap_entity_refs(&mut |e| in_prefab.contains(&e).then_some(e));
            if id == root {
                record.parent = None;
                record.sibling_order = None;
            }
            let key = keys.remove(&id).unwrap_or_else(|| id.0.to_string());
            by_key.insert(key.clone(), entities.len());
            by_id.insert(id, entities.len());
            entities.push(ExpandedEntity { key, record });
        }
        Ok(ExpandedPrefab {
            path: path.to_string(),
            root_key: root.0.to_string(),
            entities,
            dependencies,
            warnings,
            by_key,
            by_id,
        })
    }

    // ------------------------------------------------------------ instances

    /// Expands every prefab instance root of `world` in place (ascending id
    /// order), as done after loading a scene or prefab document. Instances
    /// whose prefab cannot be expanded are left untouched and reported.
    pub fn materialize_instances(&mut self, world: &mut World) -> Vec<(EntityId, PrefabError)> {
        let roots = instance_roots(world);
        reserve_instance_ids(world, &roots);
        let mut errors = Vec::new();
        for r in roots {
            if !world.has::<PrefabInstance>(r) {
                continue;
            }
            if let Err(e) = self.rebuild_instance(world, r) {
                errors.push((r, e));
            }
        }
        world.update_global_transforms();
        errors
    }

    /// Rebuilds the entities of the instance rooted at `root` from the
    /// current prefab plus the stored overrides. Returns warnings (stale
    /// overrides). On error the world is unchanged.
    pub fn rebuild_instance(
        &mut self,
        world: &mut World,
        root: EntityId,
    ) -> Result<Vec<String>, PrefabError> {
        let mut stack = Vec::new();
        self.rebuild_inner(world, root, &mut stack)
            .map(|(_, warnings)| warnings)
    }

    fn rebuild_inner(
        &mut self,
        world: &mut World,
        root: EntityId,
        stack: &mut Vec<String>,
    ) -> Result<(Arc<ExpandedPrefab>, Vec<String>), PrefabError> {
        let inst = instance(world, root)?;
        let path = normalize_path(&inst.path).map_err(|e| load_error(&inst.path, e))?;
        let exp = self.expand_with_stack(&path, stack)?;
        let warnings = apply_expansion(world, root, &inst, &path, &exp)?;
        Ok((exp, warnings))
    }

    /// Spawns an instance of the prefab at `path` under `parent`. With
    /// `transform` the root's transform is replaced (an override). Unlinked
    /// instances are plain copies (runtime spawning). Returns the root.
    pub fn instantiate(
        &mut self,
        world: &mut World,
        path: &str,
        parent: Option<EntityId>,
        transform: Option<Transform>,
        linked: bool,
    ) -> Result<EntityId, PrefabError> {
        let path = normalize_path(path).map_err(|e| load_error(path, e))?;
        let exp = self.expand(&path)?;
        if let Some(p) = parent
            && !world.contains(p)
        {
            return Err(PrefabError::NoSuchEntity(p));
        }
        if !linked {
            // A plain copy of the expanded records: the fast path for games
            // spawning many objects per frame.
            let mut records: Vec<EntityRecord> = exp
                .entities
                .iter()
                .map(|e| EntityRecord {
                    prefab_instance: None,
                    ..e.record.clone()
                })
                .collect();
            if let Some(t) = transform {
                records[0].transform = Some(t);
            }
            let ids = world.instantiate_records(&records, crate::world::OutsideRefs::Clear)?;
            let root = ids[0];
            if let Some(p) = parent {
                world.insert(root, Parent(p))?;
            }
            world.update_global_transforms();
            return Ok(root);
        }
        let root = world.next_id();
        world.spawn_with_id(root)?;
        let inst = PrefabInstance {
            path: path.clone(),
            ..PrefabInstance::default()
        };
        let result = (|| -> Result<(), PrefabError> {
            world.insert(root, inst.clone())?;
            if let Some(p) = parent {
                world.insert(root, Parent(p))?;
            }
            apply_expansion(world, root, &inst, &path, &exp)?;
            if let Some(t) = transform {
                world.insert(root, t)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = world.despawn(root);
            return Err(e);
        }
        world.update_global_transforms();
        Ok(root)
    }

    /// Recomputes the overrides of the instance rooted at `root` from its
    /// entities. Prefab entities the instance no longer has are recorded as
    /// removed. Returns `true` if the stored instance data changed.
    pub fn sync_instance(
        &mut self,
        world: &mut World,
        root: EntityId,
    ) -> Result<bool, PrefabError> {
        let inst = instance(world, root)?;
        let exp = self.expand(&inst.path)?;
        let mut new = inst.clone();
        new.overrides.clear();
        new.entities.retain(|k, _| exp.get(k).is_some());
        new.removed
            .retain(|k| exp.get(k).is_some() && *k != exp.root_key);
        let assign = current_assignment(world, root, &new, &exp);
        for e in &exp.entities {
            if new.removed.contains(&e.key) {
                continue;
            }
            let is_root = e.key == exp.root_key;
            let owner = if is_root {
                root
            } else {
                match new.entities.get(&e.key) {
                    Some(id) => *id,
                    None => continue,
                }
            };
            if !world.contains(owner) {
                new.removed.insert(e.key.clone());
                new.entities.remove(&e.key);
                continue;
            }
            let expected = owner_record(e, owner, &assign, is_root, world, root);
            let actual = world.record(owner)?;
            let ov = diff_records(&expected, &actual, is_root)?;
            if !ov.is_empty() {
                new.overrides.insert(e.key.clone(), ov);
            }
        }
        new.entities.insert(exp.root_key.clone(), root);
        if new != inst {
            world.insert(root, new)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Syncs every instance of `world` whose prefab can be expanded (see
    /// [`PrefabCache::sync_instance`]). Returns the roots that changed.
    pub fn sync_all(&mut self, world: &mut World) -> Vec<EntityId> {
        instance_roots(world)
            .into_iter()
            .filter(|&r| self.sync_instance(world, r).unwrap_or(false))
            .collect()
    }

    /// Lists the overrides of an instance (synced first), including
    /// entities the instance added under prefab entities.
    pub fn list_overrides(
        &mut self,
        world: &mut World,
        root: EntityId,
    ) -> Result<Vec<OverrideInfo>, PrefabError> {
        self.sync_instance(world, root)?;
        let inst = instance(world, root)?;
        let exp = self.expand(&inst.path)?;
        let mut out = Vec::new();
        for (key, ov) in &inst.overrides {
            let entity = entity_of(&inst, &exp, root, key);
            let base = exp.get(key).map(|e| &e.record);
            for (name, fields) in &ov.set {
                let added = fields.contains_key("")
                    && ComponentKind::from_name(name)
                        .is_some_and(|k| base.is_some_and(|b| !b.has(k)));
                out.push(OverrideInfo {
                    key: key.clone(),
                    entity,
                    component: Some(name.clone()),
                    kind: if added {
                        OverrideKind::Added
                    } else {
                        OverrideKind::Modified {
                            fields: fields.keys().cloned().collect(),
                        }
                    },
                });
            }
            for name in &ov.removed {
                out.push(OverrideInfo {
                    key: key.clone(),
                    entity,
                    component: Some(name.clone()),
                    kind: OverrideKind::Removed,
                });
            }
        }
        for key in &inst.removed {
            out.push(OverrideInfo {
                key: key.clone(),
                entity: None,
                component: None,
                kind: OverrideKind::EntityRemoved,
            });
        }
        for (key, child) in added_entities(world, root, &inst) {
            out.push(OverrideInfo {
                key,
                entity: Some(child),
                component: None,
                kind: OverrideKind::EntityAdded,
            });
        }
        Ok(out)
    }

    /// Reverts overrides of an instance to the prefab's values. Reverting
    /// everything also restores deleted prefab entities and deletes entities
    /// the instance added; reverting one key restores that entity if it was
    /// deleted. Returns the number of entries reverted.
    pub fn revert(
        &mut self,
        world: &mut World,
        root: EntityId,
        filter: &OverrideFilter,
    ) -> Result<usize, PrefabError> {
        self.sync_instance(world, root)?;
        let mut inst = instance(world, root)?;
        let mut count = 0;
        for (key, ov) in inst.overrides.iter_mut() {
            if !filter.key_matches(key) {
                continue;
            }
            let before = ov.set.len() + ov.removed.len();
            ov.set.retain(|name, _| {
                ComponentKind::from_name(name).is_some_and(|k| !filter.component_matches(k))
            });
            ov.removed.retain(|name| {
                ComponentKind::from_name(name).is_some_and(|k| !filter.component_matches(k))
            });
            count += before - ov.set.len() - ov.removed.len();
        }
        inst.overrides.retain(|_, ov| !ov.is_empty());
        if filter.component.is_none() {
            let before = inst.removed.len();
            inst.removed.retain(|k| !filter.key_matches(k));
            count += before - inst.removed.len();
        }
        if filter.is_all() {
            for (_, child) in added_entities(world, root, &inst) {
                world.despawn(child)?;
                count += 1;
            }
        }
        world.insert(root, inst)?;
        self.rebuild_instance(world, root)?;
        world.update_global_transforms();
        Ok(count)
    }

    /// Breaks the link of an instance: its entities become plain entities.
    /// Unless `completely`, instances of prefabs nested in the prefab become
    /// linked instances of their own prefab. Returns the new nested roots.
    pub fn unpack(
        &mut self,
        world: &mut World,
        root: EntityId,
        completely: bool,
    ) -> Result<Vec<EntityId>, PrefabError> {
        // Bring the stored data up to date while the link still exists.
        let _ = self.sync_instance(world, root);
        let inst = instance(world, root)?;
        let nested_plan = if completely {
            Vec::new()
        } else {
            match self.expand(&inst.path) {
                Ok(exp) => nested_instances_in_owner(&inst, &exp, root),
                Err(_) => Vec::new(),
            }
        };
        world.remove::<PrefabInstance>(root);
        let mut roots = Vec::new();
        for (owner, nested) in nested_plan {
            if !world.contains(owner) {
                continue;
            }
            world.insert(owner, nested)?;
            match self.sync_instance(world, owner) {
                Ok(_) => roots.push(owner),
                Err(_) => {
                    world.remove::<PrefabInstance>(owner);
                }
            }
        }
        Ok(roots)
    }

    /// Builds a prefab from `root` and its descendants (see
    /// [`CreatedPrefab`]). Instances inside the subtree become nested
    /// instances; references to entities outside the subtree are cleared.
    /// Cycles are rejected. The world is not modified; link it with
    /// [`PrefabCache::link_created`] after writing the file.
    pub fn create_prefab(
        &mut self,
        world: &mut World,
        root: EntityId,
        path: &str,
    ) -> Result<CreatedPrefab, PrefabError> {
        let path = normalize_path(path).map_err(|e| load_error(path, e))?;
        if !world.contains(root) {
            return Err(PrefabError::NoSuchEntity(root));
        }
        let membership = membership(world);
        if let Some((owner, _)) = membership.get(&root) {
            return Err(PrefabError::Invalid(format!(
                "entity {root} is part of the prefab instance {owner}; unpack it first or create the prefab from the instance root"
            )));
        }
        let mut subtree = vec![root];
        subtree.extend(world.descendants(root));
        for &id in &subtree {
            if world.has::<PrefabInstance>(id) {
                let _ = self.sync_instance(world, id);
            }
        }
        // Prefab-local ids: depth-first order, root = 1.
        let ids: BTreeMap<EntityId, EntityId> = subtree
            .iter()
            .enumerate()
            .map(|(i, &w)| (w, EntityId(i as u64 + 1)))
            .collect();
        let to_local: HashMap<EntityId, EntityId> = ids.iter().map(|(w, l)| (*w, *l)).collect();
        // Members of instances inside the subtree are stored through their
        // instance root only.
        let nested_members: HashSet<EntityId> = subtree
            .iter()
            .filter_map(|&id| world.get::<PrefabInstance>(id).map(|i| (id, (*i).clone())))
            .flat_map(|(r, i)| i.entities.into_values().filter(move |e| *e != r))
            .collect();
        let mut warnings = Vec::new();
        let mut entities = Vec::new();
        for &id in &subtree {
            if nested_members.contains(&id) {
                continue;
            }
            let mut rec = world.record(id)?;
            if rec.prefab_instance.is_some() {
                rec = EntityRecord {
                    id: rec.id,
                    parent: rec.parent,
                    sibling_order: rec.sibling_order,
                    prefab_instance: rec.prefab_instance,
                    ..EntityRecord::default()
                };
            }
            let name = world.name(id);
            let mut cleared = 0;
            rec.remap_entity_refs(&mut |e| {
                let local = to_local.get(&e).copied();
                if local.is_none() && !(id == root && Some(e) == world.parent(root)) {
                    cleared += 1;
                }
                local
            });
            if cleared > 0 {
                warnings.push(format!(
                    "entity {id} ({name}): {cleared} reference(s) to entities outside the prefab were cleared"
                ));
            }
            rec.id = to_local[&id];
            if id == root {
                rec.parent = None;
                rec.sibling_order = None;
            }
            entities.push(rec);
        }
        entities.sort_by_key(|r| r.id);
        let prefab = Prefab {
            version: crate::scene::FORMAT_VERSION,
            root: EntityId(1),
            entities,
            header: String::new(),
        };
        self.expand_candidate(&path, &prefab)?;
        let text = prefab.to_ron()?;
        Ok(CreatedPrefab {
            path,
            prefab,
            text,
            ids: ids.into_iter().map(|(w, l)| (l, w)).collect(),
            warnings,
        })
    }

    /// Turns the subtree a prefab was created from into a linked instance
    /// of it (call after the prefab was written and stored).
    pub fn link_created(
        &mut self,
        world: &mut World,
        root: EntityId,
        created: &CreatedPrefab,
    ) -> Result<(), PrefabError> {
        let exp = self.expand(&created.path)?;
        let mut inst = PrefabInstance {
            path: created.path.clone(),
            ..PrefabInstance::default()
        };
        for e in &exp.entities {
            if let Some(w) = created.ids.get(&e.record.id)
                && world.contains(*w)
            {
                inst.entities.insert(e.key.clone(), *w);
            }
        }
        for w in created.ids.values() {
            if *w != root {
                world.remove::<PrefabInstance>(*w);
            }
        }
        inst.entities.insert(exp.root_key.clone(), root);
        world.insert(root, inst)?;
        self.sync_instance(world, root)?;
        // Materializes prefab entities the subtree did not have (members a
        // nested prefab gained since its instance was last synced).
        self.rebuild_instance(world, root)?;
        Ok(())
    }

    /// Writes the instance's overrides (selected by `filter`) into its
    /// prefab and returns the new prefab document. Applying everything also
    /// deletes prefab entities the instance deleted and adds the entities
    /// the instance added. References to entities outside the instance
    /// cannot be stored in a prefab and are cleared there (see
    /// [`AppliedPrefab::warnings`]). Nothing is written: the caller saves
    /// the text, then calls [`PrefabCache::finish_apply`].
    pub fn apply_to_prefab(
        &mut self,
        world: &mut World,
        root: EntityId,
        filter: &OverrideFilter,
    ) -> Result<AppliedPrefab, PrefabError> {
        self.sync_instance(world, root)?;
        let inst = instance(world, root)?;
        let path = normalize_path(&inst.path).map_err(|e| load_error(&inst.path, e))?;
        let exp = self.expand(&path)?;
        let doc = self.load(&path)?;
        // The prefab as an editable world, built exactly like the expansion
        // so prefab ids agree with `exp`.
        let (mut pw, _, _) = self.edit_world(&path)?;
        let mut owner_to_local: HashMap<EntityId, EntityId> = HashMap::new();
        for e in &exp.entities {
            if let Some(owner) = entity_of(&inst, &exp, root, &e.key) {
                owner_to_local.insert(owner, e.record.id);
            }
        }
        let mut warnings = Vec::new();
        let mut applied = 0;
        let map_refs = |rec: &mut EntityRecord, warnings: &mut Vec<String>| {
            let mut cleared = 0;
            let id = rec.id;
            rec.remap_entity_refs(&mut |e| {
                let l = owner_to_local.get(&e).copied();
                if l.is_none() {
                    cleared += 1;
                }
                l
            });
            if cleared > 0 {
                warnings.push(format!(
                    "entity {id}: {cleared} reference(s) to entities outside the instance cannot be stored in the prefab and were cleared there"
                ));
            }
        };
        for (key, ov) in &inst.overrides {
            if !filter.key_matches(key) {
                continue;
            }
            let (Some(e), Some(owner)) = (exp.get(key), entity_of(&inst, &exp, root, key)) else {
                continue;
            };
            let local = e.record.id;
            if !pw.contains(local) {
                continue;
            }
            let is_root = key == &exp.root_key;
            let mut mapped = world.record(owner)?;
            map_refs(&mut mapped, &mut warnings);
            let mut target = pw.record(local)?;
            let names = ov.set.keys().chain(ov.removed.iter());
            for name in names {
                let Some(kind) = ComponentKind::from_name(name) else {
                    continue;
                };
                if !filter.component_matches(kind) || structural(kind, is_root) {
                    continue;
                }
                target.copy_component_from(&mapped, kind);
                applied += 1;
            }
            pw.set_record(&target)?;
        }
        let mut adopted = Vec::new();
        if filter.is_all() {
            for key in &inst.removed {
                if let Some(e) = exp.get(key)
                    && pw.contains(e.record.id)
                    && key != &exp.root_key
                {
                    pw.despawn(e.record.id)?;
                    applied += 1;
                }
            }
            for (key, child) in added_entities(world, root, &inst) {
                let Some(parent_local) = exp.get(&key).map(|e| e.record.id) else {
                    continue;
                };
                if !pw.contains(parent_local) {
                    continue;
                }
                let mut records = vec![world.record(child)?];
                for d in world.descendants(child) {
                    records.push(world.record(d)?);
                }
                let originals: Vec<EntityId> = records.iter().map(|r| r.id).collect();
                // References into the instance become prefab references;
                // references inside the added subtree are remapped by
                // `instantiate_records`; everything else is cleared.
                let subtree: HashSet<EntityId> = originals.iter().copied().collect();
                for r in &mut records {
                    let mut cleared = 0;
                    r.remap_entity_refs(&mut |e| {
                        if subtree.contains(&e) {
                            Some(e)
                        } else if let Some(l) = owner_to_local.get(&e) {
                            Some(EntityId(l.0 | ADOPT_MARK))
                        } else {
                            cleared += 1;
                            None
                        }
                    });
                    if cleared > 0 {
                        warnings.push(format!(
                            "entity {}: {cleared} reference(s) to entities outside the instance were cleared in the prefab",
                            r.id
                        ));
                    }
                }
                let new_ids = pw.instantiate_records(&records, crate::world::OutsideRefs::Keep)?;
                for &n in &new_ids {
                    let mut rec = pw.record(n)?;
                    rec.remap_entity_refs(&mut |e| {
                        if e.0 & ADOPT_MARK != 0 {
                            Some(EntityId(e.0 & !ADOPT_MARK))
                        } else {
                            Some(e)
                        }
                    });
                    pw.set_record(&rec)?;
                }
                pw.set_parent(new_ids[0], Some(parent_local))?;
                adopted.extend(originals.into_iter().zip(new_ids));
                applied += 1;
            }
        }
        let (prefab, text) =
            self.document_from_edit_world(&mut pw, &path, doc.root, &doc.header)?;
        Ok(AppliedPrefab {
            path,
            prefab,
            text,
            applied,
            adopted,
            warnings,
        })
    }

    /// The prefab at `path` as an editable world: its own entities with their
    /// prefab-local ids, prefab instances nested in it linked and expanded
    /// (exactly as [`PrefabCache::expand`] sees them). Returns the world, the
    /// root and warnings about nested instances that could not be expanded
    /// (missing prefabs); cycles and limits are errors.
    pub fn edit_world(
        &mut self,
        path: &str,
    ) -> Result<(World, EntityId, Vec<String>), PrefabError> {
        let path = normalize_path(path).map_err(|e| load_error(path, e))?;
        let doc = self.load(&path)?;
        let mut world = document_world(&doc.entities)?;
        let roots = instance_roots(&world);
        reserve_instance_ids(&mut world, &roots);
        let mut stack = vec![path.clone()];
        let mut warnings = Vec::new();
        for r in roots {
            if !world.has::<PrefabInstance>(r) {
                continue;
            }
            match self.rebuild_inner(&mut world, r, &mut stack) {
                Ok((_, w)) => warnings.extend(w),
                Err(
                    e
                    @ (PrefabError::Cycle(_) | PrefabError::TooDeep(_) | PrefabError::TooLarge(_)),
                ) => return Err(e),
                Err(e) => warnings.push(format!("nested instance {r}: {e}")),
            }
        }
        world.update_global_transforms();
        Ok((world, doc.root, warnings))
    }

    /// The prefab document for an edited prefab world (see
    /// [`PrefabCache::edit_world`]): nested instances are synced and stored
    /// compactly, only `root` and its descendants are kept, and a prefab
    /// that would (indirectly) contain itself is rejected. Returns the
    /// document and its text.
    pub fn document_from_edit_world(
        &mut self,
        world: &mut World,
        path: &str,
        root: EntityId,
        header: &str,
    ) -> Result<(Prefab, String), PrefabError> {
        let path = normalize_path(path).map_err(|e| load_error(path, e))?;
        if !world.contains(root) {
            return Err(PrefabError::Invalid(format!(
                "the prefab root {root} was deleted"
            )));
        }
        if world.has::<PrefabInstance>(root) {
            let _ = self.sync_instance(world, root);
        }
        let mut subtree = world.descendants(root);
        subtree.push(root);
        for r in instance_roots(world) {
            if subtree.contains(&r) {
                let _ = self.sync_instance(world, r);
            }
        }
        let prefab = Prefab {
            version: crate::scene::FORMAT_VERSION,
            root,
            entities: document_records(world, Some(root)),
            header: header.to_string(),
        };
        self.expand_candidate(&path, &prefab)?;
        let text = prefab.to_ron()?;
        Ok((prefab, text))
    }

    /// Completes [`PrefabCache::apply_to_prefab`] after the caller wrote
    /// the prefab: stores the new document, links adopted entities to the
    /// instance and rebuilds every instance in `world` that depends on the
    /// prefab. Returns the rebuilt roots.
    pub fn finish_apply(
        &mut self,
        world: &mut World,
        root: EntityId,
        applied: &AppliedPrefab,
    ) -> Result<Vec<EntityId>, PrefabError> {
        self.store(&applied.path, applied.prefab.clone(), &applied.text);
        if !applied.adopted.is_empty() {
            let exp = self.expand(&applied.path)?;
            let local_to_owner: HashMap<EntityId, EntityId> =
                applied.adopted.iter().map(|(o, l)| (*l, *o)).collect();
            let mut inst = instance(world, root)?;
            for e in &exp.entities {
                // Adopted entities that are now nested instance members are
                // keyed `r/k`; the entity itself was adopted under its
                // prefab id, which the expansion maps back through the
                // nested root's entity map.
                if let Some(owner) = local_to_owner.get(&e.record.id) {
                    inst.entities.insert(e.key.clone(), *owner);
                }
            }
            for (owner, _) in &applied.adopted {
                if *owner != root {
                    world.remove::<PrefabInstance>(*owner);
                }
            }
            world.insert(root, inst)?;
        }
        // The applying instance is now its prefab plus whatever was not
        // applied (filtered out, or references the prefab cannot hold):
        // record exactly that before rebuilding from the new prefab.
        self.sync_instance(world, root)?;
        self.rebuild_dependents(world, &applied.path)
    }

    /// Rebuilds every instance in `world` whose expansion depends on the
    /// prefab at `path` (call after the prefab changed and its cache entry
    /// was invalidated or stored). Instances that fail are left as they are.
    pub fn rebuild_dependents(
        &mut self,
        world: &mut World,
        path: &str,
    ) -> Result<Vec<EntityId>, PrefabError> {
        let mut rebuilt = Vec::new();
        for r in self.instances_depending_on(world, path) {
            if self.rebuild_instance(world, r).is_ok() {
                rebuilt.push(r);
            }
        }
        world.update_global_transforms();
        Ok(rebuilt)
    }

    /// Instance roots in `world` whose prefab is `path` or (transitively)
    /// nests it. Instances whose prefab cannot be expanded are included if
    /// their own path is `path`.
    pub fn instances_depending_on(&mut self, world: &World, path: &str) -> Vec<EntityId> {
        instance_roots(world)
            .into_iter()
            .filter(|&r| {
                let Some(inst_path) = world.get::<PrefabInstance>(r).map(|i| i.path.clone()) else {
                    return false;
                };
                if inst_path == path {
                    return true;
                }
                self.expand(&inst_path)
                    .is_ok_and(|e| e.dependencies.contains(path))
            })
            .collect()
    }
}

/// High bit used to mark prefab-local ids while copying adopted entities
/// (ids never exceed [`EntityId::MAX`] = 2^52, so it cannot clash).
const ADOPT_MARK: u64 = 1 << 62;

/// The instance data of `root`.
fn instance(world: &World, root: EntityId) -> Result<PrefabInstance, PrefabError> {
    if !world.contains(root) {
        return Err(PrefabError::NoSuchEntity(root));
    }
    world
        .get::<PrefabInstance>(root)
        .map(|i| (*i).clone())
        .ok_or(PrefabError::NotAnInstance(root))
}

/// The instance entity for a prefab key (`None` if not materialized).
fn entity_of(
    inst: &PrefabInstance,
    exp: &ExpandedPrefab,
    root: EntityId,
    key: &str,
) -> Option<EntityId> {
    if key == exp.root_key {
        Some(root)
    } else if inst.removed.contains(key) {
        None
    } else {
        inst.entities.get(key).copied()
    }
}

/// Every entity with a [`PrefabInstance`], ascending.
pub fn instance_roots(world: &World) -> Vec<EntityId> {
    let mut v: Vec<EntityId> = world
        .ecs()
        .query::<(&crate::world::Uid, &PrefabInstance)>()
        .iter()
        .map(|(u, _)| u.0)
        .collect();
    v.sort_unstable();
    v
}

/// For every entity that belongs to a linked instance (other than the
/// instance roots themselves): its instance root and prefab key.
pub fn membership(world: &World) -> BTreeMap<EntityId, (EntityId, String)> {
    let mut out = BTreeMap::new();
    for r in instance_roots(world) {
        if let Some(inst) = world.get::<PrefabInstance>(r) {
            for (k, id) in &inst.entities {
                if *id != r && world.contains(*id) {
                    out.insert(*id, (r, k.clone()));
                }
            }
        }
    }
    out
}

/// Where an entity sits relative to linked prefab instances.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PrefabMembership {
    /// The instance root.
    pub root: EntityId,
    /// The prefab the instance links to.
    pub path: String,
    /// The entity's prefab key (the root key for the root itself).
    pub key: String,
    /// `true` for the instance root.
    pub is_root: bool,
}

/// The instance `id` belongs to (as root or member), if any. Members of
/// an instance nested in another instance's prefab report the outermost
/// instance; their key (`"7/2"`) shows the nesting.
pub fn membership_of(world: &World, id: EntityId) -> Option<PrefabMembership> {
    if let Some(inst) = world.get::<PrefabInstance>(id) {
        let key = inst
            .entities
            .iter()
            .find(|(_, e)| **e == id)
            .map(|(k, _)| k.clone())
            .unwrap_or_default();
        return Some(PrefabMembership {
            root: id,
            path: inst.path.clone(),
            key,
            is_root: true,
        });
    }
    let (root, key) = membership(world).remove(&id)?;
    let path = world.get::<PrefabInstance>(root)?.path.clone();
    Some(PrefabMembership {
        root,
        path,
        key,
        is_root: false,
    })
}

/// Raises the world's id allocator above every id claimed by an instance
/// map, so materializing one instance never takes an id another claims.
fn reserve_instance_ids(world: &mut World, roots: &[EntityId]) {
    let max = roots
        .iter()
        .filter_map(|r| world.get::<PrefabInstance>(*r).map(|i| i.entities.clone()))
        .flat_map(|m| m.into_values())
        .filter(|id| id.is_valid() && *id <= EntityId::MAX)
        .max();
    if let Some(max) = max {
        world.reserve_ids_through(max);
    }
}

/// A world containing `records` with their ids (no expansion).
fn document_world(records: &[EntityRecord]) -> Result<World, PrefabError> {
    let mut world = World::new();
    for r in records {
        world.spawn_with_id(r.id)?;
    }
    for r in records {
        world.apply_record(r.id, r)?;
    }
    Ok(world)
}

/// The records of `world` as stored in a scene or prefab file: members of
/// linked instances are left out (they are rebuilt from the prefab) and
/// instance roots keep only their id, parent, sibling order and
/// [`PrefabInstance`]. With `root`, only that entity and its descendants
/// are included. Ascending id order.
pub fn document_records(world: &World, root: Option<EntityId>) -> Vec<EntityRecord> {
    let members = membership(world);
    let ids: Vec<EntityId> = match root {
        Some(r) if world.contains(r) => {
            let mut v = vec![r];
            v.extend(world.descendants(r));
            v.sort_unstable();
            v
        }
        Some(_) => Vec::new(),
        None => world.entities(),
    };
    ids.into_iter()
        .filter(|id| !members.contains_key(id))
        .filter_map(|id| world.record(id).ok())
        .map(|rec| {
            if rec.prefab_instance.is_some() {
                EntityRecord {
                    id: rec.id,
                    parent: if Some(rec.id) == root {
                        None
                    } else {
                        rec.parent
                    },
                    sibling_order: if Some(rec.id) == root {
                        None
                    } else {
                        rec.sibling_order
                    },
                    prefab_instance: rec.prefab_instance,
                    ..EntityRecord::default()
                }
            } else if Some(rec.id) == root {
                EntityRecord {
                    parent: None,
                    sibling_order: None,
                    ..rec
                }
            } else {
                rec
            }
        })
        .collect()
}

/// The prefab key → instance entity map currently in effect (existing
/// entities only), plus prefab-local id → instance entity.
fn current_assignment(
    world: &World,
    root: EntityId,
    inst: &PrefabInstance,
    exp: &ExpandedPrefab,
) -> HashMap<EntityId, EntityId> {
    let mut map = HashMap::new();
    for e in &exp.entities {
        if let Some(owner) = entity_of(inst, exp, root, &e.key)
            && world.contains(owner)
        {
            map.insert(e.record.id, owner);
        }
    }
    map
}

/// The record a prefab entity resolves to in the owner document, before
/// overrides.
fn owner_record(
    e: &ExpandedEntity,
    owner: EntityId,
    assign: &HashMap<EntityId, EntityId>,
    is_root: bool,
    world: &World,
    root: EntityId,
) -> EntityRecord {
    let mut rec = e.record.clone();
    rec.prefab_instance = None;
    rec.remap_entity_refs(&mut |pid| assign.get(&pid).copied());
    rec.id = owner;
    if is_root {
        rec.parent = world.get::<Parent>(root).map(|p| *p);
        rec.sibling_order = world.get::<crate::SiblingOrder>(root).map(|s| *s);
    } else if rec.parent.is_none() {
        rec.parent = Some(Parent(root));
    }
    rec
}

/// Rebuilds an instance's entities (see [`PrefabCache::rebuild_instance`]).
fn apply_expansion(
    world: &mut World,
    root: EntityId,
    inst: &PrefabInstance,
    path: &str,
    exp: &ExpandedPrefab,
) -> Result<Vec<String>, PrefabError> {
    let mut warnings = exp.warnings.clone();
    // Which existing entities may be reused: members of this instance that
    // still sit under its root (anything else with a claimed id is foreign).
    let mut under_root: HashSet<EntityId> = world.descendants(root).into_iter().collect();
    under_root.insert(root);
    let mut claims_elsewhere: HashSet<EntityId> = HashSet::new();
    for r in instance_roots(world) {
        if r != root
            && let Some(other) = world.get::<PrefabInstance>(r)
        {
            claims_elsewhere.extend(other.entities.values().copied());
        }
    }
    let mut assign: Vec<(usize, EntityId)> = Vec::with_capacity(exp.entities.len());
    let mut used: HashSet<EntityId> = HashSet::from([root]);
    let mut fresh: Vec<usize> = Vec::new();
    for (i, e) in exp.entities.iter().enumerate() {
        if e.key == exp.root_key {
            assign.push((i, root));
            continue;
        }
        if inst.removed.contains(&e.key) {
            continue;
        }
        let reusable = inst.entities.get(&e.key).copied().filter(|id| {
            id.is_valid()
                && *id <= EntityId::MAX
                && !used.contains(id)
                && !claims_elsewhere.contains(id)
                && (!world.contains(*id) || under_root.contains(id))
        });
        match reusable {
            Some(id) => {
                used.insert(id);
                assign.push((i, id));
            }
            None => fresh.push(i),
        }
    }
    // Fresh ids must not take an id this instance claims but has not
    // spawned yet.
    if let Some(max) = assign.iter().map(|(_, id)| *id).max() {
        world.reserve_ids_through(max);
    }
    // Validate fresh allocations up front so a failure leaves no trace.
    if world.next_id().0 + fresh.len() as u64 > EntityId::MAX.0 + 1 {
        return Err(PrefabError::Invalid("entity ids exhausted".into()));
    }
    let old_members: HashSet<EntityId> = inst.entities.values().copied().collect();
    let mut created = Vec::new();
    for i in fresh {
        let id = world.next_id();
        world.spawn_with_id(id)?;
        created.push(id);
        assign.push((i, id));
    }
    let new_ids: HashSet<EntityId> = assign.iter().map(|(_, id)| *id).collect();
    // Members that are gone from the prefab (or now removed): keep the
    // children the instance added under them by moving those to the root.
    for &old in &old_members {
        if old == root || new_ids.contains(&old) || !world.contains(old) {
            continue;
        }
        if !under_root.contains(&old) || claims_elsewhere.contains(&old) {
            continue;
        }
        for c in world.children(old) {
            if !old_members.contains(&c) {
                world.insert(c, Parent(root))?;
            }
        }
        world.despawn_one(old)?;
    }
    let local_to_owner: HashMap<EntityId, EntityId> = assign
        .iter()
        .map(|(i, id)| (exp.entities[*i].record.id, *id))
        .collect();
    let mut new_inst = PrefabInstance {
        path: path.to_string(),
        entities: BTreeMap::new(),
        overrides: inst.overrides.clone(),
        removed: inst
            .removed
            .iter()
            .filter(|k| exp.get(k).is_some() && **k != exp.root_key)
            .cloned()
            .collect(),
    };
    let mut records = Vec::with_capacity(assign.len());
    for (i, owner) in &assign {
        let e = &exp.entities[*i];
        let is_root = e.key == exp.root_key;
        new_inst.entities.insert(e.key.clone(), *owner);
        let mut rec = owner_record(e, *owner, &local_to_owner, is_root, world, root);
        if let Some(ov) = inst.overrides.get(&e.key) {
            apply_override(&mut rec, ov, is_root, &e.key, &mut warnings);
        }
        records.push(rec);
    }
    for rec in &mut records {
        if rec.id == root {
            rec.prefab_instance = Some(new_inst.clone());
        }
    }
    for rec in &records {
        if let Err(e) = world.set_record(rec) {
            for id in &created {
                let _ = world.despawn_one(*id);
            }
            return Err(e.into());
        }
    }
    Ok(warnings)
}

/// Applies one entity's overrides to its resolved record. Entries that no
/// longer match the prefab (renamed fields, removed components) are skipped
/// with a warning.
fn apply_override(
    rec: &mut EntityRecord,
    ov: &EntityOverride,
    is_root: bool,
    key: &str,
    warnings: &mut Vec<String>,
) {
    for name in &ov.removed {
        match ComponentKind::from_name(name) {
            Some(kind) if !structural(kind, is_root) => {
                let _ = rec.set_json(kind, None);
            }
            Some(_) => {}
            None => warnings.push(format!(
                "prefab entity {key}: unknown component `{name}` in overrides"
            )),
        }
    }
    for (name, fields) in &ov.set {
        let Some(kind) = ComponentKind::from_name(name) else {
            warnings.push(format!(
                "prefab entity {key}: unknown component `{name}` in overrides"
            ));
            continue;
        };
        if structural(kind, is_root) {
            continue;
        }
        let mut value = match fields.get("") {
            Some(whole) => whole.clone(),
            None => match rec.get_json(kind) {
                Some(Ok(v)) => v,
                _ => {
                    warnings.push(format!(
                        "prefab entity {key}: override of `{name}` ignored (the prefab no longer has it)"
                    ));
                    continue;
                }
            },
        };
        for (path, v) in fields {
            if path.is_empty() {
                continue;
            }
            if !set_at_path(&mut value, path, v.clone()) {
                warnings.push(format!(
                    "prefab entity {key}: override `{name}.{path}` ignored (no such field)"
                ));
            }
        }
        if let Err(e) = rec.set_json(kind, Some(value)) {
            warnings.push(format!("prefab entity {key}: override ignored: {e}"));
        }
    }
}

/// The overrides that turn `expected` into `actual`.
fn diff_records(
    expected: &EntityRecord,
    actual: &EntityRecord,
    is_root: bool,
) -> Result<EntityOverride, PrefabError> {
    let mut ov = EntityOverride::default();
    for &kind in ComponentKind::ALL {
        if structural(kind, is_root) {
            continue;
        }
        match (expected.get_json(kind), actual.get_json(kind)) {
            (Some(e), Some(a)) => {
                let (e, a) = (e?, a?);
                if e != a {
                    let mut leaves = BTreeMap::new();
                    diff_json(&e, &a, String::new(), &mut leaves);
                    for (path, v) in leaves.iter_mut() {
                        normalize_floats(v, kind, last_segment(path));
                    }
                    ov.set.insert(kind.name().to_string(), leaves);
                }
            }
            (Some(_), None) => {
                ov.removed.insert(kind.name().to_string());
            }
            (None, Some(a)) => {
                let mut a = a?;
                normalize_floats(&mut a, kind, None);
                ov.set.insert(
                    kind.name().to_string(),
                    BTreeMap::from([(String::new(), a)]),
                );
            }
            (None, None) => {}
        }
    }
    Ok(ov)
}

fn last_segment(path: &str) -> Option<&str> {
    path.rsplit('/').next().filter(|s| !s.is_empty())
}

/// Escapes one field path segment (`~` → `~0`, `/` → `~1`).
fn escape_segment(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

fn unescape_segment(s: &str) -> String {
    s.replace("~1", "/").replace("~0", "~")
}

fn join_path(base: &str, key: &str) -> String {
    let key = escape_segment(key);
    if base.is_empty() {
        key
    } else {
        format!("{base}/{key}")
    }
}

/// Collects the leaves at which `target` differs from `base`. Objects are
/// only descended into when both have the same keys.
fn diff_json(base: &Value, target: &Value, path: String, out: &mut BTreeMap<String, Value>) {
    if base == target {
        return;
    }
    if let (Value::Object(b), Value::Object(t)) = (base, target)
        && b.len() == t.len()
        && b.keys().all(|k| t.contains_key(k))
    {
        for (k, tv) in t {
            if let Some(bv) = b.get(k) {
                diff_json(bv, tv, join_path(&path, k), out);
            }
        }
        return;
    }
    out.insert(path, target.clone());
}

/// Sets the value at an existing field path. Returns `false` if the path
/// does not exist.
fn set_at_path(target: &mut Value, path: &str, value: Value) -> bool {
    let segments: Vec<String> = path.split('/').map(unescape_segment).collect();
    let mut cursor = target;
    for (i, seg) in segments.iter().enumerate() {
        let Value::Object(map) = cursor else {
            return false;
        };
        let Some(next) = map.get_mut(seg) else {
            return false;
        };
        if i + 1 == segments.len() {
            *next = value;
            return true;
        }
        cursor = next;
    }
    false
}

/// Writes floats that are exact `f32` values in their shortest form
/// (`0.1` instead of `0.10000000149011612`). Every float of a component is
/// an `f32` except script fields of type `Float`, which are kept as is.
fn normalize_floats(v: &mut Value, kind: ComponentKind, key: Option<&str>) {
    let keep_f64 = kind == ComponentKind::Script && key == Some("Float");
    match v {
        Value::Number(n) if n.is_f64() && !keep_f64 => {
            if let Some(f) = n.as_f64() {
                let g = f as f32;
                if g.is_finite()
                    && f64::from(g) == f
                    && let Ok(short) = format!("{g}").parse::<f64>()
                    && let Some(num) = serde_json::Number::from_f64(short)
                {
                    *n = num;
                }
            }
        }
        Value::Array(a) => {
            for x in a {
                normalize_floats(x, kind, key);
            }
        }
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                normalize_floats(x, kind, Some(k.as_str()));
            }
        }
        _ => {}
    }
}

/// Entities an instance added directly under its prefab entities (the top
/// of each added subtree), with the key of the prefab entity they hang
/// under. Instance roots of other prefabs count as added entities.
fn added_entities(world: &World, root: EntityId, inst: &PrefabInstance) -> Vec<(String, EntityId)> {
    let mut members: BTreeMap<EntityId, String> = inst
        .entities
        .iter()
        .filter(|(_, id)| world.contains(**id))
        .map(|(k, id)| (*id, k.clone()))
        .collect();
    if !members.contains_key(&root)
        && let Some((k, _)) = inst.entities.iter().find(|(_, id)| **id == root)
    {
        members.insert(root, k.clone());
    }
    let mut out = Vec::new();
    for (id, key) in &members {
        for c in world.children(*id) {
            if !members.contains_key(&c) {
                out.push((key.clone(), c));
            }
        }
    }
    out
}

/// The linked instances that unpacking `inst` should leave behind for the
/// prefabs nested in its prefab: (owner entity, instance data in owner ids).
fn nested_instances_in_owner(
    inst: &PrefabInstance,
    exp: &ExpandedPrefab,
    root: EntityId,
) -> Vec<(EntityId, PrefabInstance)> {
    let mut out = Vec::new();
    for e in &exp.entities {
        let Some(nested) = &e.record.prefab_instance else {
            continue;
        };
        let Some(owner) = entity_of(inst, exp, root, &e.key) else {
            continue;
        };
        let mut entities = BTreeMap::new();
        let mut removed = nested.removed.clone();
        for (ckey, local) in &nested.entities {
            let Some(pkey) = exp.key_of(*local) else {
                continue;
            };
            match entity_of(inst, exp, root, pkey) {
                Some(o) => {
                    entities.insert(ckey.clone(), o);
                }
                None => {
                    removed.insert(ckey.clone());
                }
            }
        }
        out.push((
            owner,
            PrefabInstance {
                path: nested.path.clone(),
                entities,
                overrides: BTreeMap::new(),
                removed,
            },
        ));
    }
    out
}

#[cfg(test)]
mod tests;
