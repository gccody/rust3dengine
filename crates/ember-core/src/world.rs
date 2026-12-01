//! The ECS world, addressed through stable [`EntityId`]s.

use std::collections::{HashMap, HashSet};

use glam::Affine3A;
use hecs::Entity;
use serde::{Deserialize, Serialize};

use crate::EntityId;
use crate::components::*;

/// Errors produced by [`World`] operations.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WorldError {
    /// The entity does not exist.
    #[error("entity {0} does not exist")]
    NoSuchEntity(EntityId),
    /// An entity with this id already exists, or the id is invalid or
    /// above [`EntityId::MAX`].
    #[error("entity id {0} is invalid or already in use")]
    DuplicateId(EntityId),
    /// The entity does not have the requested component.
    #[error("entity {0} has no `{1}` component")]
    MissingComponent(EntityId, &'static str),
    /// Unknown component name.
    #[error("unknown component `{0}`")]
    UnknownComponent(String),
    /// Re-parenting would create a cycle.
    #[error("cannot parent {child} to {parent}: this would create a cycle")]
    HierarchyCycle {
        /// Entity being re-parented.
        child: EntityId,
        /// Requested parent.
        parent: EntityId,
    },
    /// Component data could not be (de)serialized.
    #[error("invalid component data for `{component}`: {message}")]
    InvalidData {
        /// Component name.
        component: &'static str,
        /// Error description.
        message: String,
    },
}

/// Stable id stored on every entity so ECS handles can be mapped back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uid(pub EntityId);

macro_rules! define_components {
    ($($variant:ident => $field:ident : $ty:ty),* $(,)?) => {
        /// The closed set of serializable built-in components.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum ComponentKind {
            $(
                #[doc = concat!("The [`", stringify!($ty), "`] component.")]
                $variant
            ),*
        }

        impl ComponentKind {
            /// Every component kind in declaration order.
            pub const ALL: &'static [ComponentKind] = &[$(ComponentKind::$variant),*];

            /// The snake_case name used in scene files and over RPC.
            pub fn name(self) -> &'static str {
                match self {
                    $(ComponentKind::$variant => stringify!($field)),*
                }
            }

            /// Parses a snake_case (or PascalCase) component name.
            pub fn from_name(name: &str) -> Option<ComponentKind> {
                match name {
                    $(stringify!($field) | stringify!($variant) => Some(ComponentKind::$variant),)*
                    _ => None,
                }
            }
        }

        /// A serializable snapshot of one entity and all of its built-in
        /// components. This is the unit stored in scene and prefab files.
        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct EntityRecord {
            /// Stable entity id.
            pub id: EntityId,
            $(
                #[doc = concat!("Optional [`", stringify!($ty), "`] component.")]
                #[serde(skip_serializing_if = "Option::is_none")]
                pub $field: Option<$ty>,
            )*
        }

        impl EntityRecord {
            /// The component kinds present in this record.
            pub fn kinds(&self) -> Vec<ComponentKind> {
                let mut kinds = Vec::new();
                $(if self.$field.is_some() { kinds.push(ComponentKind::$variant); })*
                kinds
            }
        }

        impl World {
            /// Captures the entity and all its components into a record.
            pub fn record(&self, id: EntityId) -> Result<EntityRecord, WorldError> {
                let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
                Ok(EntityRecord {
                    id,
                    $($field: self.ecs.get::<&$ty>(e).ok().map(|c| (*c).clone()),)*
                })
            }

            /// Inserts every component present in `record` into the entity,
            /// replacing existing ones. Components absent from the record are
            /// left untouched. The record's `id` is ignored.
            pub fn apply_record(&mut self, id: EntityId, record: &EntityRecord) -> Result<(), WorldError> {
                let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
                $(
                    if let Some(c) = &record.$field {
                        self.ecs.insert_one(e, c.clone()).map_err(|_| WorldError::NoSuchEntity(id))?;
                    }
                )*
                Ok(())
            }

            /// Lists the built-in components the entity has.
            pub fn component_kinds(&self, id: EntityId) -> Result<Vec<ComponentKind>, WorldError> {
                let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
                let mut kinds = Vec::new();
                $(if self.ecs.satisfies::<&$ty>(e) { kinds.push(ComponentKind::$variant); })*
                Ok(kinds)
            }

            /// Returns `true` if the entity has the component.
            pub fn has_component(&self, id: EntityId, kind: ComponentKind) -> bool {
                let Some(e) = self.handle(id) else { return false };
                match kind {
                    $(ComponentKind::$variant => self.ecs.satisfies::<&$ty>(e),)*
                }
            }

            /// Serializes one component to JSON.
            pub fn get_component_json(&self, id: EntityId, kind: ComponentKind) -> Result<serde_json::Value, WorldError> {
                let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
                match kind {
                    $(ComponentKind::$variant => {
                        let c = self.ecs.get::<&$ty>(e)
                            .map_err(|_| WorldError::MissingComponent(id, kind.name()))?;
                        serde_json::to_value(&*c).map_err(|err| WorldError::InvalidData {
                            component: kind.name(),
                            message: err.to_string(),
                        })
                    })*
                }
            }

            /// Replaces (or adds) one component from JSON. Missing fields take
            /// their default values. Setting `parent` validates the hierarchy.
            /// Numbers that do not fit an `f32` (which would become infinite)
            /// are rejected.
            pub fn set_component_json(&mut self, id: EntityId, kind: ComponentKind, value: serde_json::Value) -> Result<(), WorldError> {
                let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
                if !json_is_finite_f32(&value) {
                    return Err(WorldError::InvalidData {
                        component: kind.name(),
                        message: "numbers must be finite and fit in a 32-bit float".into(),
                    });
                }
                if kind == ComponentKind::Parent {
                    let parent: Parent = serde_json::from_value(value).map_err(|err| WorldError::InvalidData {
                        component: kind.name(),
                        message: err.to_string(),
                    })?;
                    return self.set_parent(id, Some(parent.0));
                }
                match kind {
                    $(ComponentKind::$variant => {
                        let c: $ty = serde_json::from_value(value).map_err(|err| WorldError::InvalidData {
                            component: kind.name(),
                            message: err.to_string(),
                        })?;
                        self.ecs.insert_one(e, c).map_err(|_| WorldError::NoSuchEntity(id))
                    })*
                }
            }

            /// Merges a partial JSON object into an existing component (or a
            /// default one if absent): only the given fields change.
            pub fn patch_component_json(&mut self, id: EntityId, kind: ComponentKind, patch: serde_json::Value) -> Result<(), WorldError> {
                let mut current = if self.has_component(id, kind) {
                    self.get_component_json(id, kind)?
                } else {
                    Self::default_component_json(kind)
                };
                merge_json(&mut current, patch);
                self.set_component_json(id, kind, current)
            }

            /// JSON of the default value of a component.
            pub fn default_component_json(kind: ComponentKind) -> serde_json::Value {
                match kind {
                    $(ComponentKind::$variant => serde_json::to_value(<$ty>::default()).unwrap_or(serde_json::Value::Null),)*
                }
            }

            /// Adds the default value of a component if it is not present.
            pub fn add_default_component(&mut self, id: EntityId, kind: ComponentKind) -> Result<(), WorldError> {
                let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
                if self.has_component(id, kind) {
                    return Ok(());
                }
                match kind {
                    $(ComponentKind::$variant => {
                        self.ecs.insert_one(e, <$ty>::default()).map_err(|_| WorldError::NoSuchEntity(id))
                    })*
                }
            }

            /// Removes one component.
            pub fn remove_component(&mut self, id: EntityId, kind: ComponentKind) -> Result<(), WorldError> {
                let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
                match kind {
                    $(ComponentKind::$variant => {
                        self.ecs.remove_one::<$ty>(e).map(|_| ()).map_err(|_| WorldError::MissingComponent(id, kind.name()))
                    })*
                }
            }
        }
    };
}

