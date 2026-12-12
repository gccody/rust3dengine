//! The ECS world, addressed through stable [`EntityId`]s.

use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use glam::Affine3A;
use hecs::Entity;
use serde::{Deserialize, Serialize};

use crate::activation::Inactive;
use crate::animation::{Animator, MorphWeights, Skin};
use crate::blockout::Blockout;
use crate::changes::{ChangeCursor, ChangeLog, Changes, ContentChanges, ContentCursor};
use crate::compact::{CaptureError, Node};
use crate::components::*;
use crate::decal::Decal;
use crate::editor_flags::EditorFlags;
use crate::global_pass::GlobalPass;
use crate::hierarchy::SiblingOrder;
use crate::ik::{FootIk, LookAtIk, TwoBoneIk};
use crate::lighting::{AreaLight, IrradianceVolume};
use crate::lod::Lod;
use crate::lookdev::{LightCookie, LightProfile, SpotLight};
use crate::navigation::{NavAgent, NavArea, NavLink, NavMeshSurface, NavObstacle};
use crate::network::NetworkSync;
use crate::par_write::WriteTargets;
use crate::particles::ParticleEmitter;
use crate::persistent::Persistent;
use crate::physics::{CharacterController, InterpolatedPose, Joint, MeshCollider};
use crate::prefab::PrefabInstance;
use crate::render_features::{PostProcessVolume, ReflectionProbe};
use crate::sequence::SequencePlayer;
use crate::spline::{NavPatrol, PathFollower, Spline};
use crate::ui::{
    UiButton, UiCanvas, UiContentFit, UiDropdown, UiGroup, UiImage, UiLayout, UiLayoutElement,
    UiNavigation, UiRect, UiScrollView, UiSlider, UiText, UiTextField, UiToggle,
};
use crate::vehicle::{Vehicle, VehicleWheel};
use crate::{EntityId, IdMap};

/// Errors produced by [`World`] operations.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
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

            /// The Rust type of the component.
            fn type_id(self) -> TypeId {
                match self {
                    $(ComponentKind::$variant => TypeId::of::<$ty>(),)*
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

            /// Returns `true` if the record carries the component.
            pub fn has(&self, kind: ComponentKind) -> bool {
                match kind {
                    $(ComponentKind::$variant => self.$field.is_some(),)*
                }
            }

            /// One component as JSON (`None` if the record lacks it).
            pub fn get_json(&self, kind: ComponentKind) -> Option<Result<serde_json::Value, WorldError>> {
                match kind {
                    $(ComponentKind::$variant => self.$field.as_ref().map(|c| {
                        serde_json::to_value(c).map_err(|err| WorldError::InvalidData {
                            component: kind.name(),
                            message: err.to_string(),
                        })
                    }),)*
                }
            }

            /// Sets (`Some`) or removes (`None`) one component from JSON.
            /// Unlike [`World::set_component_json`] no hierarchy validation
            /// happens: records are plain data.
            pub fn set_json(&mut self, kind: ComponentKind, value: Option<serde_json::Value>) -> Result<(), WorldError> {
                match kind {
                    $(ComponentKind::$variant => {
                        self.$field = match value {
                            None => None,
                            Some(v) => {
                                if !json_is_finite_f32(&v) {
                                    return Err(WorldError::InvalidData {
                                        component: kind.name(),
                                        message: "numbers must be finite and fit in a 32-bit float".into(),
                                    });
                                }
                                Some(serde_json::from_value(v).map_err(|err| WorldError::InvalidData {
                                    component: kind.name(),
                                    message: err.to_string(),
                                })?)
                            }
                        };
                    })*
                }
                Ok(())
            }

            /// Copies one component (or its absence) from `other`.
            pub fn copy_component_from(&mut self, other: &EntityRecord, kind: ComponentKind) {
                match kind {
                    $(ComponentKind::$variant => self.$field = other.$field.clone(),)*
                }
            }

            /// The record as a compact serialization tree: every component
            /// with its default fields omitted (see [`crate::compact`]).
            pub fn compact_node(&self) -> Result<Node, CaptureError> {
                let mut fields: Vec<(&'static str, Node)> = vec![("id", Node::U64(self.id.0))];
                $(
                    if let Some(c) = &self.$field {
                        fields.push((stringify!($field), crate::compact::compact(c)?));
                    }
                )*
                Ok(Node::Struct("EntityRecord", fields))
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
                self.note_change_mut(id);
                // Whatever the record holds: an edit that may reach the subtree.
                self.note_content_mut(id, true);
                if record.animator.is_some() {
                    self.note_kind_edit(ComponentKind::Animator);
                }
                if let Some(p) = &record.parent {
                    let old = self.raw_parent(id);
                    self.note_parent(id, old, Some(p.0));
                }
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
                if kind == ComponentKind::Parent {
                    self.invalidate_children();
                }
                self.note_kind_edit(kind);
                self.note_change_mut(id);
                self.note_kind_content_mut(id, kind);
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
                if kind == ComponentKind::Parent {
                    self.invalidate_children();
                }
                self.note_kind_edit(kind);
                self.note_change_mut(id);
                self.note_kind_content_mut(id, kind);
                match kind {
                    $(ComponentKind::$variant => {
                        self.ecs.insert_one(e, <$ty>::default()).map_err(|_| WorldError::NoSuchEntity(id))
                    })*
                }
            }

            /// Removes one component.
            pub fn remove_component(&mut self, id: EntityId, kind: ComponentKind) -> Result<(), WorldError> {
                let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
                self.note_change_mut(id);
                self.note_kind_edit(kind);
                self.note_kind_content_mut(id, kind);
                if kind == ComponentKind::Parent {
                    let old = self.raw_parent(id);
                    self.note_parent(id, old, None);
                }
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
    Inactive => inactive: Inactive,
    SiblingOrder => sibling_order: SiblingOrder,
    Joint => joint: Joint,
    CharacterController => character_controller: CharacterController,
    MeshCollider => mesh_collider: MeshCollider,
    Animator => animator: Animator,
    Skin => skin: Skin,
    MorphWeights => morph_weights: MorphWeights,
    NavMeshSurface => nav_mesh_surface: NavMeshSurface,
    NavAgent => nav_agent: NavAgent,
    NavObstacle => nav_obstacle: NavObstacle,
    NavLink => nav_link: NavLink,
    NavArea => nav_area: NavArea,
    SpotLight => spot_light: SpotLight,
    PrefabInstance => prefab_instance: PrefabInstance,
    Persistent => persistent: Persistent,
    UiCanvas => ui_canvas: UiCanvas,
    UiRect => ui_rect: UiRect,
    UiImage => ui_image: UiImage,
    UiText => ui_text: UiText,
    UiButton => ui_button: UiButton,
    UiToggle => ui_toggle: UiToggle,
    UiSlider => ui_slider: UiSlider,
    UiTextField => ui_text_field: UiTextField,
    UiDropdown => ui_dropdown: UiDropdown,
    UiScrollView => ui_scroll_view: UiScrollView,
    UiLayout => ui_layout: UiLayout,
    UiLayoutElement => ui_layout_element: UiLayoutElement,
    UiContentFit => ui_content_fit: UiContentFit,
    UiGroup => ui_group: UiGroup,
    UiNavigation => ui_navigation: UiNavigation,
    Blockout => blockout: Blockout,
    ParticleEmitter => particle_emitter: ParticleEmitter,
    Lod => lod: Lod,
    ReflectionProbe => reflection_probe: ReflectionProbe,
    PostProcessVolume => post_process_volume: PostProcessVolume,
    Decal => decal: Decal,
    IrradianceVolume => irradiance_volume: IrradianceVolume,
    AreaLight => area_light: AreaLight,
    LightProfile => light_profile: LightProfile,
    LightCookie => light_cookie: LightCookie,
    TwoBoneIk => two_bone_ik: TwoBoneIk,
    LookAtIk => look_at_ik: LookAtIk,
    FootIk => foot_ik: FootIk,
    SequencePlayer => sequence_player: SequencePlayer,
    Vehicle => vehicle: Vehicle,
    VehicleWheel => vehicle_wheel: VehicleWheel,
    NetworkSync => network_sync: NetworkSync,
    Spline => spline: Spline,
    PathFollower => path_follower: PathFollower,
    NavPatrol => nav_patrol: NavPatrol,
    EditorFlags => editor_flags: EditorFlags,
}

/// What [`World::instantiate_records`] does with entity references (parent
/// links, joint targets, entity script fields) that point at entities
/// *outside* the copied set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutsideRefs {
    /// Keep them: right when copying within the same world (duplicating an
    /// entity that follows the scene camera should still follow it).
    Keep,
    /// Clear them (parent removed, other references set to
    /// [`EntityId::INVALID`]): required whenever the records come from
    /// another document (a prefab or another scene), where such ids would
    /// silently point at unrelated entities of this world.
    Clear,
}

impl EntityRecord {
    /// Rewrites every entity reference the record holds: the parent link,
    /// a joint target, entity-typed script fields and signal connection
    /// targets (of every script), skin joints, animator
    /// nodes, UI widget references (slider fill/handle, toggle graphic,
    /// text-field text, scroll-view content, navigation targets), particle
    /// sub-emitter targets, IK targets, poles and pelvises, path follower
    /// paths and patrol routes, the entity
    /// map of a prefab instance and the references held by its override
    /// values. `f` maps an id to its replacement, or to `None` to
    /// drop the reference (the parent is removed, a joint target or script
    /// field becomes [`EntityId::INVALID`], a prefab map entry is removed).
    /// Invalid ids are left untouched.
    pub fn remap_entity_refs(&mut self, f: &mut dyn FnMut(EntityId) -> Option<EntityId>) {
        if let Some(p) = self.parent {
            self.parent = if p.0.is_valid() {
                f(p.0).map(Parent)
            } else {
                None
            };
        }
        if let Some(joint) = &mut self.joint
            && joint.target.is_valid()
        {
            joint.target = f(joint.target).unwrap_or(EntityId::INVALID);
        }
        if let Some(script) = &mut self.script {
            script.remap_entities(f);
        }
        // Joint and node lists are positional (index = glTF joint/node), so
        // a dropped reference becomes invalid instead of being removed.
        let mut remap_list = |ids: &mut Vec<EntityId>| {
            for e in ids.iter_mut().filter(|e| e.is_valid()) {
                *e = f(*e).unwrap_or(EntityId::INVALID);
            }
        };
        if let Some(skin) = &mut self.skin {
            remap_list(&mut skin.joints);
        }
        if let Some(animator) = &mut self.animator {
            remap_list(&mut animator.nodes);
        }
        // UI widgets point at helper elements; a dropped one becomes invalid.
        let mut remap_one = |e: &mut EntityId| {
            if e.is_valid() {
                *e = f(*e).unwrap_or(EntityId::INVALID);
            }
        };
        if let Some(s) = &mut self.ui_slider {
            remap_one(&mut s.fill);
            remap_one(&mut s.handle);
        }
        if let Some(t) = &mut self.ui_toggle {
            remap_one(&mut t.graphic);
        }
        if let Some(t) = &mut self.ui_text_field {
            remap_one(&mut t.text_entity);
        }
        if let Some(s) = &mut self.ui_scroll_view {
            remap_one(&mut s.content);
        }
        if let Some(d) = &mut self.ui_dropdown {
            remap_one(&mut d.label);
        }
        if let Some(e) = &mut self.particle_emitter {
            for sub in &mut e.sub_emitters {
                remap_one(&mut sub.emitter);
            }
        }
        if let Some(ik) = &mut self.two_bone_ik {
            remap_one(&mut ik.target);
            remap_one(&mut ik.pole);
        }
        if let Some(ik) = &mut self.look_at_ik {
            remap_one(&mut ik.target);
        }
        if let Some(ik) = &mut self.foot_ik {
            remap_one(&mut ik.pelvis);
        }
        if let Some(f) = &mut self.path_follower {
            remap_one(&mut f.path);
        }
        if let Some(p) = &mut self.nav_patrol {
            remap_one(&mut p.route);
        }
        if let Some(n) = &mut self.ui_navigation {
            for t in n.targets_mut() {
                remap_one(t);
            }
        }
        if let Some(instance) = &mut self.prefab_instance {
            instance.entities.retain(|_, id| match f(*id) {
                Some(n) => {
                    *id = n;
                    true
                }
                None => false,
            });
            instance.removed_entities.retain(|_, id| match f(*id) {
                Some(n) => {
                    *id = n;
                    true
                }
                None => false,
            });
            instance.remap_override_refs(f);
        }
    }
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
    index: IdMap<Entity>,
    next_id: u64,
    generation: u64,
    /// Parent id -> its children in ascending id order, as the [`Parent`]
    /// components say (including parents that no longer exist). Kept up to
    /// date by every method that changes a parent link, so `children` and
    /// `descendants` cost O(subtree) instead of a scan of every entity
    /// (spawning or destroying many prefab instances was quadratic).
    /// `None` after a change the world cannot follow (a parent edited through
    /// [`World::get_mut`] or [`World::ecs_mut`]): rebuilt on the next query.
    children: Mutex<Option<ChildMap>>,
    /// Every entity handed out for mutation, for the systems that mirror
    /// the world (see [`crate::changes`]). A `Mutex` because
    /// [`World::get_mut`] takes `&self`.
    changes: Mutex<ChangeLog>,
    /// The content edits alone (see [`crate::changes`] and
    /// [`World::content_changes_since`]); an entry is local when the edit
    /// cannot change the entity's descendants.
    contents: Mutex<ChangeLog>,
    /// Where [`World::update_global_transforms`] last read `changes`.
    globals_seen: Option<ChangeCursor>,
    /// Layout and buffers of the full transform pass, kept between frames.
    global_pass: GlobalPass,
    /// Changes whenever a parent link may have changed (see
    /// [`World::note_type_edit`]): while it holds, the full transform pass
    /// trusts its layout's ids and parent links without reading them.
    hierarchy_epoch: AtomicU64,
    /// [`World::edit_epoch`] of [`Animator`].
    animator_epoch: AtomicU64,
}

/// An entity's ECS handle, kept by a system between frames for
/// [`ComponentWriter::get_mut_cached`]. Starts empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandleCache(Entity);

impl Default for HandleCache {
    fn default() -> Self {
        Self(Entity::DANGLING)
    }
}

/// Writes one component type of many entities by id (see [`World::writer`]).
/// Every entity it hands out is logged as edited, like [`World::get_mut`].
pub struct ComponentWriter<'w, T: hecs::Component> {
    view: hecs::View<'w, (&'w Uid, &'w mut T)>,
    index: &'w IdMap<Entity>,
    changes: &'w mut ChangeLog,
    /// The content log, when `T` is a content component (see
    /// [`World::content_changes_since`]), and whether its edits reach the
    /// subtree.
    contents: Option<(&'w mut ChangeLog, bool)>,
    limit: usize,
    /// `T` is a [local component](World::is_local_component).
    local: bool,
}

impl<T: hecs::Component> std::fmt::Debug for ComponentWriter<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComponentWriter")
            .field("component", &std::any::type_name::<T>())
            .finish_non_exhaustive()
    }
}

