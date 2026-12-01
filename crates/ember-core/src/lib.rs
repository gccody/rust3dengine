//! # ember-core
//!
//! The data model of the Ember engine. This crate is deliberately free of any
//! GPU, windowing, audio or physics dependency so that every other crate (and
//! headless tools such as tests or the AI control server) can share it.
//!
//! It provides:
//!
//! * [`World`] — an archetype ECS (built on `hecs`) addressed through stable,
//!   serializable [`EntityId`]s, with hierarchy helpers and JSON reflection of
//!   every built-in component (used by the editor inspector and the JSON-RPC
//!   control server).
//! * [`components`] — the closed set of built-in components (transform,
//!   camera, mesh renderer, lights, rigid bodies, colliders, scripts, audio),
//!   plus the [`animation`] components (animator, skin, morph weights).
//! * [`physics`] — joints, character controllers, mesh colliders, named
//!   collision layers and the render interpolation pose.
//! * [`scene`] — RON scene and prefab documents with versioning.
//! * [`input`] and [`time`] — per-frame input snapshots and timing.
//! * [`project`] — the `ember.project.ron` project manifest.
//! * [`assets`] and [`pak`] — virtual asset paths, filesystem and packed
//!   bundle sources used by exported games.
//! * [`audio`] — audio data shared by scenes and the manifest (attenuation
//!   models, mixer bus declarations).
//! * [`navigation`] — navmesh surface, agent, obstacle, link and area components.

pub mod animation;
pub mod assets;
pub mod audio;
pub mod components;
pub mod hierarchy;
pub mod id;
pub mod input;
pub mod navigation;
pub mod pak;
pub mod physics;
pub mod project;
pub mod scene;
pub mod time;
pub mod world;

pub use animation::{AnimationEvent, Animator, MorphWeights, Skin};
pub use audio::{AudioBusSettings, AudioEffectSettings, AudioProjectSettings, AudioRolloff};
pub use components::*;
pub use hierarchy::SiblingOrder;
pub use id::EntityId;
pub use navigation::{
    NavAgent, NavArea, NavGeometrySource, NavLink, NavMeshSurface, NavObstacle, NavObstacleShape,
};
pub use physics::{
    CharacterController, CollisionLayers, InterpolatedPose, Joint, JointKind, JointMotor,
    MeshCollider, MeshColliderShape,
};
pub use world::{ComponentKind, World, WorldError};

/// Re-export of the math library used throughout the engine.
pub use glam;
