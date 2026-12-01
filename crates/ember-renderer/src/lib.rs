//! # ember-renderer
//!
//! The wgpu renderer of the Ember engine: physically based forward shading with image based
//! lighting, cascaded shadow maps, SSAO, bloom, ACES/AgX tonemapping and debug lines.
//!
//! The renderer is decoupled from the ECS. Every frame the runtime describes the scene with a
//! [`FrameDesc`] (camera, lights, draw items with inline materials, debug lines, joint
//! palettes and morph weights of deformed draws, and [`RenderSettings`]) and calls
//! [`Renderer::render`] (any texture view of the renderer's output format) or
//! [`Renderer::render_to_rgba`] (headless readback). Skinning and morph targets run in the
//! vertex shader, so the renderer never needs to know about skeletons or animation clips.
//!
//! See `docs/renderer.md` in the repository for the render graph and pass descriptions.

#![warn(missing_docs)]

mod context;
pub mod error;
pub mod frame;
pub mod glb;
pub mod gltf_import;
mod gpu_util;
mod ibl;
pub mod image_data;
pub mod math;
pub mod mesh;
mod pipelines;
mod pool;
mod renderer;
pub mod samples;
pub mod settings;
pub mod shadow;
mod targets;
mod uniforms;

pub use context::{GpuContext, SurfaceFrame, WindowSurface};
/// Re-export of the glam version used in the public API.
pub use glam;
pub use ibl::EnvironmentOptions;
pub use image_data::ProceduralSky;
pub use renderer::{ImportedModel, ImportedNode, Renderer, srgb_to_linear};
pub use uniforms::MAX_POINT_LIGHTS;
/// Re-export of the wgpu version the renderer is built against.
pub use wgpu;

pub use error::RenderError;
pub use frame::{
    AlphaMode, CameraDesc, DebugLine, Deform, DirectionalLightDesc, DrawItem, FrameDesc,
    MaterialParams, MeshHandle, PointLightDesc, TextureHandle, UvTransform,
};
pub use mesh::{Aabb, MAX_MORPH_TARGETS, MeshData, MorphTarget, SkinVertex, Vertex};
pub use settings::{BloomSettings, RenderSettings, ShadowSettings, SsaoSettings, Tonemapper};