impl<T: hecs::Component> ComponentWriter<'_, T> {
    /// The entity's component, or `None` if the entity does not exist or
    /// has no `T`.
    pub fn get_mut(&mut self, id: EntityId) -> Option<&mut T> {
        let e = *self.index.get(&id)?;
        self.write(id, e)
    }

    /// [`ComponentWriter::get_mut`] through the entity's ECS handle, which
    /// the caller keeps between frames to skip the id lookup. A handle never
    /// changes while its entity lives; an empty or stale one (the entity was
    /// despawned, or the world cleared) is detected and refreshed.
    pub fn get_mut_cached(&mut self, id: EntityId, handle: &mut HandleCache) -> Option<&mut T> {
        if !matches!(self.view.get_mut(handle.0), Some((uid, _)) if uid.0 == id) {
            handle.0 = *self.index.get(&id)?;
        }
        self.write(id, handle.0)
    }

    fn write(&mut self, id: EntityId, e: Entity) -> Option<&mut T> {
        let (_, component) = self.view.get_mut(e)?;
        self.changes.push(id, self.local, self.limit);
        if let Some((contents, reaching)) = &mut self.contents {
            contents.push(id, !*reaching, self.limit);
        }
        Some(component)
    }
}

/// Parent -> sorted children (see [`World`]'s `children` field).
type ChildMap = IdMap<Vec<EntityId>>;

