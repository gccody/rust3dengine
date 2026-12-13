//! # ember-renderer
//!
//! The wgpu renderer of the Ember engine: physically based forward shading with image based
//! lighting, directional, point and spot lights (cascaded sun shadows and a budgeted shadow
//! atlas for local lights), rectangle and disc area lights, baked irradiance volumes (bounce
//! light), volumetric fog with light shafts, screen-space reflections, fog, SSAO, MSAA/FXAA, bloom, eye adaptation, ACES/AgX
//! tonemapping with color grading and LUTs, depth of field, box-projected reflection probes,
//! stylised (toon, rim, outline) materials, soft and lit particle billboards, debug views and
//! debug lines.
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

pub mod color;
mod context;
pub mod custom_shader;
pub mod effects;
pub mod error;
mod facing;
pub mod frame;
pub mod geometry_cache;
pub mod glb;
pub mod gltf_import;
pub mod gltf_physics;
pub mod gpu_particles;
mod gpu_util;
mod ibl;
pub mod ies;
pub mod image_data;
pub mod lighting;
mod lighting_uniforms;
pub mod lightmap;
mod lights;
mod ltc;
pub mod lut;
pub mod math;
pub mod mesh;
mod mesh_pool;
pub mod mesh_process;
pub mod obj_import;
pub mod particles;
mod pipelines;
mod pool;
mod renderer;
pub mod samples;
pub mod settings;
#[cfg(any(test, feature = "shader-check"))]
mod shader_portability;
pub mod shadow;
mod shadow_atlas;
mod shadow_cache;
mod targets;
pub mod texture_compress;
pub mod texture_options;
pub mod trails;
mod uniforms;

pub use context::{GpuContext, SurfaceFrame, WindowSurface};
/// Re-export of the glam version used in the public API.
pub use glam;
pub use ibl::{EnvironmentFilter, EnvironmentOptions, FilteredEnvironment};
pub use ies::{IesProfile, LIGHT_TEXTURE_SIZE};
pub use image_data::{ProceduralSky, vertical_gradient_equirect};
pub use lut::{ColorLut, LutInput};
pub use renderer::{
    CpuTiming, DrawTiming, ExposureMeter, FrameStats, GPU_DETAILS, GPU_PASS_GROUPS,
    GPU_TIMING_LEASE_FRAMES, GpuTiming, ImportedModel, ImportedNode, LightTexture, LightmapDraw,
    MAX_DECALS, MAX_FRAME_MESH_INSTANCES, MAX_LIGHT_TEXTURES, MAX_RENDER_SCALE, MAX_TIMED_DRAWS,
    METER_BINS, METER_MAX_EV, METER_MIN_EV, MIN_RENDER_SCALE, PROCEDURAL_SKY_SIZE, PassTiming,
    PreparedFrame, ProbeRefreshRequest, ProbeRefreshStep, QueueGate, Renderer, ShadowRenderCounts,
    ShadowTileStats, clamp_render_scale, scaled_size, srgb_to_linear,
};
pub use texture_options::TextureOptions;
pub use uniforms::{MAX_DIRECTIONAL_LIGHTS, MAX_POINT_LIGHTS, MAX_SHADOW_TILES, MAX_SPOT_LIGHTS};
/// Re-export of the wgpu version the renderer is built against.
pub use wgpu;

pub use custom_shader::{
    CompiledShader, CustomShaderError, CustomShaderHandle, CustomShaderInfo, CustomShading,
    ParamKind, ShaderDiagnostic, ShaderParam, ShaderTexture, TextureKind,
};
pub use effects::{ProbeHandle, ReflectionProbeDesc, StylizedShading};
pub use error::RenderError;
pub use frame::{
    AlphaMode, CameraDesc, DECAL_LAYER_COUNT, DEFAULT_DECAL_LAYERS, DebugLine, DebugTriangle,
    DebugView, DecalDesc, Deform, DirectionalLightDesc, DrawChanges, DrawItem, DrawLightmap,
    DrawLod, FrameDesc, InstanceBatch, JointMatrix, LightTextureId, MaterialLayers, MaterialParams,
    MeshHandle, MeshInstance, PointLightDesc, SamplerOptions, SpotLightDesc, SunCookie,
    TextureAtlas, TextureFilter, TextureHandle, TextureWrap, UvTransform, sanitized_fade,
};
pub use gpu_particles::{
    GPU_CURVE_SAMPLES, GpuParticleCurves, GpuParticleEmitter, GpuParticleNoise, GpuParticleSpawn,
    MAX_GPU_POOL,
};
pub use lighting::{
    AreaLightDesc, AreaLightShape, BakeProgress, BakeStatus, IrradianceBakeSettings,
    IrradianceRelightRequest, IrradianceRelightStep, IrradianceSurfaceData, IrradianceVolumeData,
    IrradianceVolumeDesc, IrradianceVolumeHandle, LightingQuality, MAX_FOG_TILES, ProbeSh,
    ScreenSpaceGiSettings, ScreenSpaceReflectionSettings, VolumetricFogSettings,
};
pub use mesh::{Aabb, MAX_MORPH_TARGETS, MeshData, MorphTarget, SkinVertex, SlimVertex, Vertex};
pub use particles::{MAX_SOFT_DISTANCE, ParticleBatch, ParticleBlendMode, ParticleInstance};
pub use settings::{
    AutoExposureSettings, BloomSettings, ColorGradingSettings, DepthOfFieldSettings, DofQuality,
    FogMode, FogSettings, RenderSettings, ShadowSettings, SsaoSettings, Tonemapper,
};
pub use trails::{TrailBatch, TrailPoint, TrailStrip};
