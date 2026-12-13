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
//!   plus the [`animation`] components (animator, skin, morph weights) and the
//!   [`anim_graph`] state-machine assets animators play.
//! * [`lookdev`] — spot lights, material texture transforms and samplers, fog, color
//!   grading, eye adaptation and `.material.ron` assets.
//! * [`physics`] — joints, character controllers, mesh colliders, named
//!   collision layers and the render interpolation pose.
//! * [`scene`] — RON scene and prefab documents with versioning.
//! * [`input`] and [`time`] — per-frame input snapshots and timing.
//! * [`project`] — the `ember.project.ron` project manifest.
//! * [`assets`] and [`pak`] — virtual asset paths, filesystem and packed
//!   bundle sources used by exported games.
//! * [`actions`] — named, rebindable input actions (`input.ron`).
//! * [`activation`] — the [`Inactive`] component that switches subtrees off.
//! * [`save`] and [`userdata`] — save games and preferences in the
//!   per-user data directory.
//! * [`fsutil`] — crash-safe (atomic) file writes used for every file the
//!   engine saves.
//! * [`audio`] — audio data shared by scenes and the manifest (attenuation
//!   models, mixer bus declarations).
//! * [`navigation`] — navmesh surface, agent, obstacle, link and area components.
//! * [`blockout`] — parametric level-blockout pieces (stairs, ramps) the
//!   editor regenerates from their parameters.
//! * [`ui`] — retained game UI components (canvases, rects, images, text,
//!   widgets, layout); laid out, drawn and made interactive by the runtime.
//! * [`particles`] — the particle emitter component (simulated by the runtime,
//!   drawn as billboards by the renderer).
//! * [`lod`] — the level-of-detail component and its selection rule.
//! * [`import_settings`] — per-asset `.import.ron` settings of textures (colour
//!   space, size, mipmaps) and models (placement, normals, tangents, optimisation,
//!   generated levels of detail and colliders).
//! * [`render_features`] — stylised shading, depth of field, reflection probes,
//!   post-process volumes and color grading presets/profiles.
//! * [`decal`] — projected box decals.
//! * [`material_shader`] — references to custom material shaders and their
//!   parameter values.
//! * [`material_instance`] — material assets that inherit from a parent material and
//!   override some of its fields.
//! * [`lighting`] — baked irradiance volumes, area lights, volumetric fog and
//!   screen-space reflection settings.
//! * [`profiler`] — the frame profiler (CPU scopes, GPU pass times,
//!   counters; summaries and Perfetto traces).

pub mod actions;
pub mod activation;
pub mod anim_graph;
pub mod animation;
pub mod assets;
pub mod atmosphere;
pub mod audio;
pub mod blockout;
pub mod changes;
pub mod compact;
pub mod components;
pub mod data_asset;
pub mod decal;
pub mod editable_mesh;
pub mod editor_flags;
pub mod effect_asset;
pub mod finite;
pub mod fsutil;
pub mod generated_mesh;
mod global_pass;
pub mod hierarchy;
pub mod id;
pub mod ik;
pub mod import_settings;
pub mod input;
pub mod input_labels;
pub mod lighting;
pub mod lighting_scenarios;
pub mod lod;
pub mod lookdev;
pub mod material_graph;
pub mod material_instance;
pub mod material_shader;
pub mod navigation;
pub mod network;
pub mod pak;
pub mod par_write;
pub mod particle_modules;
pub mod particle_presets;
pub mod particles;
pub mod parts;
pub mod persistent;
pub mod physics;
pub mod prefab;
pub mod profiler;
pub mod project;
pub mod render_features;
pub mod save;
pub mod scene;
pub mod sequence;
pub mod spline;
pub mod steam;
pub mod time;
pub mod ui;
pub mod userdata;
pub mod vehicle;
pub mod vertex_paint;
pub mod world;

pub use activation::Inactive;
pub use animation::{AnimationEvent, Animator, DriverSource, MorphWeights, ParamDriver, Skin};
pub use audio::{AudioBusSettings, AudioEffectSettings, AudioProjectSettings, AudioRolloff};
pub use blockout::{BLOCKOUT_PART_TAG, Blockout, BlockoutPivot, BlockoutShape};
pub use changes::{ChangeCursor, Changes, ContentChanges, ContentCursor};
pub use components::*;
pub use decal::Decal;
pub use editable_mesh::{EditableMesh, FaceUv, MeshFace};
pub use editor_flags::EditorFlags;
pub use generated_mesh::GeneratedMesh;
pub use hierarchy::SiblingOrder;
pub use id::{EntityId, IdMap, IdSet};
pub use ik::{AimAxis, FootIk, LookAtIk, TwoBoneIk};
pub use lod::{Lod, LodChoice, LodLevel};
pub use lookdev::{LightCookie, LightProfile, SpotLight};
pub use navigation::{
    NavAgent, NavArea, NavAreaShape, NavGeometrySource, NavLink, NavLinkKind, NavMeshSurface,
    NavObstacle, NavObstacleShape,
};
pub use network::NetworkSync;
pub use par_write::WriteTargets;
pub use particle_presets::EffectPreset;
pub use particles::{
    BUILTIN_TEXTURE_PREFIX, BuiltinParticleTexture, CollisionPlane, CurveInterpolation,
    EmitterShape, Flipbook, FloatRange, MAX_GPU_PARTICLES, MAX_NOISE_OCTAVES, MeshParticleAlign,
    ParticleBlend, ParticleBurst, ParticleCollision, ParticleCurve, ParticleEmitter,
    ParticleGradient, ParticleLights, ParticleMesh, ParticleNoise, ParticleTrails, SimulationSpace,
    SubEmitter, SubEmitterTrigger, TrailMode, TrailTextureMode,
};
pub use persistent::Persistent;
pub use physics::{
    CharacterController, CollisionLayers, InlineShapeError, InterpolatedPose, Joint, JointKind,
    JointMotor, MeshCollider, MeshColliderShape,
};
pub use prefab::{EntityOverride, PrefabInstance};
pub use sequence::SequencePlayer;
pub use spline::{NavPatrol, PathFollower, PathMode, Spline, SplinePath, SplinePoint, TangentMode};
pub use ui::{
    UiButton, UiCanvas, UiContentFit, UiDropdown, UiGroup, UiImage, UiLayout, UiLayoutElement,
    UiNavigation, UiRect, UiScrollView, UiSlider, UiText, UiTextField, UiToggle,
};
pub use vehicle::{Vehicle, VehicleWheel};
pub use world::{ComponentKind, ComponentWriter, HandleCache, OutsideRefs, World, WorldError};

/// Re-export of the math library used throughout the engine.
pub use glam;