define_components! {
    Name => name: Name,
    Tags => tags: Tags,
    Transform => transform: Transform,
    Parent => parent: Parent,
    Camera => camera: Camera,
    MeshRenderer => mesh_renderer: MeshRenderer,
    DirectionalLight => directional_light: DirectionalLight,
    PointLight => point_light: PointLight,
    RigidBody => rigid_body: RigidBody,
    Velocity => velocity: Velocity,
    Collider => collider: Collider,
    Script => script: Script,
    AudioSource => audio_source: AudioSource,
    AudioListener => audio_listener: AudioListener,
}

/// Returns `false` if any number in `v` overflows an `f32`.
fn json_is_finite_f32(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Number(n) => n.as_f64().is_none_or(|f| (f as f32).is_finite()),
        serde_json::Value::Array(a) => a.iter().all(json_is_finite_f32),
        serde_json::Value::Object(o) => o.values().all(json_is_finite_f32),
        _ => true,
    }
}

/// Recursively merges `patch` into `target` (objects merge key-by-key, every
/// other value replaces).
fn merge_json(target: &mut serde_json::Value, patch: serde_json::Value) {
    match (target, patch) {
        (serde_json::Value::Object(t), serde_json::Value::Object(p)) => {
            for (k, v) in p {
                merge_json(t.entry(k).or_insert(serde_json::Value::Null), v);
            }
        }
        (t, p) => *t = p,
    }
}

/// The ECS world.
///
/// Entities are identified by stable [`EntityId`]s. Every entity carries a
/// [`Uid`] component mapping the ECS handle back to its id. Use
/// [`World::ecs`] / [`World::ecs_mut`] for high-performance system queries.
pub struct World {
    ecs: hecs::World,
    index: HashMap<EntityId, Entity>,
    next_id: u64,
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("World")
            .field("entities", &self.index.len())
            .field("next_id", &self.next_id)
            .finish()
    }
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

impl World {
    /// An empty world.
    pub fn new() -> Self {
        Self {
            ecs: hecs::World::new(),
            index: HashMap::new(),
            next_id: 1,
        }
    }

    /// Spawns an entity with a default [`Transform`].
    pub fn spawn(&mut self) -> EntityId {
        let id = EntityId(self.next_id);
        self.next_id += 1;
        let e = self.ecs.spawn((Uid(id), Transform::default()));
        self.index.insert(id, e);
        id
    }

    /// Spawns a named entity with a default [`Transform`].
    pub fn spawn_named(&mut self, name: impl Into<String>) -> EntityId {
        let id = self.spawn();
        let e = self.index[&id];
        // The entity was just spawned, so insertion cannot fail.
        let _ = self.ecs.insert_one(e, Name(name.into()));
        id
    }

    /// Spawns an empty entity (no components besides its id) with a specific
    /// id, as used when loading scenes.
    pub fn spawn_with_id(&mut self, id: EntityId) -> Result<EntityId, WorldError> {
        if !id.is_valid() || id > EntityId::MAX || self.index.contains_key(&id) {
            return Err(WorldError::DuplicateId(id));
        }
        let e = self.ecs.spawn((Uid(id),));
        self.index.insert(id, e);
        self.next_id = self.next_id.max(id.0 + 1);
        Ok(id)
    }

    /// Spawns a new entity from a record (the record's id is ignored and a
    /// fresh one is allocated). Parent links are copied verbatim.
    pub fn spawn_record(&mut self, record: &EntityRecord) -> EntityId {
        let id = EntityId(self.next_id);
        self.next_id += 1;
        let e = self.ecs.spawn((Uid(id),));
        self.index.insert(id, e);
        // The entity exists, so applying cannot fail.
        let _ = self.apply_record(id, record);
        id
    }