#[cfg(test)]
thread_local! {
    /// Full scans of the `Parent` components on this thread (tests).
    static CHILD_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Source of [`World::generation`] values.
static GENERATIONS: AtomicU64 = AtomicU64::new(1);

fn next_generation() -> u64 {
    GENERATIONS.fetch_add(1, Ordering::Relaxed)
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("World")
            .field("entities", &self.index.len())
            .field("next_id", &self.next_id)
            .field("generation", &self.generation)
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
            index: IdMap::default(),
            next_id: 1,
            generation: next_generation(),
            children: Mutex::new(Some(ChildMap::default())),
            changes: Mutex::new(ChangeLog::default()),
            contents: Mutex::new(ChangeLog::default()),
            globals_seen: None,
            global_pass: GlobalPass::default(),
            hierarchy_epoch: AtomicU64::new(next_generation()),
            animator_epoch: AtomicU64::new(next_generation()),
        }
    }

    /// A number that changes whenever a component of type `T` may have been
    /// added, edited or removed through the world, for the types the world
    /// keeps one for (currently [`Animator`]; `None` for the others): a
    /// system that mirrors those components compares it with the value it
    /// last saw and skips re-reading them while it holds (the animation
    /// system's per-frame check of thousands of animators' source paths).
    ///
    /// Every `World` method that hands out, inserts or removes a `T` changes
    /// it (including JSON edits, records, [`World::ecs_mut`] and
    /// [`World::clear`]); values are unique across worlds, so one seen in
    /// another world never matches. Like the change log (see
    /// [`crate::changes`]) it cannot see writes made through a query of
    /// [`World::ecs`]. It may change without an edit, never the reverse.
    pub fn edit_epoch<T: 'static>(&self) -> Option<u64> {
        (TypeId::of::<T>() == TypeId::of::<Animator>())
            .then(|| self.animator_epoch.load(Ordering::Relaxed))
    }

    /// Notes that a `T` of some entity may change (see
    /// [`World::edit_epoch`]); parent links also change the hierarchy epoch.
    #[inline]
    fn note_type_edit<T: 'static>(&self) {
        if TypeId::of::<T>() == TypeId::of::<Animator>() {
            self.animator_epoch
                .store(next_generation(), Ordering::Relaxed);
        } else if TypeId::of::<T>() == TypeId::of::<Parent>() {
            self.note_hierarchy_edit();
        }
    }

    /// [`World::note_type_edit`] by component kind.
    fn note_kind_edit(&self, kind: ComponentKind) {
        match kind {
            ComponentKind::Animator => self.note_type_edit::<Animator>(),
            ComponentKind::Parent => self.note_type_edit::<Parent>(),
            _ => {}
        }
    }

    /// Notes that parent links may change.
    fn note_hierarchy_edit(&self) {
        self.hierarchy_epoch
            .store(next_generation(), Ordering::Relaxed);
    }

    /// Notes that anything may change (raw ECS access, clearing).
    fn note_every_edit(&self) {
        self.note_type_edit::<Animator>();
        self.note_hierarchy_edit();
    }

    /// Largest change log before its oldest half is dropped: a few edits
    /// per entity, so readers that look every frame never fall behind.
    fn change_limit(&self) -> usize {
        4 * self.index.len() + 4096
    }

    /// Logs an edit of `id` (see [`crate::changes`]).
    fn note_change(&self, id: EntityId) {
        self.note_edit(id, false);
    }

    /// Logs an edit of `id`, `local` if it touched only a
    /// [local component](World::is_local_component).
    fn note_edit(&self, id: EntityId, local: bool) {
        let limit = self.change_limit();
        self.changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(id, local, limit);
    }

    /// [`World::note_change`] without locking.
    fn note_change_mut(&mut self, id: EntityId) {
        self.note_edit_mut(id, false);
    }

    /// [`World::note_edit`] without locking.
    fn note_edit_mut(&mut self, id: EntityId, local: bool) {
        let limit = self.change_limit();
        self.changes
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(id, local, limit);
    }

    /// Whether `T` is a *local* component: one that nothing below its
    /// entity depends on, so an edit of it cannot change a descendant's
    /// world transform, activation or physics body. Edits of local
    /// components are left out of [`World::moves_since_skipping`], which
    /// the systems that follow an edit into the subtree read (see
    /// [`crate::changes`]). Scripts write these every tick: a vehicle's
    /// controls, velocities, lights, sounds, particle emitters and
    /// animation state.
    pub fn is_local_component<T: 'static>() -> bool {
        Self::is_local_type(TypeId::of::<T>())
    }

    /// [`World::is_local_component`] by type id.
    fn is_local_type(t: TypeId) -> bool {
        [
            TypeId::of::<Vehicle>(),
            TypeId::of::<Velocity>(),
            TypeId::of::<AudioSource>(),
            TypeId::of::<ParticleEmitter>(),
            TypeId::of::<PointLight>(),
            TypeId::of::<SpotLight>(),
            TypeId::of::<DirectionalLight>(),
            TypeId::of::<Animator>(),
            TypeId::of::<MorphWeights>(),
        ]
        .contains(&t)
    }

    /// Whether `T` is a *content* component: one whose edits go to the
    /// content log ([`World::content_changes_since`]). Every component is,
    /// except the transforms ([`Transform`], [`GlobalTransform`],
    /// [`InterpolatedPose`]) and the
    /// [local components](World::is_local_component).
    pub fn is_content_component<T: 'static>() -> bool {
        Self::content_type(TypeId::of::<T>()).is_some()
    }

    /// For a content component (see [`World::is_content_component`]),
    /// whether its edits reach the entity's descendants (parent links and
    /// activation); `None` for the others.
    fn content_type(t: TypeId) -> Option<bool> {
        let pose = [
            TypeId::of::<Transform>(),
            TypeId::of::<GlobalTransform>(),
            TypeId::of::<InterpolatedPose>(),
        ];
        if pose.contains(&t) || Self::is_local_type(t) {
            return None;
        }
        Some(t == TypeId::of::<Parent>() || t == TypeId::of::<Inactive>())
    }

    /// Logs a content edit of `id` (`reaching`: it may change the entity's
    /// descendants), see [`World::content_changes_since`].
    fn note_content(&self, id: EntityId, reaching: bool) {
        let limit = self.change_limit();
        self.contents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(id, !reaching, limit);
    }

    /// [`World::note_content`] without locking.
    fn note_content_mut(&mut self, id: EntityId, reaching: bool) {
        let limit = self.change_limit();
        self.contents
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(id, !reaching, limit);
    }

    /// Logs an edit of the `T` of `id` in the content log if `T` is a
    /// content component.
    #[inline]
    fn note_type_content<T: 'static>(&self, id: EntityId) {
        if let Some(reaching) = Self::content_type(TypeId::of::<T>()) {
            self.note_content(id, reaching);
        }
    }

    /// [`World::note_type_content`] without locking.
    #[inline]
    fn note_type_content_mut<T: 'static>(&mut self, id: EntityId) {
        if let Some(reaching) = Self::content_type(TypeId::of::<T>()) {
            self.note_content_mut(id, reaching);
        }
    }

    /// [`World::note_type_content_mut`] by component kind.
    fn note_kind_content_mut(&mut self, id: EntityId, kind: ComponentKind) {
        if let Some(reaching) = Self::content_type(kind.type_id()) {
            self.note_content_mut(id, reaching);
        }
    }

    /// Makes every cursor of both logs stale (raw ECS access, clearing).
    fn forget_every_change(&mut self) {
        for log in [&mut self.changes, &mut self.contents] {
            log.get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .forget_all();
        }
    }

    /// A cursor at the current end of the content log (see
    /// [`World::content_changes_since`]).
    pub fn content_cursor(&self) -> ContentCursor {
        let mut log = self
            .contents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ContentCursor(ChangeCursor {
            generation: self.generation,
            seq: log.seal(),
        })
    }

    /// The *content* edits since `cursor`: the entities spawned, despawned,
    /// re-parented, or with a [content component](World::is_content_component)
    /// added, edited or removed; and a cursor at the current end of the
    /// content log, to pass next time. `None` when anything may have
    /// changed: the first read (`cursor` is `None`), another or a cleared
    /// world, raw ECS access, a reader that fell too far behind, a parallel
    /// write of a content component to more than half the world, or more
    /// than `max` edits (repeats may count more than once).
    ///
    /// Transforms are not content: a crowd's bones moving every frame turn
    /// every cursor of the main log stale ([`World::changes_since`]) but log
    /// nothing here, so a system that re-reads every transform anyway (the
    /// renderer's draw list) learns from this log which entities changed
    /// anything else. Like the main log it over-reports (an edit that
    /// changes nothing is logged) and cannot see writes made through a
    /// query of [`World::ecs`] unless they are reported with
    /// [`World::mark_changed`] (logged here as reaching the subtree).
    pub fn content_changes_since(
        &self,
        cursor: Option<ContentCursor>,
        max: usize,
    ) -> (Option<ContentChanges>, ContentCursor) {
        let mut log = self
            .contents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = ContentCursor(ChangeCursor {
            generation: self.generation,
            seq: log.seal(),
        });
        let changes = cursor
            .filter(|c| c.0.generation == self.generation)
            .and_then(|c| {
                let edited = log.since(c.0.seq, max)?;
                let reaching = log.since_skipping(c.0.seq, &[], usize::MAX, true)?;
                Some(ContentChanges { edited, reaching })
            });
        (changes, now)
    }

    /// Marks an entity as edited for the systems that follow changes (see
    /// [`World::changes_since`]). Every `World` method that hands out a
    /// component for writing does this already; only code that writes
    /// through a query of [`World::ecs`] needs to call it.
    pub fn mark_changed(&self, id: EntityId) {
        self.note_change(id);
        // Whatever was written: content that may reach the subtree.
        self.note_content(id, true);
    }

    /// A cursor at the current end of the change log: reading
    /// [`World::changes_since`] with it later returns only what changed in
    /// between.
    pub fn change_cursor(&self) -> ChangeCursor {
        let mut log = self
            .changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ChangeCursor {
            generation: self.generation,
            seq: log.seal(),
        }
    }

    /// The entities edited since `cursor` (`None` reads as "never looked":
    /// [`Changes::All`]) and a cursor at the current end of the log, to pass
    /// next time. See [`crate::changes`] for what is tracked.
    pub fn changes_since(&self, cursor: Option<ChangeCursor>) -> (Changes, ChangeCursor) {
        self.changes_since_at_most(cursor, usize::MAX)
    }

    /// [`World::changes_since`] for readers that re-read everything past
    /// `max` edited entities anyway: when more than `max` edits were logged
    /// after `cursor` it returns [`Changes::All`] without collecting them.
    /// Repeated edits of an entity can count more than once, so it may
    /// report `All` for fewer than `max` distinct entities, never the
    /// reverse.
    pub fn changes_since_at_most(
        &self,
        cursor: Option<ChangeCursor>,
        max: usize,
    ) -> (Changes, ChangeCursor) {
        let mut log = self
            .changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = ChangeCursor {
            generation: self.generation,
            seq: log.seal(),
        };
        let changes = cursor
            .filter(|c| c.generation == self.generation)
            .and_then(|c| log.since(c.seq, max))
            .map_or(Changes::All, Changes::Entities);
        (changes, now)
    }

    /// [`World::changes_since_at_most`] for readers of the cached
    /// [`GlobalTransform`]s (rendering): the cursor it returns does not pass
    /// the last [`World::update_global_transforms`], so an edit whose world
    /// transforms were not recomputed yet is reported again by the next
    /// read, by which time they are. Reading from that cursor reports such
    /// edits more than once, never too late. The cursor is `None` while the
    /// world transforms were never updated from the log; every read is
    /// then [`Changes::All`].
    pub fn changes_since_for_globals(
        &self,
        cursor: Option<ChangeCursor>,
        max: usize,
    ) -> (Changes, Option<ChangeCursor>) {
        let (changes, _) = self.changes_since_at_most(cursor, max);
        let seen = self
            .globals_seen
            .filter(|c| c.generation == self.generation);
        (changes, seen)
    }

    /// [`World::changes_since_at_most`] leaving out the edits logged inside
    /// the spans of `skip` (each from one [`World::change_cursor`] to a later
    /// one, ascending and not overlapping): a system skips its own writes
    /// this way, while every edit made by anything else in between is still
    /// reported. `max` counts only the edits read. Spans of another world
    /// generation are ignored (the read is [`Changes::All`] then anyway).
    pub fn changes_since_skipping(
        &self,
        cursor: Option<ChangeCursor>,
        skip: &[(ChangeCursor, ChangeCursor)],
        max: usize,
    ) -> (Changes, ChangeCursor) {
        self.read_changes(cursor, skip, max, false)
    }

    /// [`World::changes_since_skipping`] without the edits of
    /// [local components](World::is_local_component) only: the entities
    /// whose edit may move, (de)activate or re-attach their descendants.
    /// The systems that follow an edit into the subtree read these, and the
    /// other edits (from the same cursor) for the entity itself. `max`
    /// counts local edits too.
    pub fn moves_since_skipping(
        &self,
        cursor: Option<ChangeCursor>,
        skip: &[(ChangeCursor, ChangeCursor)],
        max: usize,
    ) -> (Changes, ChangeCursor) {
        self.read_changes(cursor, skip, max, true)
    }

    fn read_changes(
        &self,
        cursor: Option<ChangeCursor>,
        skip: &[(ChangeCursor, ChangeCursor)],
        max: usize,
        moves_only: bool,
    ) -> (Changes, ChangeCursor) {
        let mut log = self
            .changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = ChangeCursor {
            generation: self.generation,
            seq: log.seal(),
        };
        let spans: Vec<(u64, u64)> = skip
            .iter()
            .filter(|(a, b)| a.generation == self.generation && b.generation == self.generation)
            .map(|(a, b)| (a.seq, b.seq))
            .collect();
        let changes = cursor
            .filter(|c| c.generation == self.generation)
            .and_then(|c| log.since_skipping(c.seq, &spans, max, moves_only))
            .map_or(Changes::All, Changes::Entities);
        (changes, now)
    }

    /// `ids` (ascending) together with all their descendants, ascending and
    /// without duplicates: everything whose world transform, activation or
    /// owning body may follow an edit of `ids`. Ids that no longer exist are
    /// kept. Costs O(depth) per id plus the size of the result.
    pub fn with_subtrees(&self, ids: &[EntityId]) -> Vec<EntityId> {
        let roots = self.change_roots(ids);
        let mut reached: Vec<EntityId> = Vec::new();
        self.with_children(|map| {
            // The roots' subtrees are disjoint, so one shared walk visits
            // each entity once and needs no "seen" set (this runs every
            // fixed step); only a parent cycle (raw ECS edits) can exceed
            // the entity count, and then the cycle-safe walk takes over.
            let mut budget = self.index.len();
            let mut stack = Vec::new();
            for (i, &root) in roots.iter().enumerate() {
                let Some(kids) = map.get(&root) else {
                    continue;
                };
                stack.extend_from_slice(kids);
                while let Some(c) = stack.pop() {
                    if budget == 0 {
                        stack.clear();
                        for &r in &roots[i..] {
                            reached.extend(Self::descendants_in(map, r));
                        }
                        return;
                    }
                    budget -= 1;
                    reached.push(c);
                    if let Some(kids) = map.get(&c) {
                        stack.extend_from_slice(kids);
                    }
                }
            }
        });
        reached.sort_unstable();
        reached.dedup();
        // Every id below a root was reached; one that was not sits in a
        // parent cycle (all its members have an ancestor in `ids`).
        let cyclic: Vec<EntityId> = ids
            .iter()
            .copied()
            .filter(|id| roots.binary_search(id).is_err() && reached.binary_search(id).is_err())
            .collect();
        if !cyclic.is_empty() {
            self.with_children(|map| {
                for id in cyclic {
                    reached.extend(Self::descendants_in(map, id));
                }
            });
        }
        reached.extend_from_slice(ids);
        reached.sort_unstable();
        reached.dedup();
        reached
    }

    /// The ids of `ids` (ascending) that have no ancestor in `ids`: the tops
    /// of the edited subtrees.
    fn change_roots(&self, ids: &[EntityId]) -> Vec<EntityId> {
        let limit = self.index.len();
        ids.iter()
            .copied()
            .filter(|&id| {
                let mut cursor = self.parent(id);
                let mut depth = 0;
                while let Some(p) = cursor {
                    if ids.binary_search(&p).is_ok() {
                        return false;
                    }
                    depth += 1;
                    if depth > limit {
                        // A parent cycle (only possible through raw ECS
                        // edits): its members count as roots.
                        break;
                    }
                    cursor = self.parent(p);
                }
                true
            })
            .collect()
    }

    /// The raw `Parent` component (live or not).
    fn raw_parent(&self, id: EntityId) -> Option<EntityId> {
        self.get::<Parent>(id).map(|p| p.0)
    }

    /// Records that `child`'s parent link changed from `old` to `new`.
    fn note_parent(&mut self, child: EntityId, old: Option<EntityId>, new: Option<EntityId>) {
        if old == new {
            return;
        }
        self.note_hierarchy_edit();
        self.note_content_mut(child, true);
        let Some(map) = self
            .children
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        else {
            return;
        };
        if let Some(o) = old
            && let Some(list) = map.get_mut(&o)
        {
            if let Ok(i) = list.binary_search(&child) {
                list.remove(i);
            }
            if list.is_empty() {
                map.remove(&o);
            }
        }
        if let Some(n) = new {
            let list = map.entry(n).or_default();
            if let Err(i) = list.binary_search(&child) {
                list.insert(i, child);
            }
        }
    }

    /// Forgets the children index; the next query rebuilds it.
    fn invalidate_children(&self) {
        self.note_hierarchy_edit();
        *self
            .children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Runs `f` on the children index, rebuilding it first if needed.
    fn with_children<R>(&self, f: impl FnOnce(&ChildMap) -> R) -> R {
        let mut guard = self
            .children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let map = guard.get_or_insert_with(|| self.scan_children());
        f(map)
    }

    /// Builds the children index from the `Parent` components.
    fn scan_children(&self) -> ChildMap {
        #[cfg(test)]
        CHILD_SCANS.with(|c| c.set(c.get() + 1));
        let mut map = ChildMap::default();
        for (u, p) in self.ecs.query::<(&Uid, &Parent)>().iter() {
            map.entry(p.0).or_default().push(u.0);
        }
        for v in map.values_mut() {
            v.sort_unstable();
        }
        map
    }

    /// A process-unique number identifying this world's *contents epoch*:
    /// every new world gets a fresh value and [`World::clear`] assigns a new
    /// one. Caches keyed by "the scene being shown" (the renderer's asset
    /// cache) use it to notice that a different scene is now displayed.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Makes sure ids up to and including `id` are never allocated by
    /// [`World::spawn`] (used before materializing documents whose entity
    /// maps already claim those ids). Ids above [`EntityId::MAX`] are
    /// ignored.
    pub fn reserve_ids_through(&mut self, id: EntityId) {
        if id <= EntityId::MAX {
            self.next_id = self.next_id.max(id.0 + 1);
        }
    }

    /// Spawns an entity with a default [`Transform`].
    pub fn spawn(&mut self) -> EntityId {
        let id = EntityId(self.next_id);
        self.next_id += 1;
        let e = self.ecs.spawn((Uid(id), Transform::default()));
        self.index.insert(id, e);
        self.note_change_mut(id);
        self.note_content_mut(id, false);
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
        self.note_change_mut(id);
        self.note_content_mut(id, false);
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
        for &r in &removed {
            self.note_change_mut(r);
            self.note_content_mut(r, false);
            let old = self.raw_parent(r);
            self.note_parent(r, old, None);
            if let Some(e) = self.index.remove(&r) {
                let _ = self.ecs.despawn(e);
            }
        }
        Ok(removed)
    }

    /// Despawns a single entity without touching its children (they become
    /// roots until re-parented). Used by undo/redo to restore exact states.
    pub fn despawn_one(&mut self, id: EntityId) -> Result<(), WorldError> {
        let old = self.raw_parent(id);
        if !self.contains(id) {
            return Err(WorldError::NoSuchEntity(id));
        }
        // The children become roots: their world transforms (and activation)
        // change.
        for child in self.children(id) {
            self.note_change_mut(child);
            self.note_content_mut(child, true);
        }
        self.note_change_mut(id);
        self.note_content_mut(id, false);
        let e = self.index.remove(&id).ok_or(WorldError::NoSuchEntity(id))?;
        self.note_parent(id, old, None);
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
        *self
            .children
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ChildMap::default());
        self.forget_every_change();
        // Also releases the pass's buffers, sized for the old scene.
        self.global_pass = GlobalPass::default();
        self.generation = next_generation();
        self.note_every_edit();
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

    /// Read access to the underlying ECS for queries. hecs also hands out
    /// components for writing through it: such writes must be reported with
    /// [`World::mark_changed`], and parent links and animators must not be
    /// written this way at all (the children index, the transform pass and
    /// [`World::edit_epoch`] would not see them); use [`World::get_mut`].
    pub fn ecs(&self) -> &hecs::World {
        &self.ecs
    }

    /// Write access to the underlying ECS for queries. Do not spawn or
    /// despawn through this handle; use [`World::spawn`] / [`World::despawn`].
    /// (The children index is rebuilt on its next use, since parent links
    /// may change through this handle, and every change reader re-reads
    /// everything: see [`crate::changes`].)
    pub fn ecs_mut(&mut self) -> &mut hecs::World {
        self.invalidate_children();
        self.note_every_edit();
        self.global_pass.invalidate();
        self.forget_every_change();
        &mut self.ecs
    }

    /// Inserts or replaces a component.
    pub fn insert<T: hecs::Component>(
        &mut self,
        id: EntityId,
        component: T,
    ) -> Result<(), WorldError> {
        let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
        self.note_edit_mut(id, Self::is_local_component::<T>());
        self.note_type_edit::<T>();
        self.note_type_content_mut::<T>(id);
        if TypeId::of::<T>() == TypeId::of::<Parent>() {
            let new = (&component as &dyn Any)
                .downcast_ref::<Parent>()
                .map(|p| p.0);
            let old = self.raw_parent(id);
            self.note_parent(id, old, new);
        }
        self.ecs
            .insert_one(e, component)
            .map_err(|_| WorldError::NoSuchEntity(id))
    }

    /// Removes a component, returning it.
    pub fn remove<T: hecs::Component>(&mut self, id: EntityId) -> Option<T> {
        let e = self.handle(id)?;
        self.note_edit_mut(id, Self::is_local_component::<T>());
        self.note_type_edit::<T>();
        self.note_type_content_mut::<T>(id);
        if TypeId::of::<T>() == TypeId::of::<Parent>() {
            let old = self.raw_parent(id);
            self.note_parent(id, old, None);
        }
        self.ecs.remove_one::<T>(e).ok()
    }

    /// Borrows a component immutably.
    pub fn get<T: hecs::Component>(&self, id: EntityId) -> Option<hecs::Ref<'_, T>> {
        let e = self.handle(id)?;
        self.ecs.get::<&T>(e).ok()
    }

    /// Borrows a component mutably (and logs the entity as edited, see
    /// [`World::changes_since`]).
    pub fn get_mut<T: hecs::Component>(&self, id: EntityId) -> Option<hecs::RefMut<'_, T>> {
        let e = self.handle(id)?;
        if TypeId::of::<T>() == TypeId::of::<Parent>() {
            self.invalidate_children();
        }
        let component = self.ecs.get::<&mut T>(e).ok()?;
        self.note_edit(id, Self::is_local_component::<T>());
        self.note_type_edit::<T>();
        self.note_type_content::<T>(id);
        Some(component)
    }

    /// [`World::get_mut`] for a component its caller knows to be *local*
    /// (nothing below the entity depends on it, see
    /// [`World::is_local_component`]) although the world cannot name its
    /// type: a system's own per-entity state, such as a particle
    /// emitter's live particles. The edit is logged as local (and not as
    /// content, see [`World::content_changes_since`]).
    pub fn get_mut_local<T: hecs::Component>(&self, id: EntityId) -> Option<hecs::RefMut<'_, T>> {
        if TypeId::of::<T>() == TypeId::of::<Parent>() {
            return self.get_mut(id);
        }
        let e = self.handle(id)?;
        let component = self.ecs.get::<&mut T>(e).ok()?;
        self.note_edit(id, true);
        self.note_type_edit::<T>();
        Some(component)
    }

    /// [`World::insert`] of a *local* component (see
    /// [`World::get_mut_local`]).
    pub fn insert_local<T: hecs::Component>(
        &mut self,
        id: EntityId,
        component: T,
    ) -> Result<(), WorldError> {
        if TypeId::of::<T>() == TypeId::of::<Parent>() {
            return self.insert(id, component);
        }
        let e = self.handle(id).ok_or(WorldError::NoSuchEntity(id))?;
        self.note_edit_mut(id, true);
        self.note_type_edit::<T>();
        self.ecs
            .insert_one(e, component)
            .map_err(|_| WorldError::NoSuchEntity(id))
    }

    /// [`World::get_mut`] for callers that hold the world exclusively: a plain
    /// `&mut` without the runtime borrow flag or the change log's lock, so
    /// systems writing thousands of components a frame (animation poses)
    /// pay one id lookup each. The entity is logged as edited all the same.
    pub fn component_mut<T: hecs::Component>(&mut self, id: EntityId) -> Option<&mut T> {
        let e = self.handle(id)?;
        if TypeId::of::<T>() == TypeId::of::<Parent>() {
            *self
                .children
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        self.note_type_edit::<T>();
        self.note_type_content_mut::<T>(id);
        let limit = self.change_limit();
        let component = self.ecs.query_one_mut::<&mut T>(e).ok()?;
        self.changes
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(id, Self::is_local_component::<T>(), limit);
        Some(component)
    }

    /// A [`ComponentWriter`] for components of type `T`: for systems that
    /// write the same component of thousands of entities a frame (animation
    /// poses), so each write skips the per-call ECS lookup setup of
    /// [`World::component_mut`] (one allocation per writer).
    pub fn writer<T: hecs::Component>(&mut self) -> ComponentWriter<'_, T> {
        if TypeId::of::<T>() == TypeId::of::<Parent>() {
            *self
                .children
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        self.note_type_edit::<T>();
        let limit = self.change_limit();
        let contents = Self::content_type(TypeId::of::<T>()).map(|reaching| {
            (
                self.contents
                    .get_mut()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                reaching,
            )
        });
        ComponentWriter {
            view: self.ecs.view_mut::<(&Uid, &mut T)>(),
            index: &self.index,
            changes: self
                .changes
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            contents,
            limit,
            local: Self::is_local_component::<T>(),
        }
    }

    /// Calls `write(slot, component)` for the `T` of every entity in `ids`
    /// (`slot` is its position in `ids`), on rayon's thread pool, and logs
    /// each target as edited. For systems that write thousands of known
    /// entities a frame (animation crowds); see [`crate::par_write`].
    ///
    /// `targets` keeps the ECS handles of `ids` between calls, rebuilt when
    /// the list changes. Ids without an entity are skipped. A list of more
    /// than half the world's entities is logged as a change of everything
    /// (every change cursor turns stale) instead of entity by entity. Returns `false`
    /// (after writing the others) if a target has no `T` or was despawned
    /// since the list was bound (it is skipped from the next call), and without writing anything if an
    /// entity appears twice in `ids`: the caller then writes them its
    /// sequential way.
    pub fn par_write<T, F>(
        &mut self,
        targets: &mut WriteTargets,
        ids: &[EntityId],
        write: F,
    ) -> bool
    where
        T: hecs::Component,
        F: Fn(usize, &mut T) + Sync,
    {
        use rayon::prelude::*;
        /// Entities per parallel work item.
        const BATCH: u32 = 1024;
        if !targets.matches(ids) || targets.revived(&self.index) {
            targets.bind(ids, &self.index);
        }

        if targets.duplicated {
            return false;
        }
        if TypeId::of::<T>() == TypeId::of::<Parent>() {
            self.invalidate_children();
        }
        self.note_type_edit::<T>();
        let table = &*targets;
        let visit = |(e, uid, component): (Entity, &Uid, &mut T)| -> usize {
            table.slot(e, uid.0).map_or(0, |slot| {
                write(slot, component);
                1
            })
        };
        let batches: Vec<_> = self
            .ecs
            .query_mut::<(Entity, &Uid, &mut T)>()
            .into_iter_batched(BATCH)
            .collect();
        let written: usize = batches
            .into_par_iter()
            .map(|batch| batch.map(visit).sum::<usize>())
            .sum();
        let limit = self.change_limit();
        let log = self
            .changes
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let most = ids.len() > self.index.len() / 2;
        if most {
            // Most of the world moved (a crowd's bones): every reader re-reads
            // everything past far fewer edits anyway, so the log just turns
            // every cursor stale instead of taking 100,000 ids a frame.
            log.forget_all();
        } else {
            log.push_all(ids, false, limit);
        }
        if let Some(reaching) = Self::content_type(TypeId::of::<T>()) {
            let contents = self
                .contents
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if most {
                contents.forget_all();
            } else {
                contents.push_all(ids, !reaching, limit);
            }
        }
        // Ids without an entity are skipped, as by the sequential writers.
        let complete = written + targets.dead.len() == ids.len();
        targets.stale = !complete;
        complete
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
                self.note_change_mut(child);
                let old = self.raw_parent(child);
                self.note_parent(child, old, None);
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
                let old = self.raw_parent(child);
                self.note_parent(child, old, Some(p));
                self.note_change_mut(child);
                self.ecs
                    .insert_one(e, Parent(p))
                    .map_err(|_| WorldError::NoSuchEntity(child))
            }
        }
    }

    /// The entity's current world transform as an affine matrix; see
    /// [`World::compute_global_transform`] (O(depth), always up to date,
    /// unlike [`World::global_transform`] which returns the value of the last
    /// [`World::update_global_transforms`]).
    pub fn world_affine(&self, id: EntityId) -> Affine3A {
        self.compute_global_transform(id).0
    }

    /// Sets the parent while preserving the entity's current world transform.
    pub fn set_parent_keep_world(
        &mut self,
        child: EntityId,
        parent: Option<EntityId>,
    ) -> Result<(), WorldError> {
        let child_world = self.world_affine(child);
        self.set_parent(child, parent)?;
        let parent_world = parent
            .map(|p| self.world_affine(p))
            .unwrap_or(Affine3A::IDENTITY);
        if parent_world.matrix3.determinant().abs() < 1e-12 {
            // A degenerate (zero-scale) parent has no inverse: keep the
            // local transform as-is rather than producing NaNs.
            return Ok(());
        }
        let local = parent_world.inverse() * child_world;
        self.insert(child, Transform::from_affine(&local))?;
        // Refresh the child's cached world transform without rebuilding
        // the whole world (descendants catch up on the next update).
        let e = self.handle(child).ok_or(WorldError::NoSuchEntity(child))?;
        let _ = self.ecs.insert_one(e, GlobalTransform(child_world));
        Ok(())
    }

    /// Direct children in ascending id order.
    pub fn children(&self, id: EntityId) -> Vec<EntityId> {
        self.with_children(|map| map.get(&id).cloned().unwrap_or_default())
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
        self.with_children(|map| Self::descendants_in(map, id))
    }

    fn descendants_in(map: &ChildMap, id: EntityId) -> Vec<EntityId> {
        let mut out = Vec::new();
        let Some(kids) = map.get(&id) else {
            return out;
        };
        let mut stack: Vec<EntityId> = kids.clone();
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

    /// The last computed world transform (identity if never computed).
    pub fn global_transform(&self, id: EntityId) -> GlobalTransform {
        self.get::<GlobalTransform>(id)
            .map(|g| *g)
            .unwrap_or_default()
    }

    /// Alias of [`World::compute_global_transform`]: the world transform
    /// from the *current* local transforms (O(depth)), leaving the cached
    /// [`GlobalTransform`]s untouched.
    pub fn live_global_transform(&self, id: EntityId) -> GlobalTransform {
        self.compute_global_transform(id)
    }

    /// Recomputes and stores the [`GlobalTransform`] of a single entity
    /// (see [`World::compute_global_transform`]) and returns it.
    pub fn refresh_global_transform(&mut self, id: EntityId) -> GlobalTransform {
        let g = self.compute_global_transform(id);
        if let Some(e) = self.index.get(&id) {
            let _ = self.ecs.insert_one(*e, g);
        }
        g
    }

    /// Recomputes [`GlobalTransform`] for `root` and its descendants only,
    /// in O(subtree + depth of `root`) instead of the whole world: what a
    /// freshly spawned prefab instance or model needs, so spawning many of
    /// them stays linear (rather than recomputing every entity per spawn).
    /// Entities outside the subtree keep their cached values.
    pub fn update_subtree_transforms(&mut self, root: EntityId) {
        self.update_subtrees(&[root], false);
    }

    /// [`World::update_subtree_transforms`] for several roots at once, none
    /// below another: one pass over the children index lists every subtree
    /// breadth first (parents before children), then each entity's world
    /// transform is its parent's times its local one, written in place.
    ///
    /// With `parents_current`, the cached [`GlobalTransform`] of each
    /// root's parent is known to be up to date (nothing above the roots was
    /// edited since the last update) and is used instead of walking the
    /// root's ancestor chain.
    fn update_subtrees(&mut self, roots: &[EntityId], parents_current: bool) {
        // (entity, index of its parent in `order`; `NO_PARENT` for a root).
        const NO_PARENT: u32 = u32::MAX;
        let limit = self.index.len();
        let mut order: Vec<(EntityId, u32)> = Vec::new();
        self.with_children(|map| {
            for &root in roots {
                if !self.index.contains_key(&root) {
                    continue;
                }
                let start = order.len();
                order.push((root, NO_PARENT));
                let mut i = start;
                while i < order.len() {
                    let (id, _) = order[i];
                    if let Some(kids) = map.get(&id) {
                        for &k in kids {
                            // Every entity has one parent, so only the root
                            // can come round again (a corrupt parent cycle
                            // through it); the cap bounds anything else.
                            if k != root && order.len() - start <= limit {
                                order.push((k, i as u32));
                            }
                        }
                    }
                    i += 1;
                }
            }
        });
        // The roots' world transforms first: reading the hierarchy needs the
        // whole world, the pass below borrows the ECS.
        let tops: Vec<Affine3A> = order
            .iter()
            .filter(|(_, parent)| *parent == NO_PARENT)
            .map(|&(id, _)| match self.parent(id) {
                Some(p) if parents_current => {
                    let local = self
                        .get::<Transform>(id)
                        .map_or(Affine3A::IDENTITY, |t| t.to_affine());
                    self.global_transform(p).0 * local
                }
                _ => self.compute_global_transform(id).0,
            })
            .collect();
        let mut tops = tops.into_iter();
        let mut globals: Vec<Affine3A> = Vec::with_capacity(order.len());
        let mut missing: Vec<(Entity, Affine3A)> = Vec::new();
        {
            // One prepared view: each entity costs one lookup that reads
            // its local transform and writes its world transform.
            let mut view = self
                .ecs
                .view_mut::<(Option<&Transform>, Option<&mut GlobalTransform>)>();
            for &(id, parent) in &order {
                let top = if parent == NO_PARENT {
                    tops.next()
                } else {
                    None
                };
                let entity = self.index.get(&id).copied();
                let item = entity.and_then(|e| view.get_mut(e));
                let Some((local, stored)) = item else {
                    // A child listed under a parent that is gone (cannot
                    // happen through `World`'s own methods): no transform.
                    globals.push(top.unwrap_or(Affine3A::IDENTITY));
                    continue;
                };
                let global = top.unwrap_or_else(|| {
                    let local = local.map_or(Affine3A::IDENTITY, |t| t.to_affine());
                    globals[parent as usize] * local
                });
                globals.push(global);
                match (stored, entity) {
                    (Some(g), _) => g.0 = global,
                    (None, Some(e)) => missing.push((e, global)),
                    (None, None) => {}
                }
            }
        }
        for (e, global) in missing {
            let _ = self.ecs.insert_one(e, GlobalTransform(global));
        }
    }

    /// Brings every [`GlobalTransform`] up to date with the hierarchy.
    /// Entities trapped in a parent cycle (only possible through direct ECS
    /// edits), and their descendants, are treated as roots.
    ///
    /// This runs several times per frame (every fixed step and after the
    /// scripts), so only the subtrees of the entities edited since the last
    /// call are recomputed (see [`World::moves_since_skipping`]; edits of
    /// [local components](World::is_local_component) move nothing): a frame in which
    /// nothing moved costs nothing however large the world is. When much of
    /// the world changed (or the change log cannot tell), every entity is
    /// recomputed in one pass.
    pub fn update_global_transforms(&mut self) {
        // Past a quarter of the world, one flat pass beats walking subtrees.
        // Only moves: a local edit (a car's controls) changes no transform.
        let (changes, now) =
            self.moves_since_skipping(self.globals_seen, &[], self.index.len() / 4);
        self.globals_seen = Some(now);
        let ids = match changes {
            Changes::All => return self.update_all_global_transforms(),
            Changes::Entities(ids) => ids,
        };
        let roots = self.change_roots(&ids);
        // Nothing above a change root was edited since the last update, so
        // its parent's cached world transform is current.
        self.update_subtrees(&roots, true);
    }

    /// Recomputes [`GlobalTransform`] for every entity from the hierarchy in
    /// one flat pass that keeps its layout between frames (see the
    /// `global_pass` module); only entities that have no
    /// [`GlobalTransform`] yet get one inserted.
    fn update_all_global_transforms(&mut self) {
        let epoch = self.hierarchy_epoch.load(Ordering::Relaxed);
        self.global_pass.run(&mut self.ecs, &self.index, epoch);
    }

    /// Computes one entity's world transform from its ancestor chain without
    /// touching any other entity (O(depth) instead of O(entities)). Gives the
    /// same result [`World::update_global_transforms`] would store, so script
    /// getters such as `world_position` can stay exact without updating the
    /// whole world on every call. Returns identity for unknown entities.
    pub fn compute_global_transform(&self, id: EntityId) -> GlobalTransform {
        let local = |id: EntityId| -> Affine3A {
            self.get::<Transform>(id)
                .map(|t| t.to_affine())
                .unwrap_or(Affine3A::IDENTITY)
        };
        if !self.contains(id) {
            return GlobalTransform::default();
        }
        let mut chain = vec![id];
        let mut cursor = self.parent(id);
        while let Some(p) = cursor {
            if chain.len() > self.index.len() {
                // A cycle above this entity: treated as a root, matching
                // `update_global_transforms`.
                return GlobalTransform(local(id));
            }
            chain.push(p);
            cursor = self.parent(p);
        }
        let mut m = Affine3A::IDENTITY;
        for &c in chain.iter().rev() {
            m *= local(c);
        }
        GlobalTransform(m)
    }

    /// Duplicates an entity and its descendants. Returns the new root id.
    /// The copy is parented to the original's parent; references to
    /// entities outside the subtree are kept ([`OutsideRefs::Keep`]).
    pub fn duplicate(&mut self, id: EntityId) -> Result<EntityId, WorldError> {
        let mut records = vec![self.record(id)?];
        for d in self.descendants(id) {
            records.push(self.record(d)?);
        }
        let ids = self.instantiate_records(&records, OutsideRefs::Keep)?;
        Ok(ids[0])
    }

    /// Spawns copies of `records` with fresh ids. Every entity reference
    /// (see [`EntityRecord::remap_entity_refs`]) that points inside the set
    /// is remapped to the corresponding copy. References to entities outside
    /// the set are kept or cleared according to `outside`; a kept parent
    /// link to an entity that does not exist in this world is dropped, and
    /// prefab instance entity maps never keep outside entries (two instances
    /// must not claim the same entity). Returns the new ids in the same
    /// order as `records`.
    pub fn instantiate_records(
        &mut self,
        records: &[EntityRecord],
        outside: OutsideRefs,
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
            let instance = r.prefab_instance.take();
            r.remap_entity_refs(&mut |old| match remap.get(&old) {
                Some(n) => Some(*n),
                None if outside == OutsideRefs::Keep => Some(old),
                None => None,
            });
            if let Some(p) = r.parent
                && !remap.contains_key(&p.0)
                && !self.contains(p.0)
            {
                r.parent = None;
            }
            if let Some(mut instance) = instance {
                instance.remap_override_refs(&mut |old| match remap.get(&old) {
                    Some(n) => Some(*n),
                    None if outside == OutsideRefs::Keep => Some(old),
                    None => None,
                });
                instance.entities.retain(|_, e| match remap.get(e) {
                    Some(n) => {
                        *e = *n;
                        true
                    }
                    None => false,
                });
                // Deleted members have no record to copy: a restored one
                // gets a fresh id in the copy.
                instance.removed_entities.clear();
                r.prefab_instance = Some(instance);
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
    fn global_transforms_match_per_entity_computation() {
        // A deep and wide hierarchy with rotations and non-uniform scales,
        // created in an order where children often precede their parents.
        let mut w = World::new();
        let mut ids = Vec::new();
        for k in 0..60 {
            let id = w.spawn();
            let f = k as f32;
            w.insert(
                id,
                Transform {
                    translation: Vec3::new(f * 0.5, (f * 0.3).sin(), -f),
                    rotation: Quat::from_euler(glam::EulerRot::YXZ, f * 0.2, f * 0.1, f * 0.05),
                    scale: Vec3::new(1.0 + f * 0.01, 0.9, 1.1),
                },
            )
            .unwrap();
            ids.push(id);
        }
        for k in 0..60usize {
            if k % 7 != 0 {
                // parent with a higher id for odd k, a lower one otherwise
                let p = if k % 2 == 1 { (k * 3 + 5) % 60 } else { k / 2 };
                if p != k {
                    let _ = w.set_parent(ids[k], Some(ids[p]));
                }
            }
        }
        w.update_global_transforms();
        for &id in &ids {
            let stored = w.global_transform(id).0;
            let computed = w.compute_global_transform(id).0;
            assert!(
                stored.abs_diff_eq(computed, 1e-4),
                "{id}: {stored:?} vs {computed:?}"
            );
        }
        // Editing a parent moves its children on the next update.
        let child = ids[1];
        let parent = w.parent(child).unwrap();
        let before = w.global_transform(child).translation();
        w.get_mut::<Transform>(parent).unwrap().translation += Vec3::new(0.0, 10.0, 0.0);
        w.update_global_transforms();
        let after = w.global_transform(child).translation();
        assert!(after.y > before.y + 1.0, "{before} -> {after}");
        assert_eq!(
            w.compute_global_transform(EntityId(9999)),
            GlobalTransform::default()
        );
    }

    #[test]
    fn global_transforms_of_cycles_dead_parents_and_new_entities() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        let below = w.spawn();
        w.insert(a, Transform::from_translation(Vec3::X)).unwrap();
        w.insert(b, Transform::from_translation(Vec3::Y)).unwrap();
        w.insert(below, Transform::from_translation(Vec3::Z))
            .unwrap();
        w.insert(a, Parent(b)).unwrap();
        w.insert(b, Parent(a)).unwrap();
        w.insert(below, Parent(a)).unwrap();
        // A parent link to an entity that no longer exists.
        let orphan = w.spawn();
        let gone = w.spawn();
        w.insert(orphan, Transform::from_translation(Vec3::splat(2.0)))
            .unwrap();
        w.insert(orphan, Parent(gone)).unwrap();
        w.despawn_one(gone).unwrap();
        w.update_global_transforms();
        // Cycle members and their descendants are treated as roots.
        for (id, local) in [(a, Vec3::X), (b, Vec3::Y), (below, Vec3::Z)] {
            assert_eq!(w.global_transform(id).translation(), local);
            assert_eq!(w.compute_global_transform(id).translation(), local);
        }
        assert_eq!(w.global_transform(orphan).translation(), Vec3::splat(2.0));
        // Entities spawned later get a GlobalTransform on the next update.
        let fresh = w.spawn();
        w.insert(fresh, Transform::from_translation(Vec3::new(4.0, 5.0, 6.0)))
            .unwrap();
        w.set_parent(fresh, Some(orphan)).unwrap();
        assert!(!w.has::<GlobalTransform>(fresh));
        w.update_global_transforms();
        assert_eq!(
            w.global_transform(fresh).translation(),
            Vec3::new(6.0, 7.0, 8.0)
        );
    }

    /// Moves every entity a little, so the next update takes the full pass.
    fn nudge_all(w: &mut World, by: f32) {
        for id in w.entities() {
            if let Some(mut t) = w.get_mut::<Transform>(id) {
                t.translation.x += by;
                t.rotation *= Quat::from_rotation_y(by);
            }
        }
    }

    fn assert_globals_exact(w: &World) {
        for id in w.entities() {
            assert_eq!(
                w.global_transform(id),
                w.compute_global_transform(id),
                "entity {id}"
            );
        }
    }

    #[test]
    fn the_full_pass_keeps_its_layout_while_the_hierarchy_holds() {
        let mut w = World::new();
        // Chains spawned children first, so slots are not in parent order.
        let mut roots = Vec::new();
        for c in 0..4 {
            let ids: Vec<EntityId> = (0..6).map(|_| w.spawn()).collect();
            for (i, id) in ids.iter().enumerate() {
                w.insert(
                    *id,
                    Transform::from_translation(Vec3::new(c as f32, i as f32, 0.5))
                        .with_rotation(Quat::from_rotation_z(0.1 * i as f32)),
                )
                .unwrap();
                if i + 1 < ids.len() {
                    w.set_parent(*id, Some(ids[i + 1])).unwrap();
                }
            }
            roots.push(ids[5]);
        }
        w.update_global_transforms();
        assert_eq!(w.global_pass.layouts, 1);
        assert_globals_exact(&w);
        // Frames that only move things reuse the layout.
        for frame in 1..4 {
            nudge_all(&mut w, 0.25 * frame as f32);
            w.update_global_transforms();
            assert_globals_exact(&w);
        }
        assert_eq!(w.global_pass.layouts, 1, "moving keeps the layout");

        // So does moving entities to other archetypes.
        w.insert(roots[2], Name("moved".into())).unwrap();
        w.remove::<Transform>(roots[0]).unwrap();
        nudge_all(&mut w, 0.1);
        w.update_global_transforms();
        assert_eq!(w.global_pass.layouts, 1, "archetype moves keep the layout");
        assert_globals_exact(&w);
        // Re-parenting, spawning and despawning rebuild it.
        let edits: [&dyn Fn(&mut World); 3] = [
            &|w| w.set_parent(roots[1], Some(roots[0])).unwrap(),
            &|w| {
                let e = w.spawn();
                w.insert(e, Transform::from_translation(Vec3::Y)).unwrap();
                w.set_parent(e, Some(roots[2])).unwrap();
            },
            &|w| {
                w.despawn(roots[3]).unwrap();
            },
        ];
        for (i, edit) in edits.iter().enumerate() {
            edit(&mut w);
            nudge_all(&mut w, 0.1);
            w.update_global_transforms();
            assert_eq!(w.global_pass.layouts, 2 + i, "edit {i}");
            assert_globals_exact(&w);
        }
        // Raw ECS access forgets the layout as well.
        let _ = w.ecs_mut();
        w.update_global_transforms();
        assert_eq!(w.global_pass.layouts, 5);
        assert_globals_exact(&w);
    }

    /// A forest of `trees` trees of `depth` levels (two children per node
    /// down to `depth`), spawned leaves first, with a parent cycle on the side.
    fn forest(trees: usize, depth: usize) -> World {
        let mut w = World::new();
        for t in 0..trees {
            let mut level = vec![w.spawn()];
            for d in 1..depth {
                let mut next = Vec::new();
                for (i, &p) in level.iter().enumerate() {
                    for c in 0..2 {
                        let e = w.spawn();
                        let x = (t + d + i + c) as f32;
                        w.insert(
                            e,
                            Transform::from_translation(Vec3::new(0.1 * x, 1.0, -0.2))
                                .with_rotation(Quat::from_rotation_y(0.01 * x))
                                .with_scale(Vec3::splat(1.0 + 0.001 * x)),
                        )
                        .unwrap();
                        w.set_parent(e, Some(p)).unwrap();
                        next.push(e);
                    }
                }
                level = next;
            }
        }
        let (a, b) = (w.spawn(), w.spawn());
        w.insert(a, Parent(b)).unwrap();
        w.insert(b, Parent(a)).unwrap();
        w
    }

    #[test]
    fn the_parallel_pass_matches_the_serial_one_exactly() {
        let mut serial = forest(6, 9);
        let mut parallel = forest(6, 9);
        parallel.global_pass.force_parallel = true;
        assert!(serial.len() > 3000 && serial.len() < crate::global_pass::PARALLEL_MIN);
        for frame in 0..3 {
            for w in [&mut serial, &mut parallel] {
                nudge_all(w, 0.05 * frame as f32);
                w.update_global_transforms();
            }
            for id in serial.entities() {
                assert_eq!(
                    serial.global_transform(id),
                    parallel.global_transform(id),
                    "entity {id}, frame {frame}"
                );
            }
        }
        assert_globals_exact(&parallel);
        assert_eq!(parallel.global_pass.layouts, 1);
    }

    #[test]
    fn single_entity_global_transform_matches_full_update() {
        let mut w = World::new();
        let root = w.spawn();
        let child = w.spawn();
        let grandchild = w.spawn();
        w.insert(
            root,
            Transform::from_translation(Vec3::new(1.0, 0.0, 0.0))
                .with_scale(Vec3::splat(2.0))
                .with_rotation(Quat::from_rotation_y(0.7)),
        )
        .unwrap();
        w.insert(child, Transform::from_translation(Vec3::new(0.0, 1.0, 0.5)))
            .unwrap();
        w.insert(
            grandchild,
            Transform::from_translation(Vec3::new(0.3, 0.0, 1.0))
                .with_rotation(Quat::from_rotation_x(-0.4)),
        )
        .unwrap();
        w.set_parent(child, Some(root)).unwrap();
        w.set_parent(grandchild, Some(child)).unwrap();
        w.update_global_transforms();
        // Move the root without a full update: the cached value is stale,
        // the computed one is current.
        let stale = w.global_transform(grandchild).0;
        w.insert(root, Transform::from_translation(Vec3::new(-3.0, 0.0, 0.0)))
            .unwrap();
        let fresh = w.compute_global_transform(grandchild).0;
        assert!(w.global_transform(grandchild).0.abs_diff_eq(stale, 1e-6));
        w.update_global_transforms();
        assert!(fresh.abs_diff_eq(w.global_transform(grandchild).0, 1e-5));
        assert!(!fresh.abs_diff_eq(stale, 1e-3));
        // refresh stores the value for that entity only.
        w.insert(child, Transform::from_translation(Vec3::new(0.0, 5.0, 0.0)))
            .unwrap();
        let g = w.refresh_global_transform(grandchild);
        assert_eq!(w.global_transform(grandchild), g);
        assert!(g.translation().abs_diff_eq(Vec3::new(-2.7, 5.0, 1.0), 1e-5));
        assert!(
            w.global_transform(child)
                .translation()
                .abs_diff_eq(Vec3::new(-3.0, 1.0, 0.5), 1e-5),
            "other entities keep their cached value"
        );
        assert_eq!(
            w.compute_global_transform(EntityId(999)),
            GlobalTransform::default()
        );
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
    fn duplicate_remaps_skins_and_animators() {
        let mut w = World::new();
        let root = w.spawn_named("Model");
        let bone = w.spawn_named("Bone");
        let mesh = w.spawn_named("Mesh");
        let outside = w.spawn_named("Elsewhere");
        w.set_parent(bone, Some(root)).unwrap();
        w.set_parent(mesh, Some(root)).unwrap();
        w.insert(
            mesh,
            Skin {
                joints: vec![bone, outside],
            },
        )
        .unwrap();
        w.insert(
            root,
            Animator::new("m.glb", vec![root, bone, EntityId::INVALID]),
        )
        .unwrap();
        w.insert(mesh, MorphWeights(vec![0.25])).unwrap();
        let copy = w.duplicate(root).unwrap();
        let kids = w.children(copy);
        let (new_bone, new_mesh) = (kids[0], kids[1]);
        assert_eq!(w.name(new_bone), "Bone");
        // Joints inside the copy follow it; joints outside keep pointing at the original.
        assert_eq!(
            w.get::<Skin>(new_mesh).unwrap().joints,
            vec![new_bone, outside]
        );
        assert_eq!(
            w.get::<Animator>(copy).unwrap().nodes,
            vec![copy, new_bone, EntityId::INVALID]
        );
        assert_eq!(w.get::<MorphWeights>(new_mesh).unwrap().0, vec![0.25]);
        // The components are reflected like every other one.
        let json = w.get_component_json(new_mesh, ComponentKind::Skin).unwrap();
        assert_eq!(json["joints"].as_array().unwrap().len(), 2);
        assert_eq!(
            ComponentKind::from_name("animator"),
            Some(ComponentKind::Animator)
        );
        assert_eq!(
            ComponentKind::from_name("morph_weights"),
            Some(ComponentKind::MorphWeights)
        );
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
    fn world_affine_matches_full_update() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        let c = w.spawn();
        w.insert(
            a,
            Transform::from_translation(Vec3::X).with_scale(Vec3::splat(2.0)),
        )
        .unwrap();
        w.insert(
            b,
            Transform::from_translation(Vec3::Y).with_rotation(Quat::from_rotation_y(0.5)),
        )
        .unwrap();
        w.insert(c, Transform::from_translation(Vec3::Z)).unwrap();
        w.set_parent(b, Some(a)).unwrap();
        w.set_parent(c, Some(b)).unwrap();
        w.update_global_transforms();
        for id in [a, b, c] {
            let fresh = w.world_affine(id);
            assert!(fresh.abs_diff_eq(w.global_transform(id).0, 1e-5));
        }
        // Fresh without an update after a local change.
        w.get_mut::<Transform>(a).unwrap().translation = Vec3::new(5.0, 0.0, 0.0);
        let expected = Transform::from_translation(Vec3::new(5.0, 0.0, 0.0))
            .with_scale(Vec3::splat(2.0))
            .to_affine()
            * w.get::<Transform>(b).unwrap().to_affine()
            * w.get::<Transform>(c).unwrap().to_affine();
        assert!(w.world_affine(c).abs_diff_eq(expected, 1e-5));
        // Cycles terminate.
        w.insert(a, Parent(c)).unwrap();
        let _ = w.world_affine(a);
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

    /// Records referencing an entity outside the copied set, as found in a
    /// prefab made in another scene.
    fn records_with_outside_refs() -> Vec<EntityRecord> {
        let mut root = EntityRecord {
            id: EntityId(10),
            parent: Some(Parent(EntityId(50))),
            ..EntityRecord::default()
        };
        let mut script = Script::new("a.spk");
        script
            .fields
            .insert("outside".into(), FieldValue::Entity(EntityId(1)));
        script
            .fields
            .insert("inside".into(), FieldValue::Entity(EntityId(11)));
        root.script = Some(script);
        let child = EntityRecord {
            id: EntityId(11),
            parent: Some(Parent(EntityId(10))),
            joint: Some(Joint {
                target: EntityId(1),
                ..Joint::default()
            }),
            // A sub-emitter firing its parent (inside) and an unrelated entity (outside).
            particle_emitter: Some(ParticleEmitter {
                sub_emitters: vec![
                    crate::particles::SubEmitter {
                        emitter: EntityId(10),
                        ..Default::default()
                    },
                    crate::particles::SubEmitter {
                        emitter: EntityId(1),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }),
            ..EntityRecord::default()
        };
        vec![root, child]
    }

    #[test]
    fn instantiate_records_clears_outside_references_on_request() {
        let mut w = World::new();
        let unrelated = w.spawn_named("Unrelated");
        assert_eq!(unrelated, EntityId(1));
        let ids = w
            .instantiate_records(&records_with_outside_refs(), OutsideRefs::Clear)
            .unwrap();
        let fields = w.get::<Script>(ids[0]).unwrap().fields.clone();
        assert_eq!(fields["outside"], FieldValue::Entity(EntityId::INVALID));
        assert_eq!(fields["inside"], FieldValue::Entity(ids[1]));
        assert_eq!(w.get::<Joint>(ids[1]).unwrap().target, EntityId::INVALID);
        let subs = w
            .get::<ParticleEmitter>(ids[1])
            .unwrap()
            .sub_emitters
            .clone();
        assert_eq!(
            (subs[0].emitter, subs[1].emitter),
            (ids[0], EntityId::INVALID)
        );
        assert_eq!(w.parent(ids[0]), None);
        assert_eq!(w.parent(ids[1]), Some(ids[0]));
        // Keeping them points at whatever has that id here.
        let ids = w
            .instantiate_records(&records_with_outside_refs(), OutsideRefs::Keep)
            .unwrap();
        let fields = w.get::<Script>(ids[0]).unwrap().fields.clone();
        assert_eq!(fields["outside"], FieldValue::Entity(unrelated));
        assert_eq!(w.parent(ids[0]), None, "a missing parent is still dropped");
    }

    #[test]
    fn instance_maps_never_keep_outside_entries() {
        let mut w = World::new();
        let records = vec![EntityRecord {
            id: EntityId(5),
            prefab_instance: Some(PrefabInstance {
                path: "p.prefab.ron".into(),
                entities: [
                    ("1".to_string(), EntityId(5)),
                    ("2".to_string(), EntityId(99)),
                ]
                .into_iter()
                .collect(),
                ..PrefabInstance::default()
            }),
            ..EntityRecord::default()
        }];
        let ids = w.instantiate_records(&records, OutsideRefs::Keep).unwrap();
        let inst = w.get::<PrefabInstance>(ids[0]).unwrap();
        assert_eq!(inst.entities.len(), 1);
        assert_eq!(inst.entities["1"], ids[0]);
    }

    #[test]
    fn record_json_helpers() {
        let mut rec = EntityRecord::default();
        assert!(!rec.has(ComponentKind::Camera));
        assert!(rec.get_json(ComponentKind::Camera).is_none());
        rec.set_json(
            ComponentKind::Camera,
            Some(serde_json::json!({"fov_y_degrees": 90.0})),
        )
        .unwrap();
        assert_eq!(rec.camera.unwrap().fov_y_degrees, 90.0);
        assert!(rec.get_json(ComponentKind::Camera).unwrap().is_ok());
        assert!(
            rec.set_json(
                ComponentKind::Camera,
                Some(serde_json::json!({"near": 1e300}))
            )
            .is_err()
        );
        assert!(
            rec.set_json(ComponentKind::Camera, Some(serde_json::json!("x")))
                .is_err()
        );
        let mut other = EntityRecord::default();
        other.copy_component_from(&rec, ComponentKind::Camera);
        assert_eq!(other.camera, rec.camera);
        rec.set_json(ComponentKind::Camera, None).unwrap();
        assert!(!rec.has(ComponentKind::Camera));
    }

    #[test]
    fn generations_are_unique_per_world_and_clear() {
        let mut a = World::new();
        let b = World::new();
        assert_ne!(a.generation(), b.generation());
        let before = a.generation();
        a.clear();
        assert_ne!(a.generation(), before);
        let mut w = World::new();
        w.reserve_ids_through(EntityId(41));
        assert_eq!(w.spawn(), EntityId(42));
        w.reserve_ids_through(EntityId(u64::MAX));
        assert_eq!(w.spawn(), EntityId(43));
    }

    /// The children index as the world keeps it, or rebuilt from scratch.
    fn index_and_scan(w: &World) -> (ChildMap, ChildMap) {
        (w.with_children(|m| m.clone()), w.scan_children())
    }

    #[test]
    fn the_children_index_follows_every_parent_change() {
        let mut w = World::new();
        let ids: Vec<EntityId> = (0..24).map(|_| w.spawn()).collect();
        // A deterministic pseudo-random sequence of every kind of change.
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) as usize) % n
        };
        for step in 0..600 {
            let live = w.entities();
            if live.len() < 4 {
                break;
            }
            let a = live[next(live.len())];
            let b = live[next(live.len())];
            match next(11) {
                0 => {
                    let _ = w.insert(a, Parent(b));
                }
                1 => {
                    let _ = w.set_parent(a, Some(b));
                }
                2 => {
                    let _ = w.set_parent(a, None);
                }
                3 => {
                    let _ = w.remove::<Parent>(a);
                }
                4 if step % 5 == 0 => {
                    let _ = w.despawn(a);
                }
                5 if step % 3 == 0 => {
                    let _ = w.despawn_one(a);
                }
                6 => {
                    let mut r = w.record(a).unwrap();
                    r.parent = Some(Parent(b));
                    w.apply_record(a, &r).unwrap();
                }
                7 => {
                    let _ = w.set_component_json(a, ComponentKind::Parent, serde_json::json!(b.0));
                }
                8 => {
                    let _ = w.remove_component(a, ComponentKind::Parent);
                }
                9 => {
                    if let Some(mut p) = w.get_mut::<Parent>(a) {
                        p.0 = b;
                    }
                }
                _ => {
                    let child = w.spawn();
                    let _ = w.insert(child, Parent(a));
                }
            }
            let (index, scan) = index_and_scan(&w);
            assert_eq!(index, scan, "after step {step}");
            for &id in &w.entities() {
                let mut expected = scan.get(&id).cloned().unwrap_or_default();
                expected.sort_unstable();
                assert_eq!(w.children(id), expected);
            }
        }
        assert!(ids.iter().any(|id| !w.contains(*id)), "some were despawned");
        w.clear();
        assert_eq!(
            index_and_scan(&w),
            (ChildMap::default(), ChildMap::default())
        );
    }

    #[test]
    fn spawning_and_destroying_a_hierarchy_does_not_rescan_the_world() {
        let mut w = World::new();
        let scans = || CHILD_SCANS.with(|c| c.get());
        let before = scans();
        let mut roots = Vec::new();
        for _ in 0..2000 {
            let root = w.spawn();
            let child = w.spawn();
            w.insert(child, Parent(root)).unwrap();
            let grandchild = w.spawn();
            w.set_parent(grandchild, Some(child)).unwrap();
            assert_eq!(w.descendants(root), vec![child, grandchild]);
            roots.push(root);
        }
        for root in roots {
            assert_eq!(w.despawn(root).unwrap().len(), 3);
        }
        assert!(w.is_empty());
        assert_eq!(scans(), before, "the index was kept up to date");
        // Changes the world cannot follow cost one rebuild.
        let a = w.spawn();
        let b = w.spawn();
        w.insert(b, Parent(a)).unwrap();
        drop(w.get_mut::<Parent>(b));
        assert_eq!(w.children(a), vec![b]);
        assert_eq!(w.descendants(a), vec![b]);
        assert_eq!(scans(), before + 1);
    }

    #[test]
    fn subtree_transforms_match_a_full_update() {
        let mut w = World::new();
        let other = w.spawn();
        w.insert(other, Transform::from_translation(Vec3::new(9.0, 0.0, 0.0)))
            .unwrap();
        let parent = w.spawn();
        w.insert(
            parent,
            Transform::from_translation(Vec3::new(0.0, 5.0, 0.0)),
        )
        .unwrap();
        let root = w.spawn();
        w.insert(
            root,
            Transform::from_translation(Vec3::X).with_rotation(Quat::from_rotation_y(1.0)),
        )
        .unwrap();
        w.set_parent(root, Some(parent)).unwrap();
        let child = w.spawn();
        w.insert(
            child,
            Transform::from_translation(Vec3::new(0.0, 0.0, 2.0)).with_scale(Vec3::splat(2.0)),
        )
        .unwrap();
        w.set_parent(child, Some(root)).unwrap();
        let grandchild = w.spawn();
        w.insert(grandchild, Transform::from_translation(Vec3::Y))
            .unwrap();
        w.set_parent(grandchild, Some(child)).unwrap();
        w.update_subtree_transforms(root);
        let subtree: Vec<GlobalTransform> = [root, child, grandchild]
            .iter()
            .map(|&e| w.global_transform(e))
            .collect();
        // Outside the subtree nothing was computed.
        assert_eq!(w.global_transform(other), GlobalTransform::default());
        assert_eq!(w.global_transform(parent), GlobalTransform::default());
        w.update_global_transforms();
        for (&e, g) in [root, child, grandchild].iter().zip(subtree) {
            assert!(
                w.global_transform(e).0.abs_diff_eq(g.0, 1e-5),
                "{e:?}: subtree {g:?} vs full {:?}",
                w.global_transform(e)
            );
        }
        // Unknown roots are ignored.
        w.update_subtree_transforms(EntityId(9999));
    }

    fn changed(w: &World, cursor: ChangeCursor) -> Vec<EntityId> {
        match w.changes_since(Some(cursor)).0 {
            Changes::Entities(ids) => ids,
            Changes::All => panic!("expected an exact change list"),
        }
    }

    #[test]
    fn every_kind_of_edit_is_logged() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        let c = w.spawn();
        let d = w.spawn();
        let start = w.change_cursor();
        assert!(changed(&w, start).is_empty());

        w.insert(a, Transform::from_translation(Vec3::X)).unwrap();
        let after_insert = w.change_cursor();
        assert_eq!(changed(&w, start), vec![a]);

        w.get_mut::<Transform>(b).unwrap().translation.y = 2.0;
        // Reading does not count.
        let _ = w.get::<Transform>(c);
        assert_eq!(changed(&w, after_insert), vec![b]);

        w.set_parent(c, Some(a)).unwrap();
        w.remove::<Transform>(d);
        let e = w.spawn();
        assert_eq!(changed(&w, after_insert), vec![b, c, d, e]);

        let json = w.change_cursor();
        w.set_component_json(d, ComponentKind::Name, serde_json::json!("dee"))
            .unwrap();
        assert_eq!(changed(&w, json), vec![d]);

        // Despawning logs the whole subtree; despawning one entity alone
        // logs its children too (they become roots).
        let gone = w.change_cursor();
        w.despawn(a).unwrap();
        assert_eq!(changed(&w, gone), vec![a, c]);
        let parent = w.spawn();
        let kid = w.spawn();
        w.set_parent(kid, Some(parent)).unwrap();
        let one = w.change_cursor();
        w.despawn_one(parent).unwrap();
        assert_eq!(changed(&w, one), vec![parent, kid]);
    }

    #[test]
    fn stale_cursors_read_as_everything() {
        let mut w = World::new();
        w.spawn();
        assert_eq!(w.changes_since(None).0, Changes::All);
        let cursor = w.change_cursor();
        // Another world's cursor means nothing here.
        assert_eq!(World::new().changes_since(Some(cursor)).0, Changes::All);
        let _ = w.ecs_mut();
        assert_eq!(w.changes_since(Some(cursor)).0, Changes::All);
        let cursor = w.change_cursor();
        w.clear();
        assert_eq!(w.changes_since(Some(cursor)).0, Changes::All);
        // A reader that falls far behind re-reads everything; one that keeps
        // up never does.
        let a = w.spawn();
        let b = w.spawn();
        let behind = w.change_cursor();
        let mut recent = w.change_cursor();
        for i in 0..20_000 {
            if i % 1000 == 0 {
                assert!(matches!(
                    w.changes_since(Some(recent)).0,
                    Changes::Entities(_)
                ));
                recent = w.change_cursor();
            }
            let target = if i % 2 == 0 { a } else { b };
            let _ = w.insert(target, Transform::from_translation(Vec3::splat(i as f32)));
        }
        assert_eq!(w.changes_since(Some(behind)).0, Changes::All);
    }

    #[test]
    fn global_transform_readers_see_edits_once_transforms_follow() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        // Never updated from the log: everything, and no cursor to resume from.
        assert_eq!(
            w.changes_since_for_globals(None, usize::MAX),
            (Changes::All, None)
        );
        w.update_global_transforms();
        let (changes, cursor) = w.changes_since_for_globals(None, usize::MAX);
        assert_eq!(changes, Changes::All);
        assert!(cursor.is_some());
        // An edit not followed by a transform update yet is reported again by
        // the next read, which then sees the new world transform.
        w.component_mut::<Transform>(a).unwrap().translation = Vec3::X;
        let (changes, next) = w.changes_since_for_globals(cursor, usize::MAX);
        assert_eq!(changes, Changes::Entities(vec![a]));
        assert_eq!(next, cursor);
        assert_eq!(w.global_transform(a).translation(), Vec3::ZERO);
        w.update_global_transforms();
        let (changes, next) = w.changes_since_for_globals(next, usize::MAX);
        assert_eq!(changes, Changes::Entities(vec![a]));
        assert_eq!(w.global_transform(a).translation(), Vec3::X);
        // Once read after the update, it is not reported again.
        w.component_mut::<Transform>(b).unwrap().translation = Vec3::Y;
        w.update_global_transforms();
        let (changes, next) = w.changes_since_for_globals(next, usize::MAX);
        assert_eq!(changes, Changes::Entities(vec![b]));
        assert_eq!(
            w.changes_since_for_globals(next, usize::MAX).0,
            Changes::Entities(vec![])
        );
        // A cleared world has no cursor until its transforms are updated again.
        w.clear();
        assert_eq!(
            w.changes_since_for_globals(next, usize::MAX),
            (Changes::All, None)
        );
    }

    #[test]
    fn exclusive_component_writes_are_logged() {
        let mut w = World::new();
        let parent = w.spawn();
        let child = w.spawn();
        let cursor = w.change_cursor();
        w.component_mut::<Transform>(child).unwrap().translation = Vec3::X;
        assert_eq!(w.get::<Transform>(child).unwrap().translation, Vec3::X);
        assert_eq!(
            w.changes_since(Some(cursor)).0,
            Changes::Entities(vec![child])
        );
        // Missing components and entities give `None` and log nothing.
        let cursor = w.change_cursor();
        assert!(w.component_mut::<Camera>(child).is_none());
        assert!(w.component_mut::<Transform>(EntityId(9999)).is_none());
        assert_eq!(w.changes_since(Some(cursor)).0, Changes::Entities(vec![]));
        // Re-parenting through it keeps the children index right.
        w.set_parent(child, Some(parent)).unwrap();
        let other = w.spawn();
        assert_eq!(w.children(parent), vec![child]);
        w.component_mut::<Parent>(child).unwrap().0 = other;
        assert_eq!(w.children(parent), Vec::<EntityId>::new());
        assert_eq!(w.children(other), vec![child]);
    }

    #[test]
    fn parallel_writes_reach_every_target_once() {
        let mut w = World::new();
        let all: Vec<EntityId> = (0..3000).map(|_| w.spawn()).collect();
        // Every other entity, in reverse: not the order the ECS stores them in.
        let mut ids: Vec<EntityId> = all.iter().rev().step_by(2).copied().collect();
        let mut targets = WriteTargets::default();
        let write = |w: &mut World, targets: &mut WriteTargets, ids: &[EntityId], x: f32| {
            w.par_write(targets, ids, |slot, t: &mut Transform| {
                t.translation = Vec3::new(x, slot as f32, 0.0);
            })
        };
        let slot_of = |w: &World, id: EntityId| w.get::<Transform>(id).unwrap().translation;
        let cursor = w.change_cursor();
        assert!(write(&mut w, &mut targets, &ids, 1.0));
        for (slot, &id) in ids.iter().enumerate() {
            assert_eq!(slot_of(&w, id), Vec3::new(1.0, slot as f32, 0.0));
        }
        assert_eq!(slot_of(&w, all[0]), Vec3::ZERO, "not a target");
        let mut logged = ids.clone();
        logged.sort_unstable();
        assert_eq!(w.changes_since(Some(cursor)).0, Changes::Entities(logged));

        // A target without the component is reported (the rest are written); one that was
        // despawned is skipped, and written again once an entity has its id again.
        w.remove::<Transform>(ids[3]).unwrap();
        assert!(!write(&mut w, &mut targets, &ids, 2.0));
        assert_eq!(slot_of(&w, ids[4]), Vec3::new(2.0, 4.0, 0.0));
        w.insert(ids[3], Transform::default()).unwrap();
        assert!(write(&mut w, &mut targets, &ids, 3.0));
        assert_eq!(slot_of(&w, ids[3]), Vec3::new(3.0, 3.0, 0.0));
        w.despawn_one(ids[5]).unwrap();
        assert!(!write(&mut w, &mut targets, &ids, 3.5), "reported once");
        assert!(write(&mut w, &mut targets, &ids, 3.5));
        assert_eq!(slot_of(&w, ids[6]), Vec3::new(3.5, 6.0, 0.0));
        w.spawn_with_id(ids[5]).unwrap();
        w.insert(ids[5], Transform::default()).unwrap();
        assert!(write(&mut w, &mut targets, &ids, 4.0));
        assert_eq!(slot_of(&w, ids[5]), Vec3::new(4.0, 5.0, 0.0));

        // A new list is bound anew; a list naming an entity twice writes nothing.
        ids.truncate(10);
        assert!(write(&mut w, &mut targets, &ids, 5.0));
        assert_eq!(slot_of(&w, ids[9]), Vec3::new(5.0, 9.0, 0.0));
        let twice = [ids[0], ids[1], ids[0]];
        assert!(!write(&mut w, &mut targets, &twice, 6.0));
        assert_eq!(slot_of(&w, ids[1]), Vec3::new(5.0, 1.0, 0.0));

        // After a clear the same ids belong to new entities: the kept handles are refused
        // and the targets bound again.
        w.clear();
        for &id in &ids {
            w.spawn_with_id(id).unwrap();
            w.insert(id, Transform::default()).unwrap();
        }
        assert!(write(&mut w, &mut targets, &ids, 7.0));
        assert_eq!(slot_of(&w, ids[2]), Vec3::new(7.0, 2.0, 0.0));
    }

    #[test]
    fn parallel_writes_of_most_of_the_world_mark_everything_changed() {
        let mut w = World::new();
        let all: Vec<EntityId> = (0..100).map(|_| w.spawn()).collect();
        let mut targets = WriteTargets::default();
        let before = w.change_cursor();
        // Half the world is logged entity by entity, more than half as "everything".
        assert!(
            w.par_write(&mut targets, &all[..50], |_, t: &mut Transform| t.scale =
                Vec3::ONE)
        );
        assert_eq!(
            w.changes_since(Some(before)).0,
            Changes::Entities(all[..50].to_vec())
        );
        let half = w.change_cursor();
        assert!(
            w.par_write(&mut targets, &all[..51], |_, t: &mut Transform| t.scale =
                Vec3::ONE)
        );
        assert_eq!(w.changes_since(Some(before)).0, Changes::All);
        assert_eq!(w.changes_since(Some(half)).0, Changes::All);
        // Cursors taken afterwards read precise lists again.
        let after = w.change_cursor();
        w.get_mut::<Transform>(all[7]).unwrap().translation = Vec3::X;
        assert_eq!(
            w.changes_since(Some(after)).0,
            Changes::Entities(vec![all[7]])
        );
        // The transforms follow: the bulk edit reaches the full pass.
        w.update_global_transforms();
        let moved = w.change_cursor();
        assert!(
            w.par_write(&mut targets, &all[..51], |slot, t: &mut Transform| {
                t.translation = Vec3::new(slot as f32, 1.0, 2.0);
            })
        );
        assert_eq!(w.changes_since(Some(moved)).0, Changes::All);
        w.update_global_transforms();
        assert_eq!(
            w.global_transform(all[50]).0.translation,
            Vec3::new(50.0, 1.0, 2.0).into()
        );
    }

    #[test]
    fn edit_epochs_follow_every_animator_edit() {
        let mut w = World::new();
        let e = w.spawn();
        assert_eq!(
            w.edit_epoch::<Transform>(),
            None,
            "not kept for other types"
        );
        let epoch = |w: &World| w.edit_epoch::<Animator>().unwrap();
        let mut last = epoch(&w);
        let mut changed = |w: &World, what: &str, expected: bool| {
            let now = epoch(w);
            assert_eq!(now != last, expected, "{what}");
            last = now;
        };
        // Edits of other components leave it.
        w.get_mut::<Transform>(e).unwrap().translation = Vec3::X;
        w.insert(e, Name("a".into())).unwrap();
        let other = w.spawn();
        w.set_parent(other, Some(e)).unwrap();
        changed(&w, "other components", false);
        // Every way to add, write or remove an animator changes it.
        w.insert(e, Animator::default()).unwrap();
        changed(&w, "insert", true);
        w.get_mut::<Animator>(e).unwrap().speed = 2.0;
        changed(&w, "get_mut", true);
        w.component_mut::<Animator>(e).unwrap().speed = 3.0;
        changed(&w, "component_mut", true);
        w.writer::<Animator>().get_mut(e).unwrap().speed = 4.0;
        changed(&w, "writer", true);
        w.get_mut_local::<Animator>(e).unwrap().speed = 5.0;
        changed(&w, "get_mut_local", true);
        let mut targets = WriteTargets::default();
        w.par_write(&mut targets, &[e], |_, a: &mut Animator| a.speed = 6.0);
        changed(&w, "par_write", true);
        let json = w.get_component_json(e, ComponentKind::Animator).unwrap();
        w.set_component_json(e, ComponentKind::Animator, json)
            .unwrap();
        changed(&w, "JSON", true);
        w.remove_component(e, ComponentKind::Animator).unwrap();
        changed(&w, "remove_component", true);
        w.add_default_component(e, ComponentKind::Animator).unwrap();
        changed(&w, "add_default_component", true);
        let record = w.record(e).unwrap();
        w.apply_record(other, &record).unwrap();
        changed(&w, "apply_record", true);
        w.spawn_record(&record);
        changed(&w, "spawn_record", true);
        w.remove::<Animator>(e).unwrap();
        changed(&w, "remove", true);
        let _ = w.ecs_mut();
        changed(&w, "raw access", true);
        w.clear();
        changed(&w, "clear", true);
        // Values are unique across worlds.
        assert_ne!(epoch(&World::new()), epoch(&w));
    }

    #[test]
    fn the_content_log_follows_every_edit_but_transforms() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        w.set_parent(b, Some(a)).unwrap();
        let cursor = std::cell::Cell::new(Some(w.content_cursor()));
        // The content edits since the last check: (edited, reaching).
        let read = |w: &World| -> Option<(Vec<EntityId>, Vec<EntityId>)> {
            let (changes, now) = w.content_changes_since(cursor.get(), usize::MAX);
            cursor.set(Some(now));
            changes.map(|c| (c.edited, c.reaching))
        };
        let none = Some((vec![], vec![]));
        let only = |id: EntityId| Some((vec![id], vec![]));
        let reaching = |id: EntityId| Some((vec![id], vec![id]));
        assert_eq!(read(&w), none, "nothing yet");
        // Transforms and local components are not content.
        w.get_mut::<Transform>(a).unwrap().translation = Vec3::X;
        w.component_mut::<Transform>(b).unwrap().translation = Vec3::Y;
        w.writer::<Transform>().get_mut(a).unwrap().scale = Vec3::splat(2.0);
        w.insert(a, Velocity::default()).unwrap();
        w.get_mut::<Velocity>(a).unwrap().linear = Vec3::X;
        w.insert(a, MorphWeights::default()).unwrap();
        w.update_global_transforms();
        assert_eq!(read(&w), none, "moves and local edits");
        // A crowd's bones turn the change log stale, not the content log.
        let mut targets = WriteTargets::default();
        let cursor_before = w.change_cursor();
        w.par_write(&mut targets, &[a, b], |_, t: &mut Transform| {
            t.scale = Vec3::ONE
        });
        assert_eq!(w.changes_since(Some(cursor_before)).0, Changes::All);
        assert_eq!(read(&w), none, "a parallel write of transforms");
        // Every way to add, write or remove a content component.
        let mr = MeshRenderer::default();
        w.insert(a, mr.clone()).unwrap();
        assert_eq!(read(&w), only(a), "insert");
        w.get_mut::<MeshRenderer>(a).unwrap().visible = false;
        assert_eq!(read(&w), only(a), "get_mut");
        w.component_mut::<MeshRenderer>(a).unwrap().visible = true;
        assert_eq!(read(&w), only(a), "component_mut");
        w.writer::<MeshRenderer>().get_mut(a).unwrap().cast_shadows = false;
        assert_eq!(read(&w), only(a), "writer");
        w.par_write(&mut targets, &[a], |_, m: &mut MeshRenderer| {
            m.cast_shadows = true
        });
        assert_eq!(read(&w), only(a), "par_write");
        let json = w
            .get_component_json(a, ComponentKind::MeshRenderer)
            .unwrap();
        w.set_component_json(a, ComponentKind::MeshRenderer, json)
            .unwrap();
        assert_eq!(read(&w), only(a), "JSON");
        w.remove_component(a, ComponentKind::MeshRenderer).unwrap();
        assert_eq!(read(&w), only(a), "remove_component");
        w.add_default_component(a, ComponentKind::Skin).unwrap();
        assert_eq!(read(&w), only(a), "add_default_component");
        w.remove::<Skin>(a).unwrap();
        assert_eq!(read(&w), only(a), "remove");
        w.set_component_json(a, ComponentKind::Transform, serde_json::json!({}))
            .unwrap();
        assert_eq!(read(&w), none, "JSON of a transform");
        // Edits that may change the descendants (activation, parent links) reach them.
        w.set_active(a, false).unwrap();
        assert_eq!(read(&w), reaching(a), "deactivated");
        w.set_parent(b, None).unwrap();
        assert_eq!(read(&w), reaching(b), "re-parented");
        w.mark_changed(b);
        assert_eq!(read(&w), reaching(b), "an edit the world cannot name");
        let record = w.record(a).unwrap();
        w.apply_record(b, &record).unwrap();
        assert_eq!(read(&w), reaching(b), "a record");
        // Spawns and despawns.
        let c = w.spawn();
        assert_eq!(read(&w), only(c), "spawn");
        w.despawn(c).unwrap();
        assert_eq!(read(&w), only(c), "despawn");
        w.set_parent(b, Some(a)).unwrap();
        read(&w);
        w.despawn_one(a).unwrap();
        assert_eq!(
            read(&w),
            Some((vec![a, b], vec![b])),
            "despawn_one: the children become roots"
        );
        // Raw access, clearing, another world and a full log cannot be followed.
        let _ = w.ecs_mut();
        assert_eq!(read(&w), None, "raw access");
        let d = w.spawn();
        w.insert(d, MeshRenderer::default()).unwrap();
        let (changes, _) = w.content_changes_since(cursor.get(), 0);
        assert_eq!(changes, None, "more edits than the reader takes");
        let ids: Vec<EntityId> = (0..3).map(|_| w.spawn()).collect();
        read(&w);
        w.par_write(&mut targets, &ids, |_, m: &mut Name| m.0.clear());
        assert_eq!(read(&w), None, "a parallel write of most of the world");
        assert_eq!(
            World::new()
                .content_changes_since(cursor.get(), usize::MAX)
                .0,
            None
        );
        w.clear();
        assert_eq!(read(&w), None, "clear");
        assert!(World::is_content_component::<MeshRenderer>());
        assert!(!World::is_content_component::<Transform>());
        assert!(!World::is_content_component::<GlobalTransform>());
        assert!(!World::is_content_component::<InterpolatedPose>());
        assert!(!World::is_content_component::<MorphWeights>());
    }

    #[test]
    fn the_full_pass_follows_parent_links_edited_through_any_method() {
        let mut w = World::new();
        let ids: Vec<EntityId> = (0..12).map(|_| w.spawn()).collect();
        for (i, &id) in ids.iter().enumerate() {
            w.insert(
                id,
                Transform::from_translation(Vec3::new(i as f32, 1.0, 0.0))
                    .with_rotation(Quat::from_rotation_z(0.2 * i as f32)),
            )
            .unwrap();
        }
        for pair in ids.windows(2).step_by(2) {
            w.set_parent(pair[1], Some(pair[0])).unwrap();
        }
        // Moving everything takes the full pass every time.
        let refresh = |w: &mut World| {
            nudge_all(w, 0.1);
            w.update_global_transforms();
            assert_globals_exact(w);
        };
        refresh(&mut w);
        refresh(&mut w);
        let layouts = w.global_pass.layouts;
        let edits: [(&str, &dyn Fn(&mut World)); 7] = [
            ("get_mut", &|w| {
                w.get_mut::<Parent>(ids[1]).unwrap().0 = ids[2]
            }),
            ("component_mut", &|w| {
                w.component_mut::<Parent>(ids[3]).unwrap().0 = ids[4];
            }),
            ("writer", &|w| {
                w.writer::<Parent>().get_mut(ids[5]).unwrap().0 = ids[0];
            }),
            ("par_write", &|w| {
                let mut targets = WriteTargets::default();
                w.par_write(&mut targets, &[ids[7]], |_, p: &mut Parent| p.0 = ids[2]);
            }),
            ("JSON", &|w| {
                let json = serde_json::to_value(Parent(ids[6])).unwrap();
                w.set_component_json(ids[9], ComponentKind::Parent, json)
                    .unwrap();
            }),
            ("insert", &|w| w.insert(ids[11], Parent(ids[0])).unwrap()),
            ("remove", &|w| {
                w.remove::<Parent>(ids[1]);
            }),
        ];
        for (i, (what, edit)) in edits.iter().enumerate() {
            edit(&mut w);
            refresh(&mut w);
            assert_eq!(w.global_pass.layouts, layouts + 1 + i, "{what}");
            // Back to trusting the layout.
            refresh(&mut w);
            assert_eq!(w.global_pass.layouts, layouts + 1 + i, "{what}");
        }
    }

    #[test]
    fn writers_log_their_writes_and_refresh_stale_handles() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        let cursor = w.change_cursor();
        let mut handle = HandleCache::default();
        {
            let mut writer = w.writer::<Transform>();
            writer.get_mut(a).unwrap().translation = Vec3::X;
            writer.get_mut_cached(b, &mut handle).unwrap().translation = Vec3::Y;
            // The kept handle is used again, and checked against the id.
            writer.get_mut_cached(b, &mut handle).unwrap().scale = Vec3::splat(2.0);
            assert_eq!(
                writer.get_mut_cached(a, &mut handle).unwrap().translation,
                Vec3::X,
                "a handle of another entity is replaced"
            );
            // Missing components and entities give `None`.
            assert!(writer.get_mut(EntityId(9999)).is_none());
            assert!(
                writer
                    .get_mut_cached(EntityId(9999), &mut HandleCache::default())
                    .is_none()
            );
        }
        assert_eq!(w.get::<Transform>(a).unwrap().translation, Vec3::X);
        let tb = *w.get::<Transform>(b).unwrap();
        assert_eq!((tb.translation, tb.scale), (Vec3::Y, Vec3::splat(2.0)));
        assert_eq!(
            w.changes_since(Some(cursor)).0,
            Changes::Entities(vec![a, b])
        );
        assert!(w.writer::<Camera>().get_mut(a).is_none());

        // A handle that outlived its entity: the entity is gone, or the world was
        // cleared and the id spawned again.
        let mut handle = HandleCache::default();
        w.writer::<Transform>()
            .get_mut_cached(b, &mut handle)
            .unwrap();
        w.despawn_one(b).unwrap();
        assert!(
            w.writer::<Transform>()
                .get_mut_cached(b, &mut handle)
                .is_none()
        );
        let mut handle = HandleCache::default();
        w.writer::<Transform>()
            .get_mut_cached(a, &mut handle)
            .unwrap();
        w.clear();
        let other = w.spawn_with_id(EntityId(77)).unwrap();
        w.spawn_with_id(a).unwrap();
        for id in [other, a] {
            w.insert(id, Transform::default()).unwrap();
        }
        let mut writer = w.writer::<Transform>();
        writer.get_mut_cached(a, &mut handle).unwrap().translation = Vec3::Z;
        drop(writer);
        assert_eq!(w.get::<Transform>(a).unwrap().translation, Vec3::Z);
        assert_eq!(w.get::<Transform>(other).unwrap().translation, Vec3::ZERO);

        // Writing parent links keeps the children index right.
        let p = w.spawn();
        w.set_parent(a, Some(p)).unwrap();
        assert_eq!(w.children(p), vec![a]);
        w.writer::<Parent>().get_mut(a).unwrap().0 = other;
        assert_eq!(w.children(p), Vec::<EntityId>::new());
        assert_eq!(w.children(other), vec![a]);
    }

    #[test]
    fn capped_reads_give_up_past_their_cap() {
        let mut w = World::new();
        let ids: Vec<EntityId> = (0..10).map(|_| w.spawn()).collect();
        let cursor = w.change_cursor();
        for &id in &ids[..4] {
            let _ = w.insert(id, Transform::from_translation(Vec3::ONE));
        }
        assert_eq!(
            w.changes_since_at_most(Some(cursor), 4).0,
            Changes::Entities(ids[..4].to_vec())
        );
        assert_eq!(w.changes_since_at_most(Some(cursor), 3).0, Changes::All);
        // The cap never hides a stale cursor, and an unread log reads empty.
        assert_eq!(w.changes_since_at_most(None, 100).0, Changes::All);
        let now = w.change_cursor();
        assert_eq!(
            w.changes_since_at_most(Some(now), 0).0,
            Changes::Entities(vec![])
        );
    }

    #[test]
    fn animating_most_of_the_world_refreshes_it_in_one_pass() {
        // Every entity edited: the capped read gives up at once and the
        // full pass still produces the right world transforms.
        let mut w = World::new();
        let root = w.spawn();
        let kids: Vec<EntityId> = (0..40)
            .map(|_| {
                let k = w.spawn();
                w.set_parent(k, Some(root)).unwrap();
                k
            })
            .collect();
        w.update_global_transforms();
        for (i, &k) in kids.iter().enumerate() {
            w.get_mut::<Transform>(k).unwrap().translation = Vec3::new(i as f32, 0.0, 0.0);
        }
        w.get_mut::<Transform>(root).unwrap().translation = Vec3::Y;
        w.update_global_transforms();
        for (i, &k) in kids.iter().enumerate() {
            assert_eq!(
                w.global_transform(k).translation(),
                Vec3::new(i as f32, 1.0, 0.0)
            );
        }
    }

    #[test]
    fn subtrees_follow_their_edited_roots() {
        let mut w = World::new();
        let root = w.spawn();
        let mid = w.spawn();
        let leaf = w.spawn();
        let other = w.spawn();
        w.set_parent(mid, Some(root)).unwrap();
        w.set_parent(leaf, Some(mid)).unwrap();
        assert_eq!(w.with_subtrees(&[root]), vec![root, mid, leaf]);
        assert_eq!(w.with_subtrees(&[mid, other]), vec![mid, leaf, other]);
        assert_eq!(w.with_subtrees(&[root, leaf]), vec![root, mid, leaf]);
        // Despawned ids are kept (their state must be dropped).
        assert_eq!(
            w.with_subtrees(&[EntityId(999), other]),
            vec![other, EntityId(999)]
        );
    }

    #[test]
    fn global_transforms_recompute_only_edited_subtrees() {
        let mut w = World::new();
        let mut ids = Vec::new();
        for i in 0..40 {
            let id = w.spawn();
            w.insert(
                id,
                Transform::from_translation(Vec3::new(i as f32, 0.0, 0.0))
                    .with_rotation(Quat::from_rotation_y(i as f32 * 0.1)),
            )
            .unwrap();
            if i % 4 != 0 {
                w.set_parent(id, Some(ids[i - 1])).unwrap();
            }
            ids.push(id);
        }
        w.update_global_transforms();
        let check = |w: &World, ids: &[EntityId]| {
            for &id in ids {
                assert_eq!(
                    w.global_transform(id),
                    w.compute_global_transform(id),
                    "{id}"
                );
            }
        };
        check(&w, &ids);

        // Edits through the logged API: only their subtrees change, exactly
        // as a full update would compute them.
        w.get_mut::<Transform>(ids[1]).unwrap().translation.z = 3.0;
        w.insert(ids[8], Transform::from_translation(Vec3::Y))
            .unwrap();
        w.set_parent(ids[20], Some(ids[3])).unwrap();
        w.update_global_transforms();
        check(&w, &ids);

        // A write that bypasses the log is not picked up (nothing is
        // rescanned) until the entity is marked as changed.
        let e = w.handle(ids[13]).unwrap();
        w.ecs().get::<&mut Transform>(e).unwrap().translation.x = 100.0;
        w.update_global_transforms();
        assert_ne!(
            w.global_transform(ids[13]),
            w.compute_global_transform(ids[13])
        );
        w.mark_changed(ids[13]);
        w.update_global_transforms();
        check(&w, &ids);

        // Despawning a parent alone turns its children into roots.
        w.despawn_one(ids[5]).unwrap();
        ids.remove(5);
        w.update_global_transforms();
        check(&w, &ids);
    }

    #[test]
    fn many_edited_subtrees_update_in_one_pass() {
        // Vehicles: a static root, a moving body below it, wheels and their
        // meshes below the body; every body moves every tick.
        let mut w = World::new();
        let mut bodies = Vec::new();
        let mut wheels = Vec::new();
        for c in 0..8 {
            let root = w.spawn();
            w.insert(
                root,
                Transform::from_translation(Vec3::new(c as f32, 1.0, 0.0))
                    .with_rotation(Quat::from_rotation_y(0.3 * c as f32))
                    .with_scale(Vec3::splat(1.5)),
            )
            .unwrap();
            let body = w.spawn();
            w.set_parent(body, Some(root)).unwrap();
            for k in 0..4 {
                let wheel = w.spawn();
                w.insert(
                    wheel,
                    Transform::from_translation(Vec3::new(k as f32, -0.5, 0.2)),
                )
                .unwrap();
                w.set_parent(wheel, Some(body)).unwrap();
                let mesh = w.spawn();
                w.insert(
                    mesh,
                    Transform::default().with_rotation(Quat::from_rotation_x(0.2)),
                )
                .unwrap();
                w.set_parent(mesh, Some(wheel)).unwrap();
                wheels.push(wheel);
            }
            bodies.push(body);
        }
        w.update_global_transforms();
        assert_globals_exact(&w);
        for tick in 1..5 {
            let t = tick as f32;
            for &b in &bodies {
                w.insert(
                    b,
                    Transform::from_translation(Vec3::new(t, 0.1 * t, -t))
                        .with_rotation(Quat::from_rotation_z(0.05 * t)),
                )
                .unwrap();
            }
            // A wheel below a moved body and one elsewhere move as well.
            w.get_mut::<Transform>(wheels[tick]).unwrap().rotation = Quat::from_rotation_x(t);
            // A new entity below a body gets its transform in the same pass.
            let extra = w.spawn();
            w.insert(extra, Transform::from_translation(Vec3::Z * t))
                .unwrap();
            w.set_parent(extra, Some(bodies[tick])).unwrap();
            w.update_global_transforms();
            assert_globals_exact(&w);
            assert!(w.has::<GlobalTransform>(extra));
        }
    }

    #[test]
    fn local_edits_move_nothing() {
        let mut w = World::new();
        // Enough entities that a few edits stay below the full-pass cap.
        for _ in 0..40 {
            w.spawn();
        }
        let car = w.spawn();
        let wheel = w.spawn();
        w.set_parent(wheel, Some(car)).unwrap();
        w.insert(car, Vehicle::default()).unwrap();
        w.update_global_transforms();
        let cursor = w.change_cursor();
        // A wheel pose written behind the log's back stays stale while only
        // local components of the car change...
        let e = w.handle(wheel).unwrap();
        w.ecs().get::<&mut Transform>(e).unwrap().translation.x = 3.0;
        w.insert(
            car,
            Vehicle {
                engine_force: 10.0,
                ..Vehicle::default()
            },
        )
        .unwrap();
        w.get_mut::<Vehicle>(car).unwrap().steering = 0.2;
        w.insert(car, Velocity::default()).unwrap();
        w.component_mut::<Velocity>(car).unwrap().linear = Vec3::X;
        w.writer::<Velocity>().get_mut(car).unwrap().angular = Vec3::Y;
        w.insert_local(car, MorphWeights(vec![1.0])).unwrap();
        w.get_mut_local::<MorphWeights>(car).unwrap().0[0] = 0.5;
        w.update_global_transforms();
        assert_eq!(w.global_transform(wheel).translation().x, 0.0);
        assert_eq!(
            w.changes_since(Some(cursor)).0,
            Changes::Entities(vec![car])
        );
        assert_eq!(
            w.moves_since_skipping(Some(cursor), &[], usize::MAX).0,
            Changes::Entities(vec![])
        );
        // ... and is refreshed by a move of the car.
        w.get_mut::<Transform>(car).unwrap().translation.y = 1.0;
        assert_eq!(
            w.moves_since_skipping(Some(cursor), &[], usize::MAX).0,
            Changes::Entities(vec![car])
        );
        w.update_global_transforms();
        assert_eq!(
            w.global_transform(wheel).translation(),
            Vec3::new(3.0, 1.0, 0.0)
        );
        // Local writes of `Parent` are moves all the same.
        let other = w.spawn();
        let cursor = w.change_cursor();
        w.insert_local(wheel, Parent(other)).unwrap();
        assert_eq!(w.parent(wheel), Some(other));
        assert_eq!(
            w.moves_since_skipping(Some(cursor), &[], usize::MAX).0,
            Changes::Entities(vec![wheel])
        );
        assert!(World::is_local_component::<Vehicle>());
        assert!(!World::is_local_component::<Transform>());
    }

    #[test]
    fn inactive_sets_use_the_children_index() {
        let mut w = World::new();
        let root = w.spawn();
        let mid = w.spawn();
        let leaf = w.spawn();
        let other = w.spawn();
        w.set_parent(mid, Some(root)).unwrap();
        w.set_parent(leaf, Some(mid)).unwrap();
        w.set_active(mid, false).unwrap();
        let _ = w.children(root);
        let scans = CHILD_SCANS.with(|c| c.get());
        for _ in 0..10 {
            let inactive = w.inactive_entities();
            assert_eq!(inactive.len(), 2);
            assert!(inactive.contains(&mid) && inactive.contains(&leaf));
            assert!(!inactive.contains(&root) && !inactive.contains(&other));
        }
        assert_eq!(CHILD_SCANS.with(|c| c.get()), scans);
    }

    #[test]
    fn subtree_walks_survive_parent_cycles() {
        let mut w = World::new();
        let a = w.spawn();
        let b = w.spawn();
        let c = w.spawn();
        w.set_parent(b, Some(a)).unwrap();
        w.set_parent(c, Some(b)).unwrap();
        // Only raw ECS access can close a cycle.
        let e = w.handle(a).unwrap();
        w.ecs_mut().insert_one(e, Parent(c)).unwrap();
        assert_eq!(w.with_subtrees(&[a]), vec![a, b, c]);
        assert_eq!(w.with_subtrees(&[b, c]), vec![a, b, c]);
    }
}