    /// The id the next spawned entity will receive.
    pub fn next_id(&self) -> EntityId {
        EntityId(self.next_id)
    }

    /// Despawns an entity and all of its descendants.
    /// Returns every despawned id (the entity first).
    pub fn despawn(&mut self, id: EntityId) -> Result<Vec<EntityId>, WorldError> {
        if !self.contains(id) {
            return Err(WorldError::NoSuchEntity(id));
        }
        let mut removed = vec![id];
        removed.extend(self.descendants(id));
        for r in &removed {
            if let Some(e) = self.index.remove(r) {
                let _ = self.ecs.despawn(e);
            }
        }
        Ok(removed)
    }

    /// Despawns a single entity without touching its children (they become
    /// roots until re-parented). Used by undo/redo to restore exact states.
    pub fn despawn_one(&mut self, id: EntityId) -> Result<(), WorldError> {
        let e = self.index.remove(&id).ok_or(WorldError::NoSuchEntity(id))?;
        let _ = self.ecs.despawn(e);
        Ok(())
    }

    /// Makes the entity exactly match `record`: spawns it with `record.id` if
    /// needed, removes every built-in component the record lacks and applies
    /// the rest. Parent links are restored verbatim (no cycle check).
    pub fn set_record(&mut self, record: &EntityRecord) -> Result<(), WorldError> {
        if !self.contains(record.id) {
            self.spawn_with_id(record.id)?;
        }
        let present = record.kinds();
        for kind in self.component_kinds(record.id)? {
            if !present.contains(&kind) {
                self.remove_component(record.id, kind)?;
            }
        }
        self.apply_record(record.id, record)
    }

    /// Removes every entity. Ids are not reused afterwards.
    pub fn clear(&mut self) {
        self.ecs.clear();
        self.index.clear();
    }

    /// Returns `true` if the entity exists.
    pub fn contains(&self, id: EntityId) -> bool {
        self.index.contains_key(&id)
    }

    /// Number of entities.
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// Returns `true` if there are no entities.
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// All entity ids in ascending (creation) order.
    pub fn entities(&self) -> Vec<EntityId> {
        let mut ids: Vec<EntityId> = self.index.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// The ECS handle of an entity.
    pub fn handle(&self, id: EntityId) -> Option<Entity> {
        self.index.get(&id).copied()
    }

    /// The stable id of an ECS handle.
    pub fn id_of(&self, entity: Entity) -> Option<EntityId> {
        self.ecs.get::<&Uid>(entity).ok().map(|u| u.0)
    }

    /// Read access to the underlying ECS for queries.
    pub fn ecs(&self) -> &hecs::World {
        &self.ecs
    }

    /// Write access to the underlying ECS for queries. Do not spawn or
    /// despawn through this handle; use [`World::spawn`] / [`World::despawn`].
    pub fn ecs_mut(&mut self) -> &mut hecs::World {
        &mut self.ecs
    }

    /// Inserts or replaces a component.
    pub fn insert<T: hecs::Component>(
        &mut self,
        id: EntityId,
        component: T,
    ) -> Result<(), WorldError> {
        let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
        self.ecs
            .insert_one(e, component)
            .map_err(|_| WorldError::NoSuchEntity(id))
    }

    /// Removes a component, returning it.
    pub fn remove<T: hecs::Component>(&mut self, id: EntityId) -> Option<T> {
        let e = self.handle(id)?;
        self.ecs.remove_one::<T>(e).ok()
    }

    /// Borrows a component immutably.
    pub fn get<T: hecs::Component>(&self, id: EntityId) -> Option<hecs::Ref<'_, T>> {
        let e = self.handle(id)?;
        self.ecs.get::<&T>(e).ok()
    }

    /// Borrows a component mutably.
    pub fn get_mut<T: hecs::Component>(&self, id: EntityId) -> Option<hecs::RefMut<'_, T>> {
        let e = self.handle(id)?;
        self.ecs.get::<&mut T>(e).ok()
    }

    /// Returns `true` if the entity has a component of type `T`.
    pub fn has<T: hecs::Component>(&self, id: EntityId) -> bool {
        self.handle(id).is_some_and(|e| self.ecs.satisfies::<&T>(e))
    }

    /// The entity's name, or an empty string.
    pub fn name(&self, id: EntityId) -> String {
        self.get::<Name>(id)
            .map(|n| n.0.clone())
            .unwrap_or_default()
    }

    /// First entity (lowest id) with the given name.
    pub fn find_by_name(&self, name: &str) -> Option<EntityId> {
        self.ecs
            .query::<(&Uid, &Name)>()
            .iter()
            .filter(|(_, n)| n.0 == name)
            .map(|(u, _)| u.0)
            .min()
    }

    /// All entities carrying `tag`, in ascending id order.
    pub fn find_by_tag(&self, tag: &str) -> Vec<EntityId> {
        let mut ids: Vec<EntityId> = self
            .ecs
            .query::<(&Uid, &Tags)>()
            .iter()
            .filter(|(_, t)| t.contains(tag))
            .map(|(u, _)| u.0)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// The parent of an entity, if it has a live one.
    pub fn parent(&self, id: EntityId) -> Option<EntityId> {
        self.get::<Parent>(id)
            .map(|p| p.0)
            .filter(|p| self.contains(*p))
    }

    /// Sets or clears the parent. Fails if this would create a cycle.
    /// The local transform is kept as-is (the entity moves with its new parent).
    pub fn set_parent(
        &mut self,
        child: EntityId,
        parent: Option<EntityId>,
    ) -> Result<(), WorldError> {
        let e = self.handle(child).ok_or(WorldError::NoSuchEntity(child))?;
        match parent {
            None => {
                let _ = self.ecs.remove_one::<Parent>(e);
                Ok(())
            }
            Some(p) => {
                if !self.contains(p) {
                    return Err(WorldError::NoSuchEntity(p));
                }
                // Walk up from the new parent; reaching `child` means a cycle.
                let mut cursor = Some(p);
                let mut guard = 0usize;
                while let Some(c) = cursor {
                    if c == child || guard > self.index.len() {
                        return Err(WorldError::HierarchyCycle { child, parent: p });
                    }
                    cursor = self.parent(c);
                    guard += 1;
                }
                self.ecs
                    .insert_one(e, Parent(p))
                    .map_err(|_| WorldError::NoSuchEntity(child))
            }
        }
    }

    /// Sets the parent while preserving the entity's current world transform.
    pub fn set_parent_keep_world(
        &mut self,
        child: EntityId,
        parent: Option<EntityId>,
    ) -> Result<(), WorldError> {
        self.update_global_transforms();
        let child_world = self.global_transform(child).0;
        self.set_parent(child, parent)?;
        let parent_world = parent
            .map(|p| self.global_transform(p).0)
            .unwrap_or(Affine3A::IDENTITY);
        if parent_world.matrix3.determinant().abs() < 1e-12 {
            // A degenerate (zero-scale) parent has no inverse: keep the
            // local transform as-is rather than producing NaNs.
            self.update_global_transforms();
            return Ok(());
        }
        let local = parent_world.inverse() * child_world;
        self.insert(child, Transform::from_affine(&local))?;
        self.update_global_transforms();
        Ok(())
    }

    /// Direct children in ascending id order.
    pub fn children(&self, id: EntityId) -> Vec<EntityId> {
        let mut ids: Vec<EntityId> = self
            .ecs
            .query::<(&Uid, &Parent)>()
            .iter()
            .filter(|(_, p)| p.0 == id)
            .map(|(u, _)| u.0)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Entities without a (live) parent, in ascending id order.
    pub fn roots(&self) -> Vec<EntityId> {
        self.entities()
            .into_iter()
            .filter(|id| self.parent(*id).is_none())
            .collect()
    }

    /// All descendants (depth-first, children in id order).
    pub fn descendants(&self, id: EntityId) -> Vec<EntityId> {
        let map = self.children_map();
        let mut out = Vec::new();
        let mut stack: Vec<EntityId> = map.get(&id).cloned().unwrap_or_default();
        stack.reverse();
        // The root counts as seen so a corrupt parent cycle can never list
        // it as its own descendant.
        let mut seen = HashSet::from([id]);
        while let Some(c) = stack.pop() {
            if !seen.insert(c) {
                continue;
            }
            out.push(c);
            if let Some(kids) = map.get(&c) {
                stack.extend(kids.iter().rev().copied());
            }
        }
        out
    }

    fn children_map(&self) -> HashMap<EntityId, Vec<EntityId>> {
        let mut map: HashMap<EntityId, Vec<EntityId>> = HashMap::new();
        for (u, p) in self.ecs.query::<(&Uid, &Parent)>().iter() {
            map.entry(p.0).or_default().push(u.0);
        }
        for v in map.values_mut() {
            v.sort_unstable();
        }
        map
    }

    /// The last computed world transform (identity if never computed).
    pub fn global_transform(&self, id: EntityId) -> GlobalTransform {
        self.get::<GlobalTransform>(id)
            .map(|g| *g)
            .unwrap_or_default()
    }

    /// The world transform of one entity computed from the *current* local
    /// transforms of it and its ancestors (O(depth)), without touching the
    /// cached [`GlobalTransform`]s. Use it where one fresh transform is
    /// needed mid-frame (camera queries, `world_position` in scripts)
    /// instead of [`World::update_global_transforms`], which is O(entities).
    /// Matches what `update_global_transforms` would compute; entities in a
    /// parent cycle (only possible through direct ECS edits) count as roots.
    pub fn live_global_transform(&self, id: EntityId) -> GlobalTransform {
        let local = |id: EntityId| {
            self.get::<Transform>(id)
                .map(|t| t.to_affine())
                .unwrap_or(Affine3A::IDENTITY)
        };
        let mut m = local(id);
        let mut cursor = self.parent(id);
        let mut depth = 0usize;
        while let Some(p) = cursor {
            depth += 1;
            if p == id || depth > self.index.len() {
                // A cycle: treat the entity as a root, like
                // `update_global_transforms` does.
                return GlobalTransform(local(id));
            }
            m = local(p) * m;
            cursor = self.parent(p);
        }
        GlobalTransform(m)
    }

    /// Recomputes [`GlobalTransform`] for every entity from the hierarchy.
    /// Entities trapped in a parent cycle (only possible through direct ECS
    /// edits) are treated as roots.
    ///
    /// This runs several times per frame, so it is written for speed: roots
    /// (usually most entities) are updated in one linear pass over the ECS
    /// archetypes, and only parented entities walk the hierarchy.
    pub fn update_global_transforms(&mut self) {
        // Every entity carries a GlobalTransform. Adding one moves the entity
        // to another archetype, so it happens once per entity, not per frame.
        let missing: Vec<Entity> = self
            .ecs
            .query::<Entity>()
            .without::<&GlobalTransform>()
            .iter()
            .collect();
        for e in missing {
            let _ = self.ecs.insert_one(e, GlobalTransform::default());
        }

        // Roots (no live parent): the world transform is the local one.
        let index = &self.index;
        let mut parented = false;
        for (t, p, g) in self
            .ecs
            .query_mut::<(Option<&Transform>, Option<&Parent>, &mut GlobalTransform)>()
        {
            if p.is_some_and(|p| index.contains_key(&p.0)) {
                parented = true;
                continue;
            }
            g.0 = t.map_or(Affine3A::IDENTITY, Transform::to_affine);
        }
        if !parented {
            return;
        }

        // Children: walk down from every root that has children.
        let map = self.children_map();
        let local = |world: &World, id: EntityId| -> Affine3A {
            world
                .get::<Transform>(id)
                .map(|t| t.to_affine())
                .unwrap_or(Affine3A::IDENTITY)
        };
        let mut roots: Vec<EntityId> = map
            .keys()
            .copied()
            .filter(|p| self.contains(*p) && self.parent(*p).is_none())
            .collect();
        roots.sort_unstable();
        let mut visited: HashSet<EntityId> = HashSet::new();
        let mut stack: Vec<(EntityId, Affine3A)> = Vec::new();
        for root in roots {
            let root_m = self.global_transform(root).0;
            if let Some(kids) = map.get(&root) {
                stack.extend(kids.iter().map(|&k| (k, root_m)));
            }
            while let Some((cur, parent_m)) = stack.pop() {
                if !visited.insert(cur) {
                    continue;
                }
                let world_m = parent_m * local(self, cur);
                if let Some(mut g) = self.get_mut::<GlobalTransform>(cur) {
                    g.0 = world_m;
                }
                if let Some(kids) = map.get(&cur) {
                    stack.extend(kids.iter().map(|&k| (k, world_m)));
                }
            }
        }
        // Parented entities that no root reaches are part of a cycle.
        let mut stranded: Vec<EntityId> = map
            .iter()
            .filter(|(p, _)| self.contains(**p))
            .flat_map(|(_, kids)| kids.iter().copied())
            .filter(|k| !visited.contains(k))
            .collect();
        stranded.sort_unstable();
        for id in stranded {
            log::warn!("entity {id} is part of a parent cycle; treating it as a root");
            let m = local(self, id);
            if let Some(mut g) = self.get_mut::<GlobalTransform>(id) {
                g.0 = m;
            }
        }
    }

    /// The straightforward hierarchy walk `update_global_transforms` must
    /// agree with (kept as a test oracle).
    #[cfg(test)]
    fn reference_global_transforms(&self) -> HashMap<EntityId, Affine3A> {
        let map = self.children_map();
        let mut computed: HashMap<EntityId, Affine3A> = HashMap::with_capacity(self.index.len());
        let mut stack: Vec<(EntityId, Affine3A)> = Vec::new();
        let local = |world: &World, id: EntityId| -> Affine3A {
            world
                .get::<Transform>(id)
                .map(|t| t.to_affine())
                .unwrap_or(Affine3A::IDENTITY)
        };
        let ids = self.entities();
        for &id in &ids {
            if self.parent(id).is_some() {
                continue;
            }
            stack.push((id, local(self, id)));
            while let Some((cur, world_m)) = stack.pop() {
                if computed.insert(cur, world_m).is_some() {
                    continue;
                }
                if let Some(kids) = map.get(&cur) {
                    for &k in kids {
                        stack.push((k, world_m * local(self, k)));
                    }
                }
            }
        }
        for &id in &ids {
            computed.entry(id).or_insert_with(|| local(self, id));
        }
        computed
    }

    /// Duplicates an entity and its descendants. Returns the new root id.
    /// The copy is parented to the original's parent.
    pub fn duplicate(&mut self, id: EntityId) -> Result<EntityId, WorldError> {
        let mut records = vec![self.record(id)?];
        for d in self.descendants(id) {
            records.push(self.record(d)?);
        }
        let ids = self.instantiate_records(&records)?;
        Ok(ids[0])
    }

    /// Spawns copies of `records` with fresh ids, remapping `parent` links and
    /// entity-typed script fields that point inside the set. Returns the new
    /// ids in the same order as `records`.
    pub fn instantiate_records(
        &mut self,
        records: &[EntityRecord],
    ) -> Result<Vec<EntityId>, WorldError> {
        let mut remap: HashMap<EntityId, EntityId> = HashMap::new();
        let mut new_ids = Vec::with_capacity(records.len());
        for r in records {
            let id = EntityId(self.next_id);
            self.next_id += 1;
            remap.insert(r.id, id);
            new_ids.push(id);
        }
        for (r, &id) in records.iter().zip(&new_ids) {
            let mut r = r.clone();
            r.id = id;
            if let Some(p) = &mut r.parent {
                if let Some(np) = remap.get(&p.0) {
                    p.0 = *np;
                } else if !self.contains(p.0) {
                    r.parent = None;
                }
            }
            if let Some(script) = &mut r.script {
                for v in script.fields.values_mut() {
                    if let FieldValue::Entity(e) = v
                        && let Some(ne) = remap.get(e)
                    {
                        *e = *ne;
                    }
                }
            }
            let e = self.ecs.spawn((Uid(id),));
            self.index.insert(id, e);
            self.apply_record(id, &r)?;
        }
        Ok(new_ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Quat, Vec3};

    #[test]
    fn spawn_assigns_unique_increasing_ids() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        assert!(b > a);
        assert!(w.contains(a) && w.contains(b));
        assert_eq!(w.len(), 2);
        assert!(w.has::<Transform>(a));
    }

    #[test]
    fn ids_not_reused_after_despawn() {
        let mut w = World::new();
        let a = w.spawn();
        w.despawn(a).unwrap();
        let b = w.spawn();
        assert_ne!(a, b);
        assert!(!w.contains(a));
    }

    #[test]
    fn spawn_with_id_rejects_duplicates_and_invalid() {
        let mut w = World::new();
        w.spawn_with_id(EntityId(10)).unwrap();
        assert_eq!(
            w.spawn_with_id(EntityId(10)),
            Err(WorldError::DuplicateId(EntityId(10)))
        );
        assert!(w.spawn_with_id(EntityId::INVALID).is_err());
        assert!(w.spawn_with_id(EntityId(u64::MAX)).is_err());
        assert!(w.spawn_with_id(EntityId(EntityId::MAX.0 + 1)).is_err());
        assert_eq!(w.spawn(), EntityId(11));
    }

    #[test]
    fn insert_get_remove() {
        let mut w = World::new();
        let a = w.spawn();
        w.insert(a, Camera::default()).unwrap();
        assert!(w.get::<Camera>(a).is_some());
        w.get_mut::<Camera>(a).unwrap().fov_y_degrees = 75.0;
        assert_eq!(w.get::<Camera>(a).unwrap().fov_y_degrees, 75.0);
        assert!(w.remove::<Camera>(a).is_some());
        assert!(w.get::<Camera>(a).is_none());
        assert!(w.insert(EntityId(999), Camera::default()).is_err());
    }

    #[test]
    fn find_by_name_and_tag() {
        let mut w = World::new();
        let a = w.spawn_named("Player");
        let b = w.spawn_named("Enemy");
        w.insert(b, Tags(vec!["enemy".into()])).unwrap();
        let c = w.spawn_named("Enemy");
        w.insert(c, Tags(vec!["enemy".into(), "boss".into()]))
            .unwrap();
        assert_eq!(w.find_by_name("Player"), Some(a));
        assert_eq!(w.find_by_name("Enemy"), Some(b));
        assert_eq!(w.find_by_name("Nobody"), None);
        assert_eq!(w.find_by_tag("enemy"), vec![b, c]);
        assert_eq!(w.find_by_tag("boss"), vec![c]);
        assert_eq!(w.name(a), "Player");
    }

    #[test]
    fn hierarchy_and_global_transforms() {
        let mut w = World::new();
        let root = w.spawn();
        let child = w.spawn();
        let grandchild = w.spawn();
        w.insert(
            root,
            Transform::from_translation(Vec3::new(1.0, 0.0, 0.0)).with_scale(Vec3::splat(2.0)),
        )
        .unwrap();
        w.insert(child, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
            .unwrap();
        w.insert(
            grandchild,
            Transform::from_translation(Vec3::new(0.0, 0.0, 1.0)),
        )
        .unwrap();
        w.set_parent(child, Some(root)).unwrap();
        w.set_parent(grandchild, Some(child)).unwrap();
        w.update_global_transforms();
        assert!(
            w.global_transform(child)
                .translation()
                .abs_diff_eq(Vec3::new(1.0, 2.0, 0.0), 1e-5)
        );
        assert!(
            w.global_transform(grandchild)
                .translation()
                .abs_diff_eq(Vec3::new(1.0, 2.0, 2.0), 1e-5)
        );
        assert_eq!(w.children(root), vec![child]);
        assert_eq!(w.descendants(root), vec![child, grandchild]);
        assert_eq!(w.roots(), vec![root]);
        assert_eq!(w.parent(grandchild), Some(child));
    }

    #[test]
    fn live_global_transform_matches_the_cached_hierarchy() {
        let mut w = World::new();
        let root = w.spawn();
        let child = w.spawn();
        let grandchild = w.spawn();
        let loner = w.spawn();
        w.insert(
            root,
            Transform::from_translation(Vec3::new(1.0, 0.0, 0.0))
                .with_rotation(Quat::from_rotation_y(0.7))
                .with_scale(Vec3::splat(2.0)),
        )
        .unwrap();
        w.insert(child, Transform::from_translation(Vec3::new(0.0, 1.0, 3.0)))
            .unwrap();
        w.insert(
            grandchild,
            Transform::from_translation(Vec3::new(0.5, 0.0, 1.0))
                .with_rotation(Quat::from_rotation_x(0.3)),
        )
        .unwrap();
        w.insert(
            loner,
            Transform::from_translation(Vec3::new(-4.0, 2.0, 0.0)),
        )
        .unwrap();
        w.set_parent(child, Some(root)).unwrap();
        w.set_parent(grandchild, Some(child)).unwrap();
        // Moving the root after the last update: the live value sees it,
        // the cached one does not (until the next update).
        w.update_global_transforms();
        w.get_mut::<Transform>(root).unwrap().translation = Vec3::new(9.0, 0.0, 0.0);
        let live = w.live_global_transform(grandchild);
        assert!(!live.0.abs_diff_eq(w.global_transform(grandchild).0, 1e-4));
        w.update_global_transforms();
        for id in [root, child, grandchild, loner] {
            assert!(
                w.live_global_transform(id)
                    .0
                    .abs_diff_eq(w.global_transform(id).0, 1e-5),
                "{id}"
            );
        }
        // Parent cycles (raw ECS edits) count as roots, as in the update.
        let a = w.spawn();
        let b = w.spawn();
        let c = w.spawn();
        w.insert(a, Transform::from_translation(Vec3::X)).unwrap();
        w.insert(c, Transform::from_translation(Vec3::Z)).unwrap();
        w.insert(a, Parent(b)).unwrap();
        w.insert(b, Parent(a)).unwrap();
        w.insert(c, Parent(a)).unwrap();
        w.update_global_transforms();
        for id in [a, b, c] {
            assert_eq!(w.live_global_transform(id), w.global_transform(id));
        }
        assert_eq!(
            w.live_global_transform(EntityId(999)),
            GlobalTransform::default()
        );
    }

    #[test]
    fn fast_global_transforms_match_the_reference_walk() {
        let mut w = World::new();
        let mut ids = Vec::new();
        // A deterministic pseudo-random forest with dead parents, an
        // entity without a transform and a raw-ECS parent cycle.
        let mut seed = 12345u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for i in 0..300u64 {
            let id = w.spawn();
            let f = |n: u64| (n % 1000) as f32 / 100.0 - 5.0;
            let t = Transform::from_translation(Vec3::new(f(next()), f(next()), f(next())))
                .with_rotation(Quat::from_rotation_y(f(next())))
                .with_scale(Vec3::splat(0.5 + (next() % 100) as f32 / 100.0));
            w.insert(id, t).unwrap();
            if i > 0 && next() % 3 == 0 {
                let parent = ids[(next() % ids.len() as u64) as usize];
                w.set_parent(id, Some(parent)).unwrap();
            }
            ids.push(id);
        }
        let bare = w.spawn();
        w.remove::<Transform>(bare);
        w.set_parent(bare, Some(ids[3])).unwrap();
        let orphan = w.spawn();
        w.insert(orphan, Parent(EntityId(99_999))).unwrap();
        let a = w.spawn();
        let b = w.spawn();
        let c = w.spawn();
        w.insert(a, Parent(b)).unwrap();
        w.insert(b, Parent(a)).unwrap();
        w.insert(c, Parent(a)).unwrap();
        w.despawn_one(ids[10]).unwrap(); // its children become roots
        for _ in 0..2 {
            w.update_global_transforms();
            let reference = w.reference_global_transforms();
            assert_eq!(reference.len(), w.len());
            for (id, m) in reference {
                assert!(w.global_transform(id).0.abs_diff_eq(m, 1e-4), "entity {id}");
            }
            // Move things and update again (stale values must not survive).
            for &id in ids.iter().step_by(7) {
                if let Some(mut t) = w.get_mut::<Transform>(id) {
                    t.translation.y += 1.0;
                }
            }
        }
    }

    #[test]
    fn set_parent_rejects_cycles() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        w.set_parent(b, Some(a)).unwrap();
        assert!(matches!(
            w.set_parent(a, Some(b)),
            Err(WorldError::HierarchyCycle { .. })
        ));
        assert!(matches!(
            w.set_parent(a, Some(a)),
            Err(WorldError::HierarchyCycle { .. })
        ));
        w.set_parent(b, None).unwrap();
        assert_eq!(w.parent(b), None);
    }

    #[test]
    fn cycle_through_raw_ecs_does_not_hang() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        w.insert(a, Parent(b)).unwrap();
        w.insert(b, Parent(a)).unwrap();
        w.update_global_transforms();
        assert!(w.has::<GlobalTransform>(a));
        assert!(w.has::<GlobalTransform>(b));
        assert_eq!(w.descendants(a), vec![b]);
        assert_eq!(w.despawn(a).unwrap(), vec![a, b]);
    }

    #[test]
    fn set_parent_keep_world_preserves_position() {
        let mut w = World::new();
        let p = w.spawn();
        w.insert(
            p,
            Transform::from_translation(Vec3::new(5.0, 0.0, 0.0))
                .with_rotation(Quat::from_rotation_y(1.0)),
        )
        .unwrap();
        let c = w.spawn();
        w.insert(c, Transform::from_translation(Vec3::new(1.0, 2.0, 3.0)))
            .unwrap();
        w.set_parent_keep_world(c, Some(p)).unwrap();
        assert!(
            w.global_transform(c)
                .translation()
                .abs_diff_eq(Vec3::new(1.0, 2.0, 3.0), 1e-4)
        );
        w.set_parent_keep_world(c, None).unwrap();
        assert!(
            w.get::<Transform>(c)
                .unwrap()
                .translation
                .abs_diff_eq(Vec3::new(1.0, 2.0, 3.0), 1e-4)
        );
    }

    #[test]
    fn despawn_is_recursive() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        let c = w.spawn();
        let other = w.spawn();
        w.set_parent(b, Some(a)).unwrap();
        w.set_parent(c, Some(b)).unwrap();
        let removed = w.despawn(a).unwrap();
        assert_eq!(removed, vec![a, b, c]);
        assert_eq!(w.entities(), vec![other]);
        assert_eq!(w.despawn(a), Err(WorldError::NoSuchEntity(a)));
    }

    #[test]
    fn component_names_round_trip() {
        for &k in ComponentKind::ALL {
            assert_eq!(ComponentKind::from_name(k.name()), Some(k));
        }
        assert_eq!(
            ComponentKind::from_name("MeshRenderer"),
            Some(ComponentKind::MeshRenderer)
        );
        assert_eq!(ComponentKind::from_name("nope"), None);
    }

    #[test]
    fn json_reflection_get_set_patch_remove() {
        let mut w = World::new();
        let a = w.spawn();
        let t = w.get_component_json(a, ComponentKind::Transform).unwrap();
        assert_eq!(t["translation"], serde_json::json!([0.0, 0.0, 0.0]));
        w.set_component_json(
            a,
            ComponentKind::Transform,
            serde_json::json!({"translation": [1.0, 2.0, 3.0]}),
        )
        .unwrap();
        assert_eq!(
            w.get::<Transform>(a).unwrap().translation,
            Vec3::new(1.0, 2.0, 3.0)
        );
        assert_eq!(w.get::<Transform>(a).unwrap().scale, Vec3::ONE);

        w.patch_component_json(
            a,
            ComponentKind::Transform,
            serde_json::json!({"scale": [2.0, 2.0, 2.0]}),
        )
        .unwrap();
        let t = *w.get::<Transform>(a).unwrap();
        assert_eq!(t.translation, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(t.scale, Vec3::splat(2.0));

        // Patch on a missing component starts from the default.
        w.patch_component_json(
            a,
            ComponentKind::PointLight,
            serde_json::json!({"range": 3.0}),
        )
        .unwrap();
        assert_eq!(w.get::<PointLight>(a).unwrap().range, 3.0);
        assert_eq!(
            w.get::<PointLight>(a).unwrap().intensity,
            PointLight::default().intensity
        );

        assert!(matches!(
            w.get_component_json(a, ComponentKind::Camera),
            Err(WorldError::MissingComponent(_, "camera"))
        ));
        assert!(matches!(
            w.set_component_json(
                a,
                ComponentKind::Camera,
                serde_json::json!({"fov_y_degrees": "wide"})
            ),
            Err(WorldError::InvalidData {
                component: "camera",
                ..
            })
        ));
        w.remove_component(a, ComponentKind::PointLight).unwrap();
        assert!(!w.has_component(a, ComponentKind::PointLight));
        assert!(w.remove_component(a, ComponentKind::PointLight).is_err());
    }

    #[test]
    fn json_rejects_values_overflowing_f32() {
        let mut w = World::new();
        let a = w.spawn();
        let err = w
            .set_component_json(
                a,
                ComponentKind::Transform,
                serde_json::json!({"translation": [1e39, 0.0, 0.0]}),
            )
            .unwrap_err();
        assert!(matches!(err, WorldError::InvalidData { .. }));
        assert_eq!(w.get::<Transform>(a).unwrap().translation, Vec3::ZERO);
    }

    #[test]
    fn keep_world_reparent_under_zero_scale_parent_is_safe() {
        let mut w = World::new();
        let p = w.spawn();
        w.insert(p, Transform::IDENTITY.with_scale(Vec3::ZERO))
            .unwrap();
        let c = w.spawn();
        w.insert(c, Transform::from_translation(Vec3::X)).unwrap();
        w.set_parent_keep_world(c, Some(p)).unwrap();
        assert_eq!(w.parent(c), Some(p));
        assert!(w.get::<Transform>(c).unwrap().translation.is_finite());
    }

    #[test]
    fn parent_via_json_validates_cycles() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        w.set_component_json(b, ComponentKind::Parent, serde_json::json!(a.0))
            .unwrap();
        assert_eq!(w.parent(b), Some(a));
        assert!(
            w.set_component_json(a, ComponentKind::Parent, serde_json::json!(b.0))
                .is_err()
        );
    }

    #[test]
    fn every_component_default_round_trips_through_json() {
        let mut w = World::new();
        let a = w.spawn();
        for &k in ComponentKind::ALL {
            if k == ComponentKind::Parent {
                continue;
            }
            w.add_default_component(a, k).unwrap();
            let json = w.get_component_json(a, k).unwrap();
            w.set_component_json(a, k, json.clone()).unwrap();
            assert_eq!(w.get_component_json(a, k).unwrap(), json, "{k:?}");
        }
        assert_eq!(
            w.component_kinds(a).unwrap().len(),
            ComponentKind::ALL.len() - 1
        );
    }

    #[test]
    fn record_and_apply() {
        let mut w = World::new();
        let a = w.spawn_named("Box");
        w.insert(a, MeshRenderer::default()).unwrap();
        let rec = w.record(a).unwrap();
        assert_eq!(
            rec.kinds(),
            vec![
                ComponentKind::Name,
                ComponentKind::Transform,
                ComponentKind::MeshRenderer
            ]
        );
        let b = w.spawn_record(&rec);
        assert_ne!(a, b);
        assert_eq!(w.name(b), "Box");
        assert!(w.has::<MeshRenderer>(b));
    }

    #[test]
    fn duplicate_copies_subtree_and_remaps() {
        let mut w = World::new();
        let root = w.spawn_named("Root");
        let child = w.spawn_named("Child");
        w.set_parent(child, Some(root)).unwrap();
        let mut script = Script::new("scripts/a.spk");
        script
            .fields
            .insert("target".into(), FieldValue::Entity(child));
        w.insert(root, script).unwrap();

        let copy = w.duplicate(root).unwrap();
        let copy_children = w.children(copy);
        assert_eq!(copy_children.len(), 1);
        assert_eq!(w.name(copy_children[0]), "Child");
        let s = w.get::<Script>(copy).unwrap();
        assert_eq!(s.fields["target"], FieldValue::Entity(copy_children[0]));
        // Original untouched.
        assert_eq!(w.children(root), vec![child]);
    }

    #[test]
    fn duplicate_child_keeps_external_parent() {
        let mut w = World::new();
        let root = w.spawn();
        let child = w.spawn();
        w.set_parent(child, Some(root)).unwrap();
        let copy = w.duplicate(child).unwrap();
        assert_eq!(w.parent(copy), Some(root));
    }

    #[test]
    fn set_record_restores_exact_state() {
        let mut w = World::new();
        let a = w.spawn_named("A");
        w.insert(a, Camera::default()).unwrap();
        let snapshot = w.record(a).unwrap();
        w.remove::<Camera>(a);
        w.insert(a, PointLight::default()).unwrap();
        w.insert(a, Name("B".into())).unwrap();
        w.set_record(&snapshot).unwrap();
        assert_eq!(w.record(a).unwrap(), snapshot);
        // Restoring a deleted entity recreates it with the same id.
        w.despawn(a).unwrap();
        w.set_record(&snapshot).unwrap();
        assert_eq!(w.record(a).unwrap(), snapshot);
    }

    #[test]
    fn despawn_one_keeps_children() {
        let mut w = World::new();
        let p = w.spawn();
        let c = w.spawn();
        w.set_parent(c, Some(p)).unwrap();
        w.despawn_one(p).unwrap();
        assert!(w.contains(c));
        assert_eq!(w.parent(c), None);
        assert!(w.despawn_one(p).is_err());
    }

    #[test]
    fn clear_keeps_id_monotonic() {
        let mut w = World::new();
        let a = w.spawn();
        w.clear();
        assert!(w.is_empty());
        assert!(w.spawn() > a);
    }

    #[test]
    fn id_of_maps_handles_back() {
        let mut w = World::new();
        let a = w.spawn();
        let h = w.handle(a).unwrap();
        assert_eq!(w.id_of(h), Some(a));
    }
}
