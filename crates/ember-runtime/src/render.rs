//! Bridge from the ECS to the wgpu renderer.
//!
//! [`SceneRenderer`] owns a [`Renderer`] plus caches of GPU resources
//! created from assets (primitive meshes, glTF models, textures, the
//! environment HDRI). Each frame it extracts draws, lights and debug lines
//! from a [`World`] and submits one [`FrameDesc`]. Entities that are not
//! active in the hierarchy ([`ember_core::activation`]) are not extracted.
//!
//! Entities are drawn with [`render_transform`]: physics bodies (and
//! everything attached to them) at the pose interpolated between the last
//! two fixed steps, so motion stays smooth when the display runs faster
//! than the physics. Without interpolated poses (edit mode) this is simply
//! the global transform.
//!
//! The draw list is kept between frames ([`RetainedDraws`]): an extraction redoes only
//! the entities the world's change log lists (and those that change on their own), and
//! tells the renderer which draws changed ([`ember_renderer::DrawChanges`]), so a large
//! level standing still costs almost nothing to extract and prepare. Entities that start
//! or stop being drawn are spliced into the list (removed draws leave holes that later
//! ones fill), so spawning one entity into such a level costs what that entity costs.
//! When the change log cannot tell (a crowd's bones turn it stale every frame), the
//! world's content log still can: only the entities that changed anything but their
//! transforms are redone, the other kept draws just take their new matrices, and the
//! skinned ones keep their palette reservations ([`DeformFrame::keep`]).
//!
//! Skinned glTF meshes ([`Skin`] component) get their joint palette built
//! here from the joint entities' world transforms and the asset's inverse
//! bind matrices; morphed meshes pass their [`MorphWeights`] (or the asset's
//! defaults). The renderer deforms them on the GPU.
//!
//! Look development: spot lights, every directional light (the first shadow caster in entity
//! order is the shadowed primary), light color temperatures, fog, color grading with an
//! optional LUT, eye adaptation and MSAA all map from scene data here. `.material.ron`
//! assets referenced by mesh renderers are cached and hot-reloaded when their file changes
//! (through the shared asset change polling), and the debug view of the next frames is selectable with
//! [`SceneRenderer::set_debug_view`].
//! **Cache lifetime.** Every cached asset remembers the modification time of
//! the files it was built from. [`SceneRenderer::reload_changed_assets`]
//! (run automatically about twice a second while rendering) drops entries
//! whose files changed, so edited textures and models reload in the editor
//! and the player, and loads that failed are retried once the file is fixed
//! instead of being cached forever. When a different world is rendered (a
//! new scene, entering or leaving play mode; see [`World::generation`]),
//! assets the new world does not reference are freed, so GPU memory does
//! not grow across scene changes.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ember_core::assets::AssetSource;
use ember_core::atmosphere::{PhysicalSky, SkyTable};
use ember_core::glam::{Mat4, Vec2, Vec3, Vec4};
use ember_core::import_settings::{TextureUse, settings_path};
use ember_core::lookdev::{self, TextureFilter, TextureWrap};
use ember_core::particles::BuiltinParticleTexture;
use ember_core::physics::render_transform;
use ember_core::scene::{
    ColorLutInput, EnvironmentSettings, FogMode, SceneSettings, SkyGradient, Tonemapping,
};
use ember_core::{
    Animator, Camera, DirectionalLight, EntityId, GlobalTransform, IdMap, IdSet, InterpolatedPose,
    Lod, LodChoice, Material, MeshRenderer, MeshSource, MorphWeights, Name, Parent, PointLight,
    Primitive, Skin, SpotLight, Transform, World, world::Uid,
};
use ember_renderer::color::kelvin_to_linear_rgb;
use ember_renderer::texture_options::BlockCompression;
use ember_renderer::{
    Aabb, BakeProgress, BakeStatus, CameraDesc, ColorLut, DebugLine as RDebugLine, DebugView,
    Deform, DirectionalLightDesc, DrawItem, DrawLod, EnvironmentOptions, FilteredEnvironment,
    FrameDesc, GpuContext, ImportedModel, JointMatrix, LutInput, MaterialParams, MeshData,
    MeshHandle, PointLightDesc, RenderError, RenderSettings, Renderer, SamplerOptions,
    SpotLightDesc, TextureHandle, Tonemapper, UvTransform,
};

mod editable_meshes;
mod generated_meshes;
mod lightmaps;
mod model_loads;
mod painted_meshes;
mod particle_draws;

pub use lightmaps::{
    LightmapBake, LightmapInfo, MAX_LIGHTMAPPED_DRAWS, MAX_LIGHTMAPPED_LEVELS,
    MAX_LIGHTMAPPED_LOD_DRAWS, bake_settings as lightmap_bake_settings, lightmap_key,
    lightmap_slot, lightmapped_entities, lod_level_of, object_id as lightmap_object_id, same_place,
    stale_lightmapped_in,
};

pub use editable_meshes::editable_mesh_parts;
pub use generated_meshes::generated_mesh_data;

// Scene materials and the renderer agree on how far apart atlas cells are.
const _: () =
    assert!(ember_core::components::TextureAtlas::SPAN == ember_renderer::TextureAtlas::SPAN);

pub use model_loads::ModelLoad;

use crate::hud::{HudRenderer, UiCommand};
use crate::scene_manager::{AssetUploadQueue, DecodedAsset, scene_assets};
use crate::simulation::active_camera;
use crate::state::DebugLine;
use crate::texture_cache::TexturePixels;

/// Most overlay triangles [`SceneRenderer::set_overlay_triangles`] keeps (a large navmesh).
pub const MAX_OVERLAY_TRIANGLES: usize = 1 << 20;

/// How often rendering checks cached assets for changed files.
pub const ASSET_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Most reloaded paths kept for [`SceneRenderer::take_reloaded`].
const MAX_RELOADED_REPORTS: usize = 64;

/// Modification times of the files a cached asset was built from.
type FileTimes = Vec<(String, Option<SystemTime>)>;

/// What the uploaded environment was built from: the HDRI (or none), whether its sun
/// was clamped for a scene sun, and the bits of the gradient sky's values.
#[derive(Debug, PartialEq)]
struct EnvironmentKey {
    hdri: Option<String>,
    /// Bits of the ambient light's radiance limit (follows the sun when automatic).
    max_radiance: u32,
    gradient: Option<[u32; 15]>,
    /// The physical sky's settings and its sun (quantized direction, illuminance).
    physical: Option<([u32; 13], [i32; 3], [u32; 3])>,
}

/// The scene's sun as a physical sky sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkySun {
    /// Unit direction towards the sun (Y up).
    pub towards: Vec3,
    /// The sun light's colour × intensity above the atmosphere.
    pub illuminance: Vec3,
}

impl Default for SkySun {
    /// The renderer's default sun (when a scene with a physical sky has no
    /// directional light).
    fn default() -> Self {
        let d = DirectionalLightDesc::default();
        Self {
            towards: -d.direction.normalize(),
            illuminance: d.color * d.intensity,
        }
    }
}

/// The sky a scene shows (see [`environment_key`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum SkySource {
    /// The HDRI, or the renderer's default gradient without one.
    Image,
    /// A gradient of the scene's colours.
    Gradient(SkyGradient),
    /// A physical sky lit by the sun.
    Physical(PhysicalSky, SkySun),
}

/// What lighting with `env` builds on (see [`EnvironmentKey`]) and the sky it shows. An
/// HDRI wins over a physical sky (computed for `sun`, else [`SkySun::default`]), which
/// wins over a gradient; values are compared by bits so a scene can never make the key
/// unequal to itself (NaN), and the sun's direction is rounded so a sun that jitters by a
/// hair does not rebuild the sky.
fn environment_key(
    env: &EnvironmentSettings,
    has_sun: bool,
    sun: Option<SkySun>,
) -> (EnvironmentKey, SkySource) {
    let physical = env
        .physical_sky
        .filter(|_| env.hdri.is_none())
        .map(|p| (p.sanitized(), sun.unwrap_or_default()));
    let gradient = env
        .sky_gradient
        .filter(|_| env.hdri.is_none() && physical.is_none())
        .map(SkyGradient::sanitized);
    let key = EnvironmentKey {
        hdri: env.hdri.clone(),
        max_radiance: env.ibl_radiance_limit(has_sun).to_bits(),
        gradient: gradient.map(gradient_bits),
        physical: physical.map(|(p, s)| {
            let towards = s.towards.normalize_or_zero();
            (
                p.bits(),
                towards.to_array().map(|c| (c * 2000.0).round() as i32),
                s.illuminance.to_array().map(f32::to_bits),
            )
        }),
    };
    let source = match (physical, gradient) {
        (Some((p, s)), _) => SkySource::Physical(p, s),
        (None, Some(g)) => SkySource::Gradient(g),
        (None, None) => SkySource::Image,
    };
    (key, source)
}

/// Size of a physical sky's environment image (its sun disk needs more
/// pixels than a gradient).
pub const PHYSICAL_SKY_SIZE: (u32, u32) = (512, 256);

/// The equirectangular environment image of a physical sky for `sun` (the
/// renderer's equirect layout: `u` from `atan2(z, x)`, `v` from the top).
#[must_use]
pub fn physical_sky_image(
    sky: &PhysicalSky,
    sun: SkySun,
) -> ember_renderer::image_data::RgbaF32Image {
    let (w, h) = PHYSICAL_SKY_SIZE;
    let table = SkyTable::new(sky, sun.towards);
    let e = if sun.illuminance.is_finite() {
        sun.illuminance.max(Vec3::ZERO)
    } else {
        Vec3::ZERO
    };
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let theta = (y as f32 + 0.5) / h as f32 * std::f32::consts::PI;
        for x in 0..w {
            let phi = ((x as f32 + 0.5) / w as f32 - 0.5) * std::f32::consts::TAU;
            let d = Vec3::new(
                phi.cos() * theta.sin(),
                theta.cos(),
                phi.sin() * theta.sin(),
            );
            let c = table.radiance(d) * e;
            let c = if c.is_finite() {
                c.clamp(Vec3::ZERO, Vec3::splat(65_000.0))
            } else {
                Vec3::ZERO
            };
            pixels.extend_from_slice(&[c.x, c.y, c.z, 1.0]);
        }
    }
    ember_renderer::image_data::RgbaF32Image {
        width: w,
        height: h,
        pixels,
    }
}

/// What a live frame of the editor's local view leaves out of the drawing: the
/// `inactive` entities and every entity outside `only` (see
/// [`SceneRenderer::set_isolation`]).
fn isolation_hidden(world: &World, inactive: &IdSet, only: &IdSet) -> IdSet {
    let mut hidden = inactive.clone();
    hidden.extend(world.entities().into_iter().filter(|id| !only.contains(id)));
    hidden
}

/// The primary sun of `suns` (see [`primary_sun`]) as a physical sky sees it:
/// the direction towards it and its colour × intensity before the atmosphere.
#[must_use]
pub fn sky_sun(world: &World, suns: &[(EntityId, DirectionalLight)]) -> Option<SkySun> {
    let primary = primary_sun(suns.iter().map(|(_, l)| l));
    let (id, l) = suns.get(primary)?;
    let travel = world.global_transform(*id).to_transform().rotation * Vec3::NEG_Z;
    let towards = -travel.normalize_or_zero();
    (towards != Vec3::ZERO && towards.is_finite()).then(|| SkySun {
        towards,
        illuminance: light_color(l.color, l.use_temperature, l.temperature) * l.intensity,
    })
}

/// How the sky of `env` is filtered for lighting when the scene has a directional light
/// (`has_sun`) or not: with a sun, the HDRI's own sun is clamped out of the lighting so it
/// is not counted twice, unless the scene sets its own limit (`ibl_max_radiance`). For
/// filtering a sky elsewhere ([`SceneRenderer::set_filtered_environment`]).
#[must_use]
pub fn environment_options(env: &EnvironmentSettings, has_sun: bool) -> EnvironmentOptions {
    EnvironmentOptions {
        max_radiance: env.ibl_radiance_limit(has_sun),
    }
}

/// The exact bits of a gradient sky, for change detection.
fn gradient_bits(g: SkyGradient) -> [u32; 15] {
    let v = [
        g.top.x,
        g.top.y,
        g.top.z,
        g.horizon.x,
        g.horizon.y,
        g.horizon.z,
        g.curve,
        g.ground_horizon.x,
        g.ground_horizon.y,
        g.ground_horizon.z,
        g.ground_bottom.x,
        g.ground_bottom.y,
        g.ground_bottom.z,
        g.ground_curve,
        g.energy,
    ];
    v.map(f32::to_bits)
}

fn file_times(assets: &dyn AssetSource, paths: impl IntoIterator<Item = String>) -> FileTimes {
    paths
        .into_iter()
        .map(|p| {
            let t = assets.modified(&p);
            (p, t)
        })
        .collect()
}

fn files_changed(assets: &dyn AssetSource, files: &FileTimes) -> bool {
    files.iter().any(|(p, t)| assets.modified(p) != *t)
}

/// A cached model (`None` when loading failed).
#[derive(Debug)]
struct CachedModel {
    model: Option<Arc<ImportedModel>>,
    files: FileTimes,
    /// The model's material remap ([`material_remap`]).
    remap: Arc<[Option<String>]>,
}

/// The material asset that replaces each of a model's own materials (by glTF material
/// index) for every instance: the materials extracted or assigned in its import settings
/// ([`ember_core::import_settings::ModelImportSettings::extracted_materials`], matched by
/// material name). Instances still override them per primitive
/// ([`MeshRenderer::material_slots`]) or as a whole ([`MeshRenderer::material_asset`]).
/// Empty when the settings name none (or cannot be read; that problem is reported where
/// the model loads).
fn material_remap(
    assets: &dyn AssetSource,
    path: &str,
    model: Option<&ImportedModel>,
) -> Arc<[Option<String>]> {
    let Some(model) = model else {
        return Arc::from(Vec::new());
    };
    let (settings, _) = crate::asset_import::model_settings(assets, path);
    if settings.materials.is_empty() {
        return Arc::from(Vec::new());
    }
    let keys = ember_core::material_slot_keys(&model.material_names);
    Arc::from(settings.extracted_materials(&keys))
}

/// A cached texture (`None` when loading failed).
struct CachedTexture {
    texture: Option<TextureHandle>,
    files: FileTimes,
}

/// Largest color LUT file read (bytes).
const MAX_LUT_BYTES: usize = 16 << 20;

/// Converts scene environment settings into renderer settings.
pub fn render_settings(env: &EnvironmentSettings) -> RenderSettings {
    let mut s = RenderSettings {
        exposure: env.exposure_multiplier(),
        tonemapper: match env.tonemapping {
            Tonemapping::Aces => Tonemapper::Aces,
            Tonemapping::AgX => Tonemapper::AgX,
            Tonemapping::None => Tonemapper::None,
            Tonemapping::HuePreserving => Tonemapper::HuePreserving,
            Tonemapping::TonyMcMapface => Tonemapper::TonyMcMapface,
        },
        ibl_intensity: env.ibl_intensity,
        show_skybox: env.show_skybox,
        clear_color: env.clear_color,
        ..RenderSettings::default()
    };
    s.bloom.enabled = env.bloom.enabled;
    s.bloom.threshold = env.bloom.threshold;
    s.bloom.intensity = env.bloom.intensity;
    s.bloom.spread = env.bloom.size;
    s.bloom.dirt_intensity = env.bloom.lens_dirt_intensity;
    s.ssao.enabled = env.ssao.enabled;
    s.ssao.radius = env.ssao.radius;
    s.ssao.intensity = env.ssao.intensity;
    s.ssao.direct_lighting_strength = env.ssao.direct_lighting;
    s.shadows.enabled = env.shadows.enabled;
    s.shadows.cascades = env.shadows.cascades.clamp(1, 4);
    s.shadows.resolution = env.shadows.resolution;
    s.shadows.max_distance = env.shadows.max_distance;
    s.shadows.pcf_radius = env.shadows.pcf_radius;
    s.shadows.local_shadows = env.shadows.local_shadows;
    s.shadows.max_local_shadows = env.shadows.max_local_shadows;
    s.shadows.local_atlas_resolution = env.shadows.local_atlas_resolution;
    s.shadows.local_tile_resolution = env.shadows.local_tile_resolution;
    s.sky_intensity = env.sky_intensity;
    s.sky_tint = env.sky_tint;
    s.ibl_tint = env.ibl_tint;
    s.ambient_light = env.flat_ambient_radiance();
    // The rotation turns an HDRI; a physical sky is computed in world space.
    s.environment_rotation = if env.hdri.is_none() && env.physical_sky.is_some() {
        0.0
    } else {
        env.hdri_rotation.to_radians()
    };
    s.fxaa = env.fxaa;
    s.msaa_samples = env.msaa_samples;
    let f = &env.fog;
    s.fog = ember_renderer::FogSettings {
        enabled: f.enabled,
        mode: match f.mode {
            FogMode::Linear => ember_renderer::FogMode::Linear,
            FogMode::Exponential => ember_renderer::FogMode::Exponential,
            FogMode::ExponentialSquared => ember_renderer::FogMode::ExponentialSquared,
        },
        color: f.color,
        density: f.density,
        start: f.start,
        end: f.end,
        height_fog: f.height_fog,
        height: f.height,
        height_density: f.height_density,
        height_falloff: f.height_falloff,
        sky_tint: f.sky_tint,
        sun_scattering: f.sun_scattering,
        max_opacity: f.max_opacity,
        sky_amount: f.sky_amount,
    };
    s.grading = grading(&env.grading);
    let a = &env.auto_exposure;
    s.auto_exposure.enabled = a.enabled;
    // Absolute camera EV100 limits, relative to the exposure reference for the renderer.
    let reference = lookdev::REFERENCE_EV100;
    s.auto_exposure.min_ev = a.min_ev100 - reference;
    s.auto_exposure.max_ev = a.max_ev100 - reference;
    s.auto_exposure.speed_up = a.speed_up;
    s.auto_exposure.speed_down = a.speed_down;
    s.volumetric_fog = crate::render_lighting::volumetric_fog(&env.volumetric_fog);
    s.ssr = crate::render_lighting::screen_space_reflections(&env.ssr);
    s.ssgi = crate::render_lighting::screen_space_gi(&env.ssgi);
    s.max_reflection_probes = env.reflection_probes.max_per_frame_clamped();
    s
}

/// Converts scene color grading into the renderer's.
pub fn grading(g: &lookdev::ColorGradingSettings) -> ember_renderer::ColorGradingSettings {
    ember_renderer::ColorGradingSettings {
        exposure_compensation: g.exposure_compensation,
        temperature: g.temperature,
        tint: g.tint,
        contrast: g.contrast,
        saturation: g.saturation,
        lift: g.lift,
        gamma: g.gamma,
        gain: g.gain,
        lut_strength: g.lut_strength,
        vignette_intensity: g.vignette_intensity,
        vignette_smoothness: g.vignette_smoothness,
        chromatic_aberration: g.chromatic_aberration,
        grain_intensity: g.grain_intensity,
    }
}

/// A light color multiplied by its black-body temperature color when enabled.
pub fn light_color(color: Vec3, use_temperature: bool, temperature: f32) -> Vec3 {
    if use_temperature {
        color * kelvin_to_linear_rgb(temperature)
    } else {
        color
    }
}

/// The camera description of a camera entity, at its drawn transform (see
/// [`render_transform`]: a camera attached to a physics body follows the
/// body's interpolated pose).
pub fn camera_desc(world: &World, id: EntityId) -> Option<CameraDesc> {
    camera_desc_at(world, id, render_transform(world, id))
}

/// `true` if any entity carries an [`InterpolatedPose`], i.e. drawn
/// transforms may differ from global transforms.
fn has_interpolation(world: &World) -> bool {
    world
        .ecs()
        .query::<&InterpolatedPose>()
        .iter()
        .next()
        .is_some()
}

fn camera_desc_at(world: &World, id: EntityId, global: GlobalTransform) -> Option<CameraDesc> {
    let cam = *world.get::<Camera>(id)?;
    Some(shot_camera_desc(&global.to_transform(), &cam))
}

/// The view of camera settings `cam` placed at world transform `g` (a camera that is not an
/// entity: the editor's preview of a sequence's camera cuts and blends).
#[must_use]
pub fn shot_camera_desc(g: &Transform, cam: &Camera) -> CameraDesc {
    let view = Mat4::from_rotation_translation(g.rotation, g.translation).inverse();
    CameraDesc {
        view,
        position: g.translation,
        fov_y_radians: cam.fov_y_degrees.clamp(1.0, 179.0).to_radians(),
        near: cam.near.max(1e-4),
        far: cam.far.max(cam.near.max(1e-4) + 1e-3),
        ortho_half_height: cam.orthographic.then_some(cam.ortho_size),
        exposure_compensation: cam.exposure_compensation,
        grading: cam.override_grading.then(|| grading(&cam.grading)),
        depth_of_field: crate::render_effects::depth_of_field(&cam.depth_of_field),
    }
}

/// `camera` with the post-process volumes around it applied: unless the camera overrides
/// the grading itself, the volumes blend over the scene's grading at the camera position.
pub fn graded_camera(world: &World, settings: &SceneSettings, camera: CameraDesc) -> CameraDesc {
    if camera.grading.is_some() {
        return camera;
    }
    match crate::render_effects::volume_grading(
        world,
        &settings.environment.grading,
        camera.position,
    ) {
        Some(g) => CameraDesc {
            grading: Some(grading(&g)),
            ..camera
        },
        None => camera,
    }
}

/// The game camera (see [`active_camera`]) or a default view when the scene
/// has no camera.
pub fn game_camera(world: &World) -> CameraDesc {
    active_camera(world)
        .and_then(|id| camera_desc(world, id))
        .unwrap_or_else(|| {
            CameraDesc::look_at(
                Vec3::new(0.0, 4.0, 10.0),
                Vec3::ZERO,
                60f32.to_radians(),
                0.1,
                500.0,
            )
        })
}

/// Like [`game_camera`], but computes the camera's world transform from the
/// current local transforms ([`World::live_global_transform`]) instead of
/// the cached global transforms. Script bindings use it mid-frame: it is
/// O(hierarchy depth) where refreshing every cached transform is
/// O(entities).
pub fn live_game_camera(world: &World) -> CameraDesc {
    active_camera(world)
        .and_then(|id| camera_desc_at(world, id, world.live_global_transform(id)))
        .unwrap_or_else(|| game_camera(world))
}

/// A world-space ray through a view pixel. `pos` is relative to the view's
/// top-left corner and `size` is the view size (same units). Perspective rays
/// start at the eye; orthographic rays are parallel and start on the near
/// plane under the pixel.
pub fn screen_ray(camera: &CameraDesc, pos: Vec2, size: Vec2) -> (Vec3, Vec3) {
    let ndc = Vec2::new(
        pos.x / size.x.max(1.0) * 2.0 - 1.0,
        1.0 - pos.y / size.y.max(1.0) * 2.0,
    );
    let aspect = size.x.max(1.0) / size.y.max(1.0);
    let inv = (camera.projection(aspect) * camera.view).inverse();
    let through = inv.project_point3(ndc.extend(0.5));
    if camera.ortho_half_height.is_some() {
        // Reversed Z: depth 1 is the near plane.
        let near = inv.project_point3(ndc.extend(1.0));
        return (near, (through - near).normalize_or_zero());
    }
    (
        camera.position,
        (through - camera.position).normalize_or_zero(),
    )
}

/// Projects a world point to view pixels (top-left origin); `None` for
/// points behind the camera.
pub fn world_to_screen(camera: &CameraDesc, point: Vec3, size: Vec2) -> Option<Vec2> {
    let aspect = size.x.max(1.0) / size.y.max(1.0);
    let clip = camera.projection(aspect) * camera.view * point.extend(1.0);
    if clip.w <= 1e-5 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    Some(Vec2::new(
        (ndc.x + 1.0) * 0.5 * size.x,
        (1.0 - ndc.y) * 0.5 * size.y,
    ))
}

/// Builds the mesh of a primitive in the engine's canonical sizes (unit
/// cube, radius-0.5 sphere, 1×1 plane, radius-0.5/height-1 cylinder and
/// cone, radius-0.5/height-2 capsule, unit wedge).
pub fn primitive_mesh(p: Primitive) -> MeshData {
    match p {
        Primitive::Cube => MeshData::cube(1.0),
        Primitive::Sphere => MeshData::uv_sphere(0.5, 48, 24),
        Primitive::Plane => MeshData::plane(Vec2::ONE, 1),
        Primitive::Cylinder => MeshData::cylinder(0.5, 1.0, 40),
        Primitive::Capsule => MeshData::capsule(0.5, 2.0, 32, 12),
        Primitive::Cone => MeshData::cone(0.5, 1.0, 40),
        Primitive::Wedge => MeshData::wedge(Vec3::ONE),
    }
}

/// What [`SceneRenderer::extract_frame`] took from the world besides the renderer's own
/// buffers: enough to [prepare](SceneRenderer::prepare_extracted) the frame without it.
#[derive(Debug, Clone)]
pub struct ExtractedScene {
    /// The camera, with the scene's color grading applied.
    camera: CameraDesc,
    /// The primary sun.
    sun: Option<DirectionalLightDesc>,
    /// The environment's render settings.
    settings: RenderSettings,
}

/// A frame prepared by [`SceneRenderer::prepare`] or [`SceneRenderer::prepare_extracted`],
/// ready to [record](SceneRenderer::record).
#[derive(Debug)]
pub struct PreparedScene {
    /// The renderer's half; `None` when nothing is drawn (zero-sized target).
    frame: Option<ember_renderer::PreparedFrame>,
    /// The prepared target size.
    size: (u32, u32),
}

impl PreparedScene {
    /// The target size the frame was prepared for; record it into a view of this size.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
}

/// From this many skinned draws in a frame their joint palettes are computed on rayon's
/// thread pool (see `DeformFrame::pose`).
const PARALLEL_SKINS: usize = 64;

/// Renderables from which the extraction checks its draw cache on the thread pool.
const PARALLEL_CACHE_CHECK: usize = 512;

/// One skinned draw's joint palette, reserved during extraction and filled afterwards.
#[derive(Debug)]
struct SkinJob {
    /// First entry in `SceneRenderer::joint_matrices`.
    offset: usize,
    /// Number of entries (the skin's joints with an inverse bind matrix).
    count: usize,
    /// The entity with the `Skin` component.
    entity: EntityId,
    /// The mesh's world matrix as drawn.
    mesh_world: Mat4,
    model: Arc<ImportedModel>,
    /// The skin's index in `model.skins`.
    skin: usize,
    /// The ECS handles of the skin's joints, kept between frames (see
    /// [`DeformFrame::pose`]).
    handles: Vec<hecs::Entity>,
    /// No draw uses the slice any more (see [`DeformFrame::release`]): not posed.
    released: bool,
}

/// One morphed draw's weights, reserved during extraction: kept so a frame that keeps last
/// frame's reservations (see [`DeformFrame::keep`]) reads them again in place.
#[derive(Debug)]
struct MorphJob {
    /// First entry in `DeformFrame::morph_weights`.
    offset: usize,
    /// The entity whose `MorphWeights` override the asset's.
    entity: EntityId,
    model: Arc<ImportedModel>,
    /// The mesh node (its default weights, one per morph target).
    node: usize,
}

/// [`SkinJob`] index of a [`RetainedEntity`] without one.
const NO_SKIN_JOB: u32 = u32::MAX;

/// [`ember_animation::joint_palette_into`] in the renderer's layout: fills `out` with
/// `inverse(mesh_world) · joint_world(i) · inverse_bind[i]` as [`JointMatrix`]es (the top
/// three rows; a crowd's palette is written, read and uploaded every frame, and the bottom
/// row is always the same). Entries without a joint or bind matrix, non-finite ones, and
/// all of them when `mesh_world` is not invertible, are the identity. `joint_world` is
/// called once per joint, in order.
fn joint_palette_into(
    mesh_world: &Mat4,
    inverse_bind: &[Mat4],
    mut joint_world: impl FnMut(usize) -> Option<Mat4>,
    out: &mut [JointMatrix],
) {
    if !ember_animation::skin::is_invertible(mesh_world) {
        out.fill(JointMatrix::IDENTITY);
        return;
    }
    let to_mesh = mesh_world.inverse();
    for (i, slot) in out.iter_mut().enumerate() {
        let m = match (joint_world(i), inverse_bind.get(i)) {
            (Some(world), Some(bind)) => to_mesh * world * *bind,
            _ => Mat4::IDENTITY,
        };
        *slot = if m.is_finite() {
            JointMatrix::from_mat4(&m)
        } else {
            JointMatrix::IDENTITY
        };
    }
}

/// One entity to draw, as the extraction gathers it: id, mesh renderer, world matrix
/// (render pose), level of detail, whether it has a `Skin`, and its ECS handle.
type Renderable<'w> = (
    EntityId,
    &'w MeshRenderer,
    Mat4,
    Option<&'w Lod>,
    bool,
    hecs::Entity,
);

/// The joint palettes and morph weights of a frame's deformed draws: reserved per draw
/// during the extraction, the palettes filled after it, many skins at once.
///
/// An extraction that keeps its draws also keeps last frame's reservations
/// ([`Self::keep`]) instead of making them again one entity after the other: each draw's
/// `Deform` stays valid, the skins only get their mesh's new world matrix and the morph
/// weights are read again in place. Entities extracted again (edited, spawned) reserve
/// behind the kept ones, and the slices of those that were extracted again or stopped
/// being drawn are released: no longer posed, left in place until released slices make up
/// a quarter of the reservations, when they are all made again in order.
#[derive(Debug, Default)]
struct DeformFrame {
    /// The frame's joint palettes. The vector keeps its length between frames (only the
    /// first `joint_len` entries are this frame's, it is cut to that after the extraction)
    /// so reserving a skin's slice rewrites nothing: [`Self::pose`] fills every entry
    /// reserved.
    joint_matrices: Vec<JointMatrix>,
    /// Entries of `joint_matrices` reserved this frame.
    joint_len: usize,
    /// The skins whose slices of `joint_matrices` the extraction reserved and
    /// [`Self::pose`] fills (cleared every frame, capacity reused).
    skin_jobs: Vec<SkinJob>,
    /// The joint handles of each skin posed last frame, in job order: handed to this
    /// frame's [`SkinJob`]s and back (see [`Self::pose`]).
    skin_handles: Vec<(EntityId, Vec<hecs::Entity>)>,
    morph_weights: Vec<f32>,
    /// The morphed draws whose weights `morph_weights` holds.
    morph_jobs: Vec<MorphJob>,
    /// The reservations can be kept by the next extraction: none was made by a volatile
    /// entity, which reserves again every frame (kept frames would pile up its slices).
    reusable: bool,
    /// This extraction keeps last frame's reservations (see [`Self::keep`]).
    keeping: bool,
    /// Kept entities whose reservations were released since they were last all made.
    released: usize,
    /// While the levels of detail of one entity are reserved (see [`Self::share_skin`]):
    /// the entity, and the skin and palette slice its first skinned level reserved.
    sharing: Option<(EntityId, Option<SharedSkin>)>,
}

/// A skin's palette reserved for one level of detail and shared by its other levels
/// (see [`DeformFrame::share_skin`]).
#[derive(Debug)]
struct SharedSkin {
    model: Arc<ImportedModel>,
    skin: usize,
    joint_offset: u32,
    joint_count: u32,
}

impl DeformFrame {
    /// Makes the following reservations of `id` (`Some`) share one palette per skin: the
    /// levels of detail of a skinned entity bind the same skin, so one palette serves them
    /// all (captures draw other levels than the camera, see [`CachedLod`]). `None` ends it.
    fn share_skin(&mut self, id: Option<EntityId>) {
        self.sharing = id.map(|id| (id, None));
    }

    /// Forgets the reservations of the frame (keeping the buffers' capacity).
    fn reset(&mut self) {
        self.joint_len = 0;
        self.skin_jobs.clear();
        self.morph_weights.clear();
        self.morph_jobs.clear();
        self.keeping = false;
        self.reusable = true;
        self.released = 0;
    }

    /// Starts an extraction that keeps last frame's reservations if they can be kept
    /// (returns whether it does), else forgets them. Kept morph weights are read again
    /// from `world`; the skins' mesh matrices are set by [`Self::move_skin`].
    fn keep(&mut self, world: &World) -> bool {
        let reservations = self.skin_jobs.len() + self.morph_jobs.len();
        if !self.reusable || self.released > reservations / 4 + 4 {
            self.reset();
            return false;
        }
        self.keeping = true;
        for job in &self.morph_jobs {
            let Some(n) = job.model.nodes.get(job.node) else {
                continue;
            };
            let custom = world.get::<MorphWeights>(job.entity);
            let custom = custom.as_ref().map_or(&[][..], |w| w.0.as_slice());
            if let Some(out) = self
                .morph_weights
                .get_mut(job.offset..job.offset + n.weights.len())
            {
                for (i, w) in out.iter_mut().enumerate() {
                    *w = custom.get(i).copied().unwrap_or(n.weights[i]);
                }
            }
        }
        true
    }

    /// Gives a kept skin job its mesh's world matrix this frame.
    fn move_skin(&mut self, job: u32, mesh_world: Mat4) {
        if let Some(job) = self.skin_jobs.get_mut(job as usize) {
            job.mesh_world = mesh_world;
        }
    }

    /// Notes that an entity reserved deformation (`cached`: its draws are cached, so it
    /// can keep the reservation next frame). A volatile entity reserves again every
    /// frame, so the next extraction makes them all again instead of keeping them.
    fn note_reserved(&mut self, cached: bool) {
        if !cached {
            self.reusable = false;
        }
    }

    /// Releases a kept entity's reservations (its skin's job, [`NO_SKIN_JOB`] if none):
    /// it was extracted again or stopped being drawn, so no draw uses them any more.
    fn release(&mut self, skin_job: u32) {
        if !self.keeping {
            return;
        }
        if let Some(job) = self.skin_jobs.get_mut(skin_job as usize) {
            job.released = true;
        }
        self.released += 1;
    }

    /// The number of reservations made so far, to tell afterwards whether an entity made
    /// one (see [`Self::reserved_since`]).
    fn mark(&self) -> (usize, usize) {
        (self.skin_jobs.len(), self.morph_jobs.len())
    }

    /// Whether reservations were made since `mark`, and the index of the first skin job
    /// made since ([`NO_SKIN_JOB`] if none).
    fn reserved_since(&self, mark: (usize, usize)) -> (bool, u32) {
        let skinned = self.skin_jobs.len() > mark.0;
        let job = if skinned { mark.0 as u32 } else { NO_SKIN_JOB };
        (skinned || self.morph_jobs.len() > mark.1, job)
    }

    /// The skinning palette and morph weights of a glTF mesh entity, appended to the frame
    /// buffers (`skinned`: the entity has a `Skin`). `None` for rigid meshes.
    #[allow(clippy::too_many_arguments)]
    fn reserve(
        &mut self,
        world: &World,
        id: EntityId,
        skinned: bool,
        model: &Arc<ImportedModel>,
        node: usize,
        mesh_world: Mat4,
    ) -> Option<Deform> {
        let n = model.nodes.get(node)?;
        let mut deform = Deform {
            joint_offset: self.joint_len as u32,
            weight_offset: self.morph_weights.len() as u32,
            ..Deform::default()
        };
        let shared = match &self.sharing {
            Some((entity, Some(s)))
                if *entity == id && Arc::ptr_eq(&s.model, model) && n.skin == Some(s.skin) =>
            {
                Some((s.joint_offset, s.joint_count))
            }
            _ => None,
        };
        if let Some((offset, count)) = shared.filter(|_| skinned) {
            // Another level of the same entity reserved this skin's palette.
            deform.joint_offset = offset;
            deform.joint_count = count;
        } else if let Some(skin_index) = n.skin.filter(|&s| s < model.skins.len())
            && skinned
        {
            // The palette is computed after the extraction loop, many skins at once (see
            // `pose`); here only its slice of the buffer is reserved.
            // Joints the `Skin` component lacks stay in their bind pose.
            let skin = &model.skins[skin_index];
            let count = skin.joints.len().min(skin.inverse_bind_matrices.len());
            self.skin_jobs.push(SkinJob {
                offset: self.joint_len,
                count,
                entity: id,
                mesh_world,
                model: Arc::clone(model),
                skin: skin_index,
                // Handed over by `pose`.
                handles: Vec::new(),
                released: false,
            });
            self.joint_len += count;
            if self.joint_matrices.len() < self.joint_len {
                self.joint_matrices
                    .resize(self.joint_len, JointMatrix::IDENTITY);
            }
            deform.joint_count = count as u32;
            if let Some((entity, slot @ None)) = &mut self.sharing
                && *entity == id
            {
                *slot = Some(SharedSkin {
                    model: Arc::clone(model),
                    skin: skin_index,
                    joint_offset: deform.joint_offset,
                    joint_count: deform.joint_count,
                });
            }
        }
        if !n.weights.is_empty() {
            // One weight per morph target of the mesh: extra component values are ignored
            // (a scene file cannot make extraction arbitrarily expensive), missing ones are
            // the asset defaults.
            let targets = n.weights.len();
            let custom = world.get::<MorphWeights>(id);
            let custom = custom.as_ref().map_or(&[][..], |w| w.0.as_slice());
            let start = self.morph_weights.len();
            self.morph_weights
                .extend((0..targets).map(|i| custom.get(i).copied().unwrap_or(n.weights[i])));
            deform.weight_count = (self.morph_weights.len() - start) as u32;
            self.morph_jobs.push(MorphJob {
                offset: start,
                entity: id,
                model: Arc::clone(model),
                node,
            });
        }
        (deform.joint_count > 0 || deform.weight_count > 0).then_some(deform)
    }

    /// Fills the joint palettes reserved by [`Self::reserve`] this frame:
    /// `inverse(mesh_world) · joint_world · inverse_bind` per joint. Each skin reads only
    /// the world transforms of its own joints and writes only its own slice, so crowds
    /// (from [`PARALLEL_SKINS`] skins) are posed on rayon's thread pool with the same
    /// result as one after the other. The joints are read through one view of the world
    /// transforms and the ECS handles each skin keeps between frames (checked against the
    /// joint's id, looked up again when stale): 5000 skinned characters are 120,000
    /// joints a frame, and an id lookup each cost more than the matrix products.
    fn pose(&mut self, world: &World) {
        let _scope = ember_core::profiler::scope("extract: skin palettes");
        if self.skin_jobs.is_empty() {
            self.skin_handles.clear();
            return;
        }
        self.hand_over_handles();
        // Views, not per-entity gets: those take a dynamic borrow of the component column
        // each, which every thread of the pool would contend for.
        let globals = world.ecs().view::<(&Uid, &GlobalTransform)>();
        let skins = world.ecs().view::<&Skin>();
        let pose = |job: &mut SkinJob, out: &mut [JointMatrix]| {
            if job.released {
                // No draw reads it.
                return;
            }
            // The slice holds last frame's values: every entry is written.
            let joints = world.handle(job.entity).and_then(|e| skins.get(e));
            let (Some(skin), Some(joints)) = (job.model.skins.get(job.skin), joints) else {
                out.fill(JointMatrix::IDENTITY);
                return;
            };
            job.handles
                .resize(joints.joints.len(), hecs::Entity::DANGLING);
            let handles = &mut job.handles;
            // A joint without a world transform yet is drawn at the origin of the world, a
            // dead one in its bind pose (as `joint_palette` documents).
            joint_palette_into(
                &job.mesh_world,
                &skin.inverse_bind_matrices,
                |i| {
                    let joint = *joints.joints.get(i).filter(|e| e.is_valid())?;
                    let handle = handles.get_mut(i)?;
                    if let Some((uid, g)) = globals.get(*handle)
                        && uid.0 == joint
                    {
                        return Some(g.matrix());
                    }
                    *handle = world.handle(joint)?;
                    Some(
                        globals
                            .get(*handle)
                            .map_or(Mat4::IDENTITY, |(_, g)| g.matrix()),
                    )
                },
                out,
            );
        };
        // Carve the buffer into one slice per skin (the jobs are in buffer order).
        let mut slices: Vec<(&mut SkinJob, &mut [JointMatrix])> =
            Vec::with_capacity(self.skin_jobs.len());
        let mut rest: &mut [JointMatrix] = &mut self.joint_matrices;
        let mut at = 0;
        for job in &mut self.skin_jobs {
            let Some(skip) = job.offset.checked_sub(at) else {
                continue;
            };
            if skip + job.count > rest.len() {
                break;
            }
            let (offset, count) = (job.offset, job.count);
            let (mine, tail) = std::mem::take(&mut rest)[skip..].split_at_mut(count);
            slices.push((job, mine));
            rest = tail;
            at = offset + count;
        }
        if slices.len() >= PARALLEL_SKINS {
            use rayon::prelude::*;
            let chunk = slices
                .len()
                .div_ceil(rayon::current_num_threads().saturating_mul(4).max(1));
            slices.par_chunks_mut(chunk.max(1)).for_each(|part| {
                for (job, out) in part {
                    pose(job, out);
                }
            });
        } else {
            for (job, out) in &mut slices {
                pose(job, out);
            }
        }
        drop(slices);
        drop((globals, skins));
        // Hand the handles back; skins not posed this frame drop theirs.
        self.skin_handles.clear();
        self.skin_handles.extend(
            self.skin_jobs
                .iter_mut()
                .map(|job| (job.entity, std::mem::take(&mut job.handles))),
        );
    }

    /// Gives each of this frame's skin jobs the joint handles its entity's job had last
    /// frame. The jobs usually come in the same order (the same entities drawn again), so
    /// each takes the handles at its own position; from the first that does not, the rest
    /// are found by entity.
    fn hand_over_handles(&mut self) {
        let mut previous = self.skin_handles.iter_mut();
        let mut jobs = self.skin_jobs.iter_mut();
        for job in jobs.by_ref() {
            match previous.next() {
                Some((id, handles)) if *id == job.entity => job.handles = std::mem::take(handles),
                _ => {
                    let mut by_entity: IdMap<Vec<hecs::Entity>> = self
                        .skin_handles
                        .drain(..)
                        .filter(|(_, h)| !h.is_empty())
                        .collect();
                    job.handles = by_entity.remove(&job.entity).unwrap_or_default();
                    for job in jobs {
                        job.handles = by_entity.remove(&job.entity).unwrap_or_default();
                    }
                    return;
                }
            }
        }
    }
}

/// The mesh draws of the last extraction, kept so the next one of the same view redoes
/// only what changed: the entities the world's change log lists (with their subtrees,
/// whose world transforms and activation follow them) and the volatile ones (levels of
/// detail, deformed meshes, custom shaders), each rewritten in place. 20,000 resting
/// meshes then cost nothing to extract, and the renderer reuses everything it derived
/// from the draws that stayed (see [`ember_renderer::DrawChanges`]).
///
/// The list's layout changes in place too. An entity that stops being drawn (despawned,
/// hidden, deactivated) leaves a hole: its draws become [`hole`] draws, which the renderer
/// skips, and the range is kept free. One that starts being drawn, or now draws a
/// different number of primitives, takes a free range of exactly its size or is appended.
/// Entities spawned and despawned every frame (projectiles, effects) then reuse the same
/// slots, and the renderer prepares only their draws. Once holes make up more than a
/// quarter of the list, the next extraction is a full one, which packs the list again.
///
/// When the change log cannot tell what changed (a crowd's bones, more than half the
/// world, turn it stale every frame; a moved level root), the world's content log
/// ([`World::content_changes_since`]) usually can: only its entities (and the subtrees
/// of those whose edit reaches them) and the volatile ones are extracted again, and every
/// other kept entity only takes its new world matrix ([`Edits::Content`]). The list
/// stays kept, and with it everything the renderer derived from it.
#[derive(Debug)]
struct RetainedDraws {
    /// Where the next extraction reads the change log from (see
    /// [`World::changes_since_for_globals`]).
    cursor: ember_core::ChangeCursor,
    /// Where the next extraction reads the content log from (see
    /// [`World::content_changes_since`]).
    contents: ember_core::ContentCursor,
    /// The view the draws were extracted for.
    view: LodView,
    /// [`SceneRenderer::draw_epoch`] when they were extracted.
    epoch: u64,
    /// Every drawn entity in ascending id order, with its slice of the draws.
    entities: Vec<RetainedEntity>,
    /// The volatile entities ([`DrawKind::volatile`]), ascending.
    volatile: Vec<EntityId>,
    /// Number of mesh draws, holes included (the mesh particles' draws follow).
    mesh_draws: usize,
    /// Free ranges of [`hole`] draws by length: the first draw of each.
    holes: BTreeMap<u32, Vec<u32>>,
    /// Number of [`hole`] draws among the mesh draws.
    hole_draws: usize,
    /// Storage `entities` is merged into when entities start being drawn (kept for its
    /// capacity).
    spare: Vec<RetainedEntity>,
    /// The level-of-detail state of the [`DrawKind::Lod`] entities (see
    /// [`RetainedEntity::lod`]) and the free entries.
    lods: Vec<RetainedLod>,
    free_lods: Vec<u32>,
    /// What every [`RetainedLod`] was made under: the camera's projection
    /// ([`lod_camera_key`]) and [`SceneRenderer::lod_overrides_gen`]. A change makes them
    /// all again.
    lod_camera: Option<([u32; 2], u64)>,
}

impl RetainedDraws {
    /// Turns `draws[first..first + count]` into holes and keeps the range free.
    fn free(&mut self, draws: &mut [DrawItem], changed: &mut Vec<u32>, first: u32, count: u32) {
        if count == 0 {
            return;
        }
        let hole = hole();
        for i in first..first + count {
            draws[i as usize] = hole;
            changed.push(i);
        }
        self.holes.entry(count).or_default().push(first);
        self.hole_draws += count as usize;
    }

    /// Takes a free range of exactly `count` draws, if there is one.
    fn take_hole(&mut self, count: u32) -> Option<u32> {
        let ranges = self.holes.get_mut(&count)?;
        let first = ranges.pop()?;
        if ranges.is_empty() {
            self.holes.remove(&count);
        }
        self.hole_draws -= count as usize;
        Some(first)
    }

    /// Frees the [`RetainedLod`] of `entity` (an entity extracted again or removed).
    fn forget_lod(&mut self, entity: &mut RetainedEntity) {
        if entity.lod != NO_LOD {
            self.free_lods.push(entity.lod);
            entity.lod = NO_LOD;
        }
    }

    /// Whether holes make up enough of the list that a full extraction should pack it.
    fn fragmented(&self) -> bool {
        self.hole_draws > (self.mesh_draws - self.hole_draws) / 4 + 64
    }
}

/// The meshes `draws` draws. A frame that keeps the last frame's draws never asks the
/// mesh caches (generated, editable, painted) for those meshes again, so their sweeps
/// count the meshes still on screen as used through this set instead of freeing (and
/// then uploading again) everything that has not moved.
fn drawn_meshes(draws: &[DrawItem]) -> HashSet<MeshHandle> {
    draws
        .iter()
        .map(|d| d.mesh)
        .filter(|&m| m != MeshHandle::NONE)
        .collect()
}

/// The draw a removed entity's draws are replaced with while their range is free (see
/// [`RetainedDraws`]): its mesh never resolves, so the renderer skips it.
fn hole() -> DrawItem {
    DrawItem {
        mesh: MeshHandle::NONE,
        material: MaterialParams::default(),
        transform: Mat4::IDENTITY,
        cast_shadows: false,
        single_sided_shadows: false,
        decal_layers: 0,
        deform: None,
        fade: 0.0,
        lod: DrawLod::ALL,
        lightmap: None,
    }
}

/// [`RetainedEntity::count`] of an entity removed from the list during an extraction.
const REMOVED: u32 = u32::MAX;

/// What an incremental extraction learned changed since the last one (see
/// [`SceneRenderer::redo_entities`]).
#[derive(Clone, Copy, Debug)]
enum Edits<'a> {
    /// The change log's entities (ascending): only these, the subtrees that follow them
    /// and the volatile entities may have changed.
    Logged(&'a [EntityId]),
    /// The change log cannot tell (a crowd's bones moved): any world transform may have
    /// changed, anything else only for the content log's entities.
    Content(&'a ember_core::ContentChanges),
}

/// How an incremental extraction went (see [`SceneRenderer::extract_changes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Redo {
    /// The retained draws are this frame's.
    Done,
    /// Declined before changing anything: most of the world changed.
    TooMany,
    /// Done, but holes make up too much of the list: a full extraction packs it.
    Fragmented,
}

/// The index of the entity `id` in `entities` (ascending ids), searched from `from` on
/// with growing steps: walking a sorted list of ids through the entities costs
/// O(log distance) per id, so a few ids among many entities and many ids among as many
/// both cost little.
fn gallop(entities: &[RetainedEntity], from: usize, id: EntityId) -> Option<usize> {
    let rest = entities.get(from..)?;
    let mut end = 1;
    while end < rest.len() && rest[end - 1].id < id {
        end = (end * 2).min(rest.len());
    }
    let start = end / 2;
    let end = end.min(rest.len());
    rest[start..end]
        .binary_search_by_key(&id, |e| e.id)
        .ok()
        .map(|i| from + start + i)
}

/// Merges `added` (ascending ids, none of them in `entities`) into `entities` (ascending
/// ids) through `spare`, which keeps its capacity between frames.
fn merge_by_id(
    entities: &mut Vec<RetainedEntity>,
    added: &[RetainedEntity],
    spare: &mut Vec<RetainedEntity>,
) {
    spare.clear();
    spare.reserve(entities.len() + added.len());
    let (mut a, mut b) = (entities.iter().peekable(), added.iter().peekable());
    loop {
        let next = match (a.peek(), b.peek()) {
            (Some(x), Some(y)) if x.id < y.id => a.next(),
            (Some(_), Some(_)) | (None, Some(_)) => b.next(),
            (Some(_), None) => a.next(),
            (None, None) => break,
        };
        spare.extend(next);
    }
    std::mem::swap(entities, spare);
}

/// One entity of [`RetainedDraws`]: its draws are `draws[first..first + count]`.
#[derive(Clone, Copy, Debug)]
struct RetainedEntity {
    id: EntityId,
    first: u32,
    count: u32,
    /// Its ECS handle when it was extracted (checked against its id before use).
    handle: hecs::Entity,
    /// How its draws are made again (see [`SceneRenderer::extract_renderable`]).
    kind: DrawKind,
    /// Its skin's [`SkinJob`] in the frame's deformation ([`NO_SKIN_JOB`]: none).
    skin_job: u32,
    /// [`DrawKind::Lod`]: its entry in [`RetainedDraws::lods`] ([`NO_LOD`]: none yet).
    lod: u32,
}

/// [`RetainedEntity::lod`] of an entity whose level of detail has no [`RetainedLod`].
const NO_LOD: u32 = u32::MAX;

/// How the camera's level of detail of a retained [`DrawKind::Lod`] entity was last
/// chosen, so that frames can skip choosing it again.
///
/// The choice depends on the camera through its projection and its distance to the
/// entity's bounding sphere only, and stands while that distance stays within the
/// interval where [`Lod::select`] keeps it ([`crate::lod::choice_slack`]). So while the
/// entity stays put, no cross-fade runs and the camera keeps its projection and stays
/// within `slack` of `eye`, the choice, its draws and the hysteresis memory hold: a level
/// full of such entities costs a distance test each per frame, not a selection with its
/// cache and memory lookups (0.10 µs per entity, more under load).
#[derive(Clone, Copy, Debug)]
struct RetainedLod {
    /// The entity's world transform the choice was made with.
    transform: Mat4,
    /// The camera position it was made from.
    eye: Vec3,
    /// How far the camera may move from `eye` before it must be made again (0: every
    /// frame, e.g. while cross-fading or overridden by the editor).
    slack: f32,
}

impl RetainedLod {
    /// Whether the choice stands for a camera at `eye` (same projection, overrides and
    /// entity transform: see [`RetainedDraws::lod_camera`]).
    #[inline]
    fn stands(&self, eye: Vec3) -> bool {
        eye.distance_squared(self.eye) < self.slack * self.slack
    }
}

/// How an entity's draws are made again by the next extraction (see [`RetainedDraws`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrawKind {
    /// Cached rigid draws: only their world matrix follows the entity while its content
    /// (mesh renderer, activation) stays.
    Rigid,
    /// Cached deformed draws: their world matrix and deformation (reserved every frame)
    /// follow the entity.
    Deformed,
    /// Cached draws of every level of detail of a rigid entity with a [`Lod`] (see
    /// [`CachedLod`]): every frame the camera's choice of level (and cross-fade) is made
    /// again and marks its draws as the main view's, and the capture ranges follow the
    /// entity.
    Lod,
    /// Resolved again every frame: levels of detail of deformed meshes (they follow the
    /// camera) and custom shaders (never cached).
    Volatile,
}

impl DrawKind {
    /// Extracted again every frame even when the entity is not edited.
    fn volatile(self) -> bool {
        self != Self::Rigid
    }
}

/// How the extracted draws differ from the previous extraction's, for the renderer (see
/// [`ember_renderer::DrawChanges`]).
#[derive(Debug, Default)]
struct DrawDelta {
    revision: u64,
    base: Option<u64>,
    kept: u32,
    changed: Vec<u32>,
    /// Mesh draws appended behind the kept ones (for [`SceneRenderer::reextracted_draws`]).
    added: usize,
}

impl DrawDelta {
    /// The delta as the renderer takes it.
    fn changes(&self) -> ember_renderer::DrawChanges<'_> {
        ember_renderer::DrawChanges {
            revision: self.revision,
            base: self.base,
            kept: self.kept,
            changed: &self.changed,
        }
    }
}

/// Renders worlds through a [`Renderer`] with asset caching.
pub struct SceneRenderer {
    /// The underlying renderer.
    pub renderer: Renderer,
    primitives: HashMap<Primitive, MeshHandle>,
    /// GPU meshes of the scene's editable meshes (see `editable_meshes`).
    editable_meshes: editable_meshes::EditableCache,
    /// GPU meshes of the meshes scripts generate (see `generated_meshes`).
    generated_meshes: generated_meshes::GeneratedCache,
    /// Generated mesh versions uploaded so far (see `generated_meshes`).
    generated_uploads: u64,
    /// GPU meshes of vertex-painted instances (see `painted_meshes`).
    painted: painted_meshes::PaintedCache,
    models: HashMap<String, CachedModel>,
    textures: HashMap<(String, TextureUse), CachedTexture>,
    environment: Option<EnvironmentKey>,
    environment_files: FileTimes,
    /// An environment HDRI decoded ahead of time by an asynchronous scene
    /// load, used (once) when that scene's environment is set up.
    predecoded_environment: Option<(String, Box<ember_renderer::image_data::RgbaF32Image>)>,
    world_generation: Option<u64>,
    last_poll: Option<Instant>,
    reloaded: Vec<String>,
    /// Parsed `.material.ron` assets by normalized path, with the file time they were read at.
    material_assets: HashMap<String, CachedMaterial>,
    /// Unsaved material asset values by normalized path (see
    /// [`SceneRenderer::set_material_drafts`]).
    material_drafts: BTreeMap<String, Material>,
    /// Path and input of the color LUT currently uploaded (`Some((None, _))`: no LUT).
    lut: Option<(Option<String>, ColorLutInput)>,
    /// Modification time of the uploaded LUT file.
    lut_files: FileTimes,
    debug_view: DebugView,
    /// Irradiance volumes light the frames (an editor view switches them off to compare).
    baked_gi: bool,
    /// The scene's loaded lightmaps (`render/lightmaps.rs`).
    lightmap: lightmaps::LightmapState,
    last_render: Option<Instant>,
    errors: Vec<String>,
    draws: Vec<DrawItem>,
    point_lights: Vec<PointLightDesc>,
    spot_lights: Vec<SpotLightDesc>,
    directional_lights: Vec<DirectionalLightDesc>,
    lines: Vec<RDebugLine>,
    /// Depth-tested overlay triangles the host set ([`Self::set_overlay_triangles`]).
    triangles: Vec<ember_renderer::DebugTriangle>,
    /// Per renderable of the extraction, whether its cached draws are valid (kept for its
    /// capacity).
    cache_hits: Vec<bool>,
    /// The frame's joint palettes and morph weights.
    deform_frame: DeformFrame,
    /// This frame's projected decals (see [`crate::decals`]).
    decals: Vec<ember_renderer::DecalDesc>,
    /// This frame's particle billboards.
    particles: crate::particles::ParticleExtraction,
    /// Reused buffers of the lights particles carry.
    particle_lights: crate::particles::ParticleLightExtraction,
    /// This frame's mesh particles (drawn through [`Self::draws`]).
    mesh_particles: crate::particle_meshes::MeshExtraction,
    /// This frame's mesh particle batches (over `mesh_particles.instances`).
    instance_batches: Vec<ember_renderer::InstanceBatch>,
    /// This frame's particle trails.
    trails: crate::particle_trails::TrailExtraction,
    /// Level-of-detail hysteresis memory per view: the live view ([`Self::render`]) and
    /// offscreen captures ([`Self::render_to_rgba`]) remember separately, so a screenshot
    /// from another camera does not leave the viewport on a wrong level.
    lod_views: [LodMemory; 2],
    /// The view of the last extraction (the one [`Self::lod_choice`] reports).
    lod_view: LodView,
    /// Editor previews: entities that always draw one level (see
    /// [`Self::set_lod_overrides`]).
    lod_overrides: BTreeMap<EntityId, u32>,
    /// Bumped whenever `lod_overrides` change (retained choices made under others are
    /// made again, see [`RetainedLod`]).
    lod_overrides_gen: u64,
    /// The entities an incremental extraction extracted again the slow way: their
    /// hysteresis memory is replaced by this frame's (see [`LodMemory`]).
    lod_redone: Vec<EntityId>,
    /// Fixed time step of level-of-detail cross-fades (see [`Self::set_lod_fade_step`]);
    /// `None` uses the time between live frames.
    lod_fade_step: Option<f32>,
    /// When the last live view was extracted (the clock of cross-fades).
    lod_clock: Option<Instant>,
    /// Seconds cross-fades advance this extraction (0 offscreen).
    lod_dt: f32,
    /// Particle texture handles by path, so a textured emitter costs no key allocation per
    /// frame; cleared whenever a cached texture is dropped.
    particle_textures: HashMap<String, Option<TextureHandle>>,
    /// The generated built-in particle textures (`builtin:<id>`), made on first use and
    /// kept for the renderer's life (indexed like [`BuiltinParticleTexture::ALL`]).
    builtin_particle_textures: [Option<TextureHandle>; BuiltinParticleTexture::ALL.len()],
    hud: HudRenderer,
    /// Reflection probe captures (see [`crate::render_effects::ProbeCache`]).
    probes: crate::render_effects::ProbeCache,
    /// Custom material shaders (see [`crate::material_shaders`]).
    shaders: crate::material_shaders::ShaderCache,
    /// Seconds of rendering, the clock of animated custom shaders (`input.time`); wraps at
    /// [`SHADER_TIME_WRAP`] to keep its precision.
    time: f32,
    /// Baked irradiance volumes and area lights (see
    /// [`crate::render_lighting::LightingCache`]).
    lighting: crate::render_lighting::LightingCache,
    /// The editor's local view ([`Self::set_isolation`]): live frames draw only these
    /// entities.
    isolation: Option<Arc<IdSet>>,
    /// The world's change cursor at the last live extraction: a new one means the scene
    /// was edited, which restarts the renderer's settling ([`Self::settling`]).
    settle_cursor: Option<ember_core::ChangeCursor>,
    /// The lighting scenario of the last live extraction (`Some(None)`: none active): when
    /// another one takes over, every reflection probe recaptures, the static ones too.
    scenario: Option<Option<String>>,
    /// IES profiles and cookies of the lights.
    light_textures: crate::light_textures::LightTextureCache,
    /// The irradiance bake in progress (see [`Self::step_irradiance_bake`]).
    baker: crate::render_lighting::IrradianceBaker,
    /// Resolved draws of static mesh renderers by entity (see [`CachedDraws`]).
    draw_cache: IdMap<CachedDraws>,
    /// Bumped whenever a cached asset is dropped or replaced: cached draws from an older
    /// epoch may reference it and are resolved again.
    draw_epoch: u64,
    /// Extractions so far (marks the cache entries still in use).
    extract_count: u64,
    /// The last extraction's mesh draws, kept for the next one (see [`RetainedDraws`]).
    retained: Option<RetainedDraws>,
    /// How this extraction's draws differ from the last one's.
    delta: DrawDelta,
    /// Background model loading, when the host turned it on (see [`model_loads`]).
    background: Option<model_loads::BackgroundModels>,
}

/// The draws a mesh renderer resolved to (meshes and complete material parameters, without
/// the transform), reused while the component and every asset cache stay unchanged.
/// Resolving means material layering, asset lookups by path and texture handle lookups for
/// each primitive, which for a level of hundreds of static props (or a crowd of a thousand
/// skinned characters) cost more than the rest of the frame's CPU work; a component
/// comparison is much cheaper, and large scenes compare on the thread pool. Skinned and
/// morphed meshes are cached without their deformation, which is reserved again every frame
/// from the current `Skin` and `MorphWeights`. Entities whose draws can change on their own
/// are never cached: levels of detail (camera distance) and custom shaders (the GPU reports
/// compile errors later).
#[derive(Debug)]
struct CachedDraws {
    mesh_renderer: MeshRenderer,
    /// The model node whose skin or morph targets deform the draws (see
    /// [`SceneRenderer::deformation`]); `None` for rigid meshes.
    deform: Option<(Arc<ImportedModel>, usize)>,
    epoch: u64,
    /// [`SceneRenderer::extract_count`] of the last extraction that drew them (marked
    /// while the cache is checked on the thread pool).
    last_used: AtomicU64,
    items: Vec<DrawItem>,
    /// For an entity with a [`Lod`]: which levels the items draw ([`DrawKind::Lod`]).
    lod: Option<CachedLod>,
}

impl CachedDraws {
    /// Whether these draws were made for an entity with this mesh renderer and level of
    /// detail (and still hold: same asset epoch). The mesh renderer's fade does not
    /// count: copies of the draws take the current one (a script cross-fading meshes
    /// changes it every frame).
    fn made_for(&self, epoch: u64, mr: &MeshRenderer, lod: Option<&Lod>) -> bool {
        self.epoch == epoch
            && self.mesh_renderer.same_except_fade(mr)
            && self.lod.as_ref().map(|l| &l.component) == lod
    }
}

/// The levels of detail of cached draws ([`DrawKind::Lod`]).
///
/// Captures (reflection probe faces, irradiance bakes and surface captures) see the scene
/// from elsewhere than the camera, so a rigid entity with a [`Lod`] draws *every* level: the
/// camera's choice as the main view's draws, the others for captures only, each with the
/// distances from a capture point at which it is drawn ([`ember_renderer::DrawLod`], from
/// [`Lod::capture_range`]). The draws of all levels are resolved once and cached; a frame
/// only chooses the camera's level again and rewrites the views, fades and capture ranges of
/// the draws, so a level full of such entities costs about what rigid draws cost.
#[derive(Debug)]
struct CachedLod {
    /// The component the draws were made for.
    component: Lod,
    /// LOD 0's mesh-space bounds (the entity is measured with them).
    bounds: Aabb,
    /// The draws of each distinct mesh, finest first (levels whose mesh is missing draw
    /// the next finer one, so a span can cover several levels).
    spans: Vec<LodSpan>,
}

/// Draws of [`CachedLod`] that draw the same mesh for levels `finest..=coarsest`: items
/// `first..first + count` of the cached draws.
#[derive(Clone, Copy, Debug)]
struct LodSpan {
    finest: usize,
    coarsest: usize,
    first: u32,
    count: u32,
}

impl CachedLod {
    /// The span drawing `choice` (`None`: culled).
    fn span_of(&self, choice: LodChoice) -> Option<usize> {
        let LodChoice::Level(level) = choice else {
            return None;
        };
        // A level past the last span (its node is gone) draws the coarsest that exists.
        self.spans
            .iter()
            .position(|s| s.finest <= level && level <= s.coarsest)
            .or_else(|| self.spans.len().checked_sub(1))
    }

    /// The draws of all levels, for this frame: `transform` places them, the camera's
    /// `choice` (and the level `fade` fades out from) are the main view's, the others are
    /// drawn by captures only, each within its distances from a capture point. Indices of
    /// draws that change (offset by `base`) are pushed to `changed`.
    fn place(
        &self,
        draws: &mut [DrawItem],
        transform: Mat4,
        (choice, fade): (LodChoice, Option<crate::lod::LodFade>),
        base: usize,
        mut changed: Option<&mut Vec<u32>>,
    ) {
        let (center, radius) = crate::lod::bounding_sphere(&self.bounds, &transform);
        let new = self.span_of(choice);
        let old = fade.and_then(|f| self.span_of(f.from));
        // A fade between two levels that draw the same mesh is no fade.
        let (fade_in, fade_out) = fade
            .filter(|_| new != old)
            .map_or((0.0, 0.0), |f| f.fades());
        for (s, span) in self.spans.iter().enumerate() {
            // Consecutive levels' ranges meet: the span's is their union.
            let (mut near, mut far) = (f32::INFINITY, f32::NEG_INFINITY);
            for level in span.finest..=span.coarsest {
                let (n, f) = self.component.capture_range(level, radius);
                if n < f {
                    near = near.min(n);
                    far = far.max(f);
                }
            }
            if near >= far {
                (near, far) = (f32::INFINITY, f32::INFINITY);
            }
            let lod = DrawLod {
                main: Some(s) == new || (Some(s) == old && fade_out != 0.0),
                center,
                near,
                far,
            };
            let fade = if Some(s) == new {
                fade_in
            } else if Some(s) == old {
                fade_out
            } else {
                0.0
            };
            let range = span.first as usize..(span.first + span.count) as usize;
            for (k, draw) in draws[range.clone()].iter_mut().enumerate() {
                if draw.transform != transform || draw.lod != lod || draw.fade != fade {
                    draw.transform = transform;
                    draw.lod = lod;
                    draw.fade = fade;
                    if let Some(changed) = changed.as_deref_mut() {
                        changed.push((base + range.start + k) as u32);
                    }
                }
            }
        }
    }

    /// Number of draws (of all levels).
    fn draw_count(&self) -> u32 {
        self.spans.iter().map(|s| s.count).sum()
    }
}

/// From this many draws a frame of cached draws is copied on rayon's thread pool (see
/// [`fill_draws`]).
const PARALLEL_FILL: usize = 1024;

/// One entity's cached draws as a frame draws them: copied to `first` onwards with the
/// entity's world matrix and deformation.
#[derive(Debug)]
struct CachedFill<'a> {
    first: usize,
    items: &'a [DrawItem],
    transform: Mat4,
    deform: Option<Deform>,
    /// The mesh renderer's current fade (`None`: levels of detail, whose fades are
    /// placed after the copy).
    fade: Option<f32>,
}

/// Replaces `draws` with the draws of `fills` (`owners`: the fill of each draw). Each draw
/// is a copy of a cached one (480 bytes) with its own matrix: thousands of them are copied
/// on the thread pool, straight into the list.
fn fill_draws(draws: &mut Vec<DrawItem>, fills: &[CachedFill<'_>], owners: &[u32]) {
    let draw = |i: usize| {
        let fill = &fills[owners[i] as usize];
        let item = &fill.items[i - fill.first];
        DrawItem {
            transform: fill.transform,
            deform: fill.deform,
            fade: fill.fade.unwrap_or(item.fade),
            ..*item
        }
    };
    if owners.len() >= PARALLEL_FILL {
        use rayon::prelude::*;
        (0..owners.len())
            .into_par_iter()
            .map(draw)
            .collect_into_vec(draws);
    } else {
        draws.clear();
        draws.extend((0..owners.len()).map(draw));
    }
}

/// Period of the custom-shader clock (seconds): long enough that a wrap is rare, short
/// enough that `f32` keeps sub-millisecond precision.
pub const SHADER_TIME_WRAP: f32 = 4096.0;

/// Level of detail drawn per entity by a view's last frame (hysteresis) with its
/// cross-fade, and this frame's: a full extraction chooses every entity's level into
/// `next`, which then replaces `choices`; an incremental one chooses only those whose
/// choice could have changed (see [`RetainedLod`]) and merges them into `choices`.
#[derive(Debug, Default)]
struct LodMemory {
    choices: IdMap<(LodChoice, Option<crate::lod::LodFade>)>,
    next: IdMap<(LodChoice, Option<crate::lod::LodFade>)>,
}

/// What choosing a level of detail needs besides the hysteresis memory (borrowed from the
/// [`SceneRenderer`] next to its draw cache, see [`LodSelector::select`]).
#[derive(Clone, Copy, Debug)]
struct LodSelector<'a> {
    /// The view extracted.
    view: LodView,
    /// Levels the editor previews (see [`SceneRenderer::set_lod_overrides`]).
    overrides: &'a BTreeMap<EntityId, u32>,
    /// Time the live view's cross-fades advance by.
    dt: f32,
}

impl LodSelector<'_> {
    /// What a [`Lod`] draws this frame for `camera`, with hysteresis against the previous
    /// frame's choice of the same view (an editor preview override wins), and the live
    /// view's cross-fade from an earlier choice. `bounds` (LOD 0's, mesh space, under
    /// `transform`) measure the entity; without them (not loaded yet) it keeps full detail.
    fn select(
        &self,
        memories: &mut [LodMemory; 2],
        camera: &CameraDesc,
        id: EntityId,
        lod: &Lod,
        bounds: Option<Aabb>,
        transform: &Mat4,
    ) -> (LodChoice, Option<crate::lod::LodFade>) {
        self.select_again(memories, camera, id, lod, bounds, transform)
            .0
    }

    /// [`Self::select`], and whether the choice is the previous frame's with no fade in
    /// progress (the draws placed for that frame still hold, unless the entity moved).
    fn select_again(
        &self,
        memories: &mut [LodMemory; 2],
        camera: &CameraDesc,
        id: EntityId,
        lod: &Lod,
        bounds: Option<Aabb>,
        transform: &Mat4,
    ) -> ((LodChoice, Option<crate::lod::LodFade>), bool) {
        let memory = &mut memories[self.view as usize];
        let previous = memory.choices.get(&id).copied();
        let overridden = self.overrides.get(&id).copied();
        let choice = if let Some(level) = overridden {
            LodChoice::Level((level as usize).min(lod.level_count()))
        } else {
            let (size, distance) = match bounds {
                Some(bounds) => {
                    let (centre, radius) = crate::lod::bounding_sphere(&bounds, transform);
                    crate::lod::screen_size(camera, centre, radius)
                }
                None => (f32::INFINITY, 0.0),
            };
            lod.select(size, distance, previous.map(|(c, _)| c))
        };
        // Editor previews and offscreen captures switch instantly.
        let fade = (self.view == LodView::Live && overridden.is_none())
            .then(|| crate::lod::advance_fade(previous, choice, lod.fade_time_clamped(), self.dt))
            .flatten();
        memory.next.insert(id, (choice, fade));
        let same = fade.is_none() && previous == Some((choice, None));
        ((choice, fade), same)
    }
}

/// What the levels of detail chosen for a camera depend on besides its position: its
/// field of view or orthographic extent (see [`crate::lod::screen_size`]).
fn lod_camera_key(camera: &CameraDesc) -> [u32; 2] {
    [
        camera.fov_y_radians.to_bits(),
        camera.ortho_half_extent().map_or(u32::MAX, f32::to_bits),
    ]
}

/// Which hysteresis memory an extraction uses (see `SceneRenderer::lod_views`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LodView {
    Live = 0,
    Offscreen = 1,
}

impl std::fmt::Debug for SceneRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SceneRenderer")
            .field("models", &self.models.len())
            .field("textures", &self.textures.len())
            .field("environment", &self.environment)
            .field("material_assets", &self.material_assets.len())
            .field("debug_view", &self.debug_view)
            .finish_non_exhaustive()
    }
}

/// A cached material asset (`None` when it failed to load; the error was reported).
#[derive(Debug, Clone)]
struct CachedMaterial {
    material: Option<Material>,
    /// Every file the material was read from (its own and its parents', see
    /// `ember_core::material_instance`) with its modification time then.
    files: Vec<(String, Option<SystemTime>)>,
}

impl SceneRenderer {
    /// Creates a renderer writing to targets of `format`.
    pub fn new(
        ctx: &GpuContext,
        format: ember_renderer::wgpu::TextureFormat,
    ) -> Result<Self, RenderError> {
        Ok(Self {
            renderer: Renderer::new(ctx, format)?,
            primitives: HashMap::new(),
            editable_meshes: HashMap::new(),
            generated_meshes: HashMap::new(),
            generated_uploads: 0,
            painted: painted_meshes::PaintedCache::default(),
            models: HashMap::new(),
            textures: HashMap::new(),
            environment: None,
            environment_files: Vec::new(),
            predecoded_environment: None,
            world_generation: None,
            last_poll: None,
            reloaded: Vec::new(),
            material_assets: HashMap::new(),
            material_drafts: BTreeMap::new(),
            lut: None,
            lut_files: Vec::new(),
            debug_view: DebugView::Lit,
            baked_gi: true,
            lightmap: lightmaps::LightmapState::default(),
            last_render: None,
            errors: Vec::new(),
            draws: Vec::new(),
            point_lights: Vec::new(),
            spot_lights: Vec::new(),
            directional_lights: Vec::new(),
            lines: Vec::new(),
            triangles: Vec::new(),
            cache_hits: Vec::new(),
            deform_frame: DeformFrame::default(),
            decals: Vec::new(),
            particles: crate::particles::ParticleExtraction::default(),
            particle_lights: crate::particles::ParticleLightExtraction::default(),
            mesh_particles: crate::particle_meshes::MeshExtraction::default(),
            instance_batches: Vec::new(),
            trails: crate::particle_trails::TrailExtraction::default(),
            lod_views: Default::default(),
            lod_view: LodView::Live,
            lod_overrides: BTreeMap::new(),
            lod_overrides_gen: 0,
            lod_redone: Vec::new(),
            lod_fade_step: None,
            lod_clock: None,
            lod_dt: 0.0,
            particle_textures: HashMap::new(),
            builtin_particle_textures: [None; BuiltinParticleTexture::ALL.len()],
            hud: HudRenderer::new(),
            probes: crate::render_effects::ProbeCache::default(),
            shaders: crate::material_shaders::ShaderCache::default(),
            time: 0.0,
            lighting: crate::render_lighting::LightingCache::default(),
            settle_cursor: None,
            scenario: None,
            isolation: None,
            light_textures: crate::light_textures::LightTextureCache::default(),
            baker: crate::render_lighting::IrradianceBaker::default(),
            draw_cache: IdMap::default(),
            draw_epoch: 0,
            extract_count: 0,
            retained: None,
            delta: DrawDelta::default(),
            background: None,
        })
    }

    /// How many draws the last extraction changed: `None` when it extracted every mesh
    /// renderer, else the draws that differ among those of the entities it extracted
    /// again (edited since the extraction before, or volatile: levels of detail, deformed
    /// meshes, custom shaders), the draws of entities that stopped being drawn (now holes)
    /// and those of entities that started (in holes or appended); it kept the others.
    /// For tests and diagnostics.
    pub fn reextracted_draws(&self) -> Option<usize> {
        self.delta
            .base
            .map(|_| self.delta.changed.len() + self.delta.added)
    }

    /// The length of the retained mesh draw list and how many of its draws are holes left
    /// by entities that stopped being drawn (see `RetainedDraws`); `None` before the first
    /// extraction. For tests and diagnostics.
    pub fn retained_draw_slots(&self) -> Option<(usize, usize)> {
        self.retained.as_ref().map(|r| (r.mesh_draws, r.hole_draws))
    }

    /// The color format this renderer draws into (must match the target).
    pub fn output_format(&self) -> ember_renderer::wgpu::TextureFormat {
        self.renderer.output_format()
    }

    /// Asset errors encountered since the last call (each reported once).
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    /// Drops every cached asset so it reloads from its file on next use.
    /// The environment is reloaded on the next frame.
    pub fn clear_asset_cache(&mut self) {
        let models: Vec<String> = self.models.keys().cloned().collect();
        for path in models {
            self.drop_model(&path);
        }
        for path in self.background_paths() {
            self.forget_background(&path);
        }
        let textures: Vec<(String, TextureUse)> = self.textures.keys().cloned().collect();
        for key in textures {
            self.drop_texture(&key);
        }
        self.environment = None;
        self.material_assets.clear();
        self.draw_epoch += 1;
        self.lut = None;
        self.shaders.clear(&mut self.renderer);
        self.lighting.clear(&mut self.renderer);
    }

    fn drop_model(&mut self, path: &str) {
        self.draw_epoch += 1;
        self.forget_painted_model(path);
        if let Some(cached) = self.models.remove(path) {
            self.destroy_model(cached.model);
        }
    }

    /// Frees the GPU resources of a model that is no longer cached.
    fn destroy_model(&mut self, model: Option<Arc<ImportedModel>>) {
        if let Some(model) = model {
            for m in &model.meshes {
                self.renderer.destroy_mesh(*m);
            }
            for t in &model.textures {
                self.renderer.destroy_texture(*t);
            }
        }
    }

    fn drop_texture(&mut self, key: &(String, TextureUse)) {
        self.draw_epoch += 1;
        self.particle_textures.clear();
        self.forget_compression(key);
        if let Some(t) = self.textures.remove(key).and_then(|c| c.texture) {
            self.renderer.destroy_texture(t);
        }
    }

    /// Shows `pixels` (RGBA8, `width` × `height`) as the texture asset `path` wherever it
    /// is drawn, until the file changes on disk: the editor's texture painting shows a
    /// stroke live and saves the file when the stroke ends. A texture nothing draws yet is
    /// left alone (it loads from the file when first used). Returns whether a drawn texture
    /// was replaced.
    ///
    /// # Errors
    /// The pixels do not match the size, or the upload failed.
    pub fn preview_texture(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        path: &str,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<bool, String> {
        if pixels.len() != width as usize * height as usize * 4 || width == 0 || height == 0 {
            return Err(format!(
                "{path}: preview pixels do not match {width}×{height}"
            ));
        }
        let keys: Vec<(String, TextureUse)> = self
            .textures
            .keys()
            .filter(|k| k.0 == path)
            .cloned()
            .collect();
        for key in &keys {
            self.drop_texture(key);
            let texture = self
                .renderer
                .create_texture_rgba8(ctx, width, height, pixels, key.1.srgb())
                .map_err(|e| e.to_string())?;
            self.textures.insert(
                key.clone(),
                CachedTexture {
                    texture: Some(texture),
                    files: file_times(assets, [path.to_string(), settings_path(path)]),
                },
            );
        }
        Ok(!keys.is_empty())
    }

    /// The texture of a particle emitter (sRGB), through a cache keyed by the path alone so
    /// the per-frame lookup does not allocate.
    fn particle_texture(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        path: &str,
    ) -> Option<TextureHandle> {
        if let Some(t) = self.particle_textures.get(path) {
            return *t;
        }
        let t = match BuiltinParticleTexture::from_path(path) {
            Some(builtin) => self.builtin_particle_texture(ctx, builtin),
            None => self.texture(ctx, assets, path, TextureUse::Color),
        };
        self.particle_textures.insert(path.to_string(), t);
        t
    }

    /// A built-in particle texture, generated and uploaded on first use.
    fn builtin_particle_texture(
        &mut self,
        ctx: &GpuContext,
        builtin: BuiltinParticleTexture,
    ) -> Option<TextureHandle> {
        let slot = BuiltinParticleTexture::ALL
            .iter()
            .position(|b| *b == builtin)?;
        if let Some(t) = self.builtin_particle_textures[slot] {
            return Some(t);
        }
        let image = crate::particle_textures::generate(builtin);
        match self.renderer.create_texture_rgba8(
            ctx,
            image.width,
            image.height,
            &image.pixels,
            true,
        ) {
            Ok(t) => {
                self.builtin_particle_textures[slot] = Some(t);
                Some(t)
            }
            Err(e) => {
                log::warn!("built-in particle texture {}: {e}", builtin.path());
                None
            }
        }
    }

    /// The editor's local view (Blender's Local View, Unity's Isolation): with `Some`, live
    /// frames draw the meshes, decals, particles and trails of these entities only (the
    /// caller includes descendants); every light still lights them, so a prop is seen in
    /// the scene's lighting without the level around it. Offscreen renders (captures,
    /// screenshots, bakes) draw everything. `None` draws the whole scene again.
    pub fn set_isolation(&mut self, ids: Option<&IdSet>) {
        if self.isolation.as_deref() != ids {
            self.isolation = ids.map(|ids| Arc::new(ids.clone()));
            // The kept draw lists were filtered by the old set.
            self.draw_epoch += 1;
        }
    }

    /// The entities live frames are limited to ([`Self::set_isolation`]).
    #[must_use]
    pub fn isolation(&self) -> Option<&IdSet> {
        self.isolation.as_deref()
    }

    /// The isolation as the extraction in progress applies it: only for live frames.
    fn live_isolation(&self) -> Option<Arc<IdSet>> {
        self.isolation
            .clone()
            .filter(|_| self.lod_view == LodView::Live)
    }

    /// Whether entity `id` is drawn by the extraction in progress (see
    /// [`Self::set_isolation`]).
    fn shown(&self, id: EntityId) -> bool {
        self.lod_view != LodView::Live || self.isolation.as_ref().is_none_or(|s| s.contains(&id))
    }

    /// Editor level-of-detail previews: each entity in `overrides` draws that level
    /// (clamped to its levels) instead of the automatic choice, without touching its
    /// [`Lod`] component. Replaces the previous set; an empty map turns previews off.
    pub fn set_lod_overrides(&mut self, overrides: &BTreeMap<EntityId, u32>) {
        if self.lod_overrides != *overrides {
            self.lod_overrides.clone_from(overrides);
            self.lod_overrides_gen += 1;
        }
    }

    /// Unsaved values of material assets (an editor's material editor while a colour or
    /// slider is dragged): each path in `drafts` (normalized) renders with that material
    /// instead of its file, also as the parent of instances. Replaces the previous set; the
    /// materials whose drafts changed, appeared or went away are read again.
    pub fn set_material_drafts(&mut self, drafts: &BTreeMap<String, Material>) {
        if self.material_drafts == *drafts {
            return;
        }
        let changed: BTreeSet<&String> = drafts
            .keys()
            .chain(self.material_drafts.keys())
            .filter(|k| drafts.get(*k) != self.material_drafts.get(*k))
            .collect();
        self.material_assets
            .retain(|_, cached| !cached.files.iter().any(|(f, _)| changed.contains(f)));
        self.material_drafts.clone_from(drafts);
        self.draw_epoch += 1;
    }

    /// Makes level-of-detail cross-fades advance by `step` seconds per live frame instead
    /// of the time between frames (`None`), for reproducible captures and tests.
    pub fn set_lod_fade_step(&mut self, step: Option<f32>) {
        self.lod_fade_step = step.filter(|s| s.is_finite() && *s >= 0.0);
    }

    /// Selects what the following frames show (lit image or a debug visualisation).
    pub fn set_debug_view(&mut self, view: DebugView) {
        self.debug_view = view;
    }

    /// The current debug view.
    pub fn debug_view(&self) -> DebugView {
        self.debug_view
    }

    /// Whether irradiance volumes light the following frames (on by default). The editor
    /// switches them off to show a scene without its baked GI; probe captures keep them.
    pub fn set_baked_gi(&mut self, on: bool) {
        if self.baked_gi != on {
            // Lightmaps are part of the draws.
            self.draw_epoch += 1;
        }
        self.baked_gi = on;
    }

    /// Drops every cached material asset whose file changed on disk (or appeared or
    /// disappeared) so it is re-read on next use. Returns how many were invalidated. Part of
    /// [`Self::reload_changed_assets`] (run automatically while rendering); call it directly
    /// to force a check of the materials alone.
    pub fn reload_changed_materials(&mut self, assets: &dyn AssetSource) -> usize {
        self.stale_materials(assets).len()
    }

    fn stale_materials(&mut self, assets: &dyn AssetSource) -> Vec<String> {
        let stale: Vec<String> = self
            .material_assets
            .iter()
            // An instance reloads when any of its parents changes too.
            .filter(|(_, cached)| cached.files.iter().any(|(f, t)| assets.modified(f) != *t))
            .map(|(path, _)| path.clone())
            .collect();
        for path in &stale {
            self.material_assets.remove(path);
            self.draw_epoch += 1;
        }
        stale
    }

    /// The parsed material asset at `path` (cached; errors are reported once through
    /// [`Self::take_errors`] and give `None`).
    pub fn material_asset(&mut self, assets: &dyn AssetSource, path: &str) -> Option<Material> {
        // Cached under the normalized path, so change detection asks the source about the
        // same file however the scene spelled it (invalid paths are cached as written).
        let normalized = lookdev::material_path(path);
        let key = normalized.as_ref().map_or(path, String::as_str).to_string();
        if let Some(cached) = self.material_assets.get(&key) {
            return cached.material.clone();
        }
        let drafts = &self.material_drafts;
        let result = normalized.map_err(|e| e.to_string()).and_then(|p| {
            ember_core::material_instance::load_material(&p, &mut |f| match drafts.get(f) {
                Some(draft) => lookdev::material_to_ron(draft)
                    .map(String::into_bytes)
                    .map_err(|e| e.to_string()),
                None => assets.read(f).map_err(|e| e.to_string()),
            })
            .map_err(|e| e.to_string())
        });
        let (material, files) = match result {
            Ok(loaded) => {
                if let Some(w) = &loaded.warning {
                    self.errors.push(format!("{path}: {w}"));
                }
                (Some(loaded.material), loaded.files)
            }
            Err(e) => {
                self.errors.push(format!("{path}: {e}"));
                (None, vec![key.clone()])
            }
        };
        let files = files
            .into_iter()
            .map(|f| {
                let t = assets.modified(&f);
                (f, t)
            })
            .collect();
        self.material_assets.insert(
            key,
            CachedMaterial {
                material: material.clone(),
                files,
            },
        );
        material
    }

    /// Uploads the color LUT named by the environment when it changed.
    /// Hands the bloom's lens dirt texture (loaded and hot-reloaded like any colour
    /// texture) to the renderer.
    fn sync_lens_dirt(&mut self, ctx: &GpuContext, assets: &dyn AssetSource, path: Option<&str>) {
        let dirt = path.and_then(|p| self.texture(ctx, assets, p, TextureUse::Color));
        self.renderer.set_lens_dirt(dirt);
    }

    fn sync_lut(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        path: Option<&String>,
        input: ColorLutInput,
    ) {
        if self
            .lut
            .as_ref()
            .is_some_and(|(current, i)| current.as_ref() == path && *i == input)
        {
            return;
        }
        let lut = path.and_then(|p| {
            let result = assets.read(p).map_err(|e| e.to_string()).and_then(|bytes| {
                if bytes.len() > MAX_LUT_BYTES {
                    return Err(format!("LUT file is larger than {MAX_LUT_BYTES} bytes"));
                }
                ColorLut::from_file_bytes(p, &bytes)
                    .map(|l| {
                        l.with_input(match input {
                            ColorLutInput::Display => LutInput::Display,
                            ColorLutInput::AcesCct => LutInput::AcesCct,
                        })
                    })
                    .map_err(|e| e.to_string())
            });
            match result {
                Ok(l) => Some(l),
                Err(e) => {
                    self.errors.push(format!("{p}: {e}"));
                    None
                }
            }
        });
        self.renderer.set_color_lut(ctx, lut.as_ref());
        self.lut = Some((path.cloned(), input));
        self.lut_files = file_times(assets, path.cloned());
    }

    /// Number of cached models and textures (failed loads included).
    pub fn cached_asset_count(&self) -> (usize, usize) {
        (self.models.len(), self.textures.len())
    }

    /// Storage format of the loaded texture at `path` used as `usage` (`None` when it is not
    /// loaded or failed to load): RGBA8, or BC7/BC5 once compressed.
    pub fn texture_format(
        &self,
        path: &str,
        usage: TextureUse,
    ) -> Option<ember_renderer::wgpu::TextureFormat> {
        let texture = self.textures.get(&(path.to_string(), usage))?.texture?;
        self.renderer.texture_format(texture)
    }

    /// Turns the use of block-compressed textures off (every texture then uploads as RGBA8,
    /// as on devices without BC support) or back on where the device supports it. Loaded
    /// textures are not changed: clear the asset cache to reload them.
    pub fn set_block_compression(&mut self, ctx: &GpuContext, on: bool) {
        self.renderer.set_block_compression(ctx, on);
    }

    /// Is the model or texture at `path` cached (loaded or failed)?
    pub fn is_cached(&self, path: &str) -> bool {
        self.models.contains_key(path) || self.textures.keys().any(|(p, _)| p == path)
    }

    /// Paths reloaded by automatic change polling since the last call.
    pub fn take_reloaded(&mut self) -> Vec<String> {
        std::mem::take(&mut self.reloaded)
    }

    /// Drops every cached model, texture, environment, material asset and
    /// color LUT whose files changed since they were loaded (including failed loads, which are
    /// retried on next use). Returns the affected paths, sorted.
    pub fn reload_changed_assets(&mut self, assets: &dyn AssetSource) -> Vec<String> {
        let mut changed = Vec::new();
        let models: Vec<String> = self
            .models
            .iter()
            .filter(|(_, c)| files_changed(assets, &c.files))
            .map(|(p, _)| p.clone())
            .collect();
        for path in models {
            // With background loading the old version draws until the new one is ready.
            if !self.keep_while_reloading(&path) {
                self.drop_model(&path);
            }
            changed.push(path);
        }
        let textures: Vec<(String, TextureUse)> = self
            .textures
            .iter()
            .filter(|(_, c)| files_changed(assets, &c.files))
            .map(|(k, _)| k.clone())
            .collect();
        for key in textures {
            self.drop_texture(&key);
            changed.push(key.0);
        }
        if self.environment.is_some() && files_changed(assets, &self.environment_files) {
            self.environment = None;
            changed.extend(self.environment_files.iter().map(|(p, _)| p.clone()));
        }
        changed.extend(self.stale_materials(assets));
        let shaders = self.shaders.reload_changed(&mut self.renderer, assets);
        if !shaders.is_empty() {
            self.draw_epoch += 1;
        }
        changed.extend(shaders);
        if self.lut.is_some() && files_changed(assets, &self.lut_files) {
            self.lut = None;
            changed.extend(self.lut_files.iter().map(|(p, _)| p.clone()));
        }
        changed.extend(self.lighting.reload_changed(&mut self.renderer, assets));
        changed.sort();
        changed.dedup();
        changed
    }

    /// Frees cached models and textures `world` does not reference. Called
    /// automatically when a different world is rendered.
    pub fn evict_unused(&mut self, world: &World) {
        let mut used = scene_assets(world);
        // Textures of the material assets the world uses stay too.
        for path in &used.materials {
            let key = lookdev::material_path(path).unwrap_or_else(|_| path.clone());
            if let Some(m) = self
                .material_assets
                .get(&key)
                .and_then(|c| c.material.as_ref())
            {
                crate::scene_manager::add_material_textures(m, &mut used.textures);
                used.shader_textures
                    .extend(m.shader_textures.values().cloned());
            }
        }
        let models: Vec<String> = self
            .models
            .keys()
            .filter(|p| !used.models.contains(*p))
            .cloned()
            .collect();
        for path in models {
            self.drop_model(&path);
        }
        for path in self.background_paths() {
            if !used.models.contains(&path) {
                self.forget_background(&path);
            }
        }
        let textures: Vec<(String, TextureUse)> = self
            .textures
            .keys()
            .filter(|k| !used.textures.contains(*k) && !used.shader_textures.contains(&k.0))
            .cloned()
            .collect();
        for key in textures {
            self.drop_texture(&key);
        }
    }

    /// Uploads decoded assets of an asynchronous scene load (see
    /// [`crate::scene_manager`]), at most about `budget_bytes` per call
    /// (always at least one asset), and marks this renderer as the queue's
    /// consumer. Call once per frame. Returns the number of assets
    /// uploaded.
    pub fn upload_pending(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        queue: &mut AssetUploadQueue,
        budget_bytes: u64,
    ) -> usize {
        queue.attach_consumer();
        let mut spent = 0u64;
        let mut count = 0;
        while spent < budget_bytes.max(1) {
            let Some(asset) = queue.pop() else { break };
            spent += asset.size_bytes();
            count += 1;
            match asset {
                DecodedAsset::Texture {
                    path,
                    usage,
                    options,
                    pixels,
                } => {
                    let key = (path.clone(), usage);
                    if self.textures.contains_key(&key) {
                        continue;
                    }
                    let texture =
                        match self.upload_texture_pixels(ctx, assets, &path, pixels, &options) {
                            Ok(t) => Some(t),
                            Err(e) => {
                                self.errors.push(format!("{path}: {e}"));
                                None
                            }
                        };
                    let settings = settings_path(&path);
                    let files = file_times(assets, [path, settings]);
                    self.textures.insert(key, CachedTexture { texture, files });
                }
                DecodedAsset::Environment { path, image } => {
                    self.predecoded_environment = Some((path, image));
                }
                DecodedAsset::Model { path, scene, files } => {
                    if self.models.contains_key(&path) {
                        continue;
                    }
                    // Decoded already: a background load of it is not needed any more.
                    self.forget_background(&path);
                    let model = match self.renderer.import_parsed_gltf(ctx, &scene) {
                        Ok(m) => Some(Arc::new(m)),
                        Err(e) => {
                            self.errors.push(format!("{path}: {e}"));
                            None
                        }
                    };
                    let files = file_times(assets, files);
                    let remap = material_remap(assets, &path, model.as_deref());
                    self.models.insert(
                        path,
                        CachedModel {
                            model,
                            files,
                            remap,
                        },
                    );
                }
            }
        }
        count
    }

    /// Housekeeping before drawing `world`: periodic change polling and
    /// eviction when a different world is shown.
    fn maintain(&mut self, world: &World, assets: &dyn AssetSource) {
        let now = Instant::now();
        if self
            .last_poll
            .is_none_or(|t| now.duration_since(t) >= ASSET_POLL_INTERVAL)
        {
            self.last_poll = Some(now);
            for p in self.reload_changed_assets(assets) {
                log::info!("reloading changed asset {p}");
                // Bounded: hosts that never drain the list do not grow it.
                if self.reloaded.len() >= MAX_RELOADED_REPORTS {
                    self.reloaded.remove(0);
                }
                self.reloaded.push(p);
            }
        }
        if self.world_generation != Some(world.generation()) {
            self.world_generation = Some(world.generation());
            self.draw_cache.clear();
            // The world's material assets are read first, so eviction keeps their
            // textures (uploaded ahead by an asynchronous load or an asset preview).
            for path in scene_assets(world).materials {
                let _ = self.material_asset(assets, &path);
            }
            self.evict_unused(world);
        }
    }

    fn primitive(&mut self, ctx: &GpuContext, p: Primitive) -> MeshHandle {
        if let Some(h) = self.primitives.get(&p) {
            return *h;
        }
        let h = self.renderer.create_mesh(ctx, &primitive_mesh(p));
        self.primitives.insert(p, h);
        h
    }

    /// Loads (and caches) a glTF/GLB model.
    pub fn model(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        path: &str,
    ) -> Option<Arc<ImportedModel>> {
        if let Some(m) = self.models.get(path) {
            return m.model.clone();
        }
        if let Some(drawn) = self.background_model(ctx, assets, path) {
            return drawn;
        }
        // External buffers, images and the import settings are watched for changes as well.
        let (entry, files) = match crate::asset_import::parse_model(
            assets,
            path,
            crate::asset_import::ModelDetail::Full,
        ) {
            Ok(parsed) => {
                self.errors.extend(parsed.warnings);
                match self.renderer.import_parsed_gltf(ctx, &parsed.scene) {
                    Ok(m) => (Some(Arc::new(m)), parsed.files),
                    Err(e) => {
                        self.errors.push(format!("{path}: {e}"));
                        (None, parsed.files)
                    }
                }
            }
            Err(e) => {
                self.errors.push(e);
                (None, vec![path.to_string(), settings_path(path)])
            }
        };
        let files = file_times(assets, files);
        let remap = material_remap(assets, path, entry.as_deref());
        self.models.insert(
            path.to_string(),
            CachedModel {
                model: entry.clone(),
                files,
                remap,
            },
        );
        entry
    }

    fn texture(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        path: &str,
        usage: TextureUse,
    ) -> Option<TextureHandle> {
        let key = (path.to_string(), usage);
        if let Some(t) = self.textures.get(&key) {
            return t.texture;
        }
        let files = file_times(assets, [path.to_string(), settings_path(path)]);
        let (mut options, problem) = crate::asset_import::texture_options(assets, path, usage);
        self.errors.extend(problem);
        if !self.renderer.block_compression() {
            options.compression = BlockCompression::None;
        }
        // A live interactive view never compresses on this thread: without a stored entry
        // the texture is uploaded uncompressed now and swapped when the import pool is done.
        let defer = options.compression != BlockCompression::None && self.defers_encoding(assets);
        let pixels = crate::texture_cache::load_texture_with(assets, path, &options, !defer);
        let compress_later = defer
            && matches!(pixels, Ok(TexturePixels::Rgba(_)))
            && crate::texture_cache::needs_encoding(assets, path, &options);
        let result = pixels
            .and_then(|pixels| self.upload_texture_pixels(ctx, assets, path, pixels, &options));
        let entry = match result {
            Ok(t) => Some(t),
            Err(e) => {
                self.errors.push(format!("{path}: {e}"));
                None
            }
        };
        self.textures.insert(
            key.clone(),
            CachedTexture {
                texture: entry,
                files,
            },
        );
        if compress_later && entry.is_some() {
            self.compress_in_background(key, options);
        }
        entry
    }

    /// Uploads texture pixels from a loader: a compressed texture where the device takes
    /// block-compressed formats, else the image decoded again from `path` (a worker may have
    /// read a compressed entry without knowing the device).
    fn upload_texture_pixels(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        path: &str,
        pixels: TexturePixels,
        options: &ember_renderer::TextureOptions,
    ) -> Result<TextureHandle, String> {
        let image = match pixels {
            TexturePixels::Compressed(t) if self.renderer.block_compression() => {
                return self
                    .renderer
                    .create_compressed_texture(ctx, &t)
                    .map_err(|e| e.to_string());
            }
            TexturePixels::Compressed(_) => {
                crate::texture_cache::decode_texture(assets, path, options)?
            }
            TexturePixels::Rgba(image) => image,
        };
        self.renderer
            .create_texture_image_with(ctx, image, options)
            .map_err(|e| e.to_string())
    }

    /// Lights the following frames with an environment filtered elsewhere (an
    /// [`ember_renderer::EnvironmentFilter`] on a worker thread, or a cache of earlier
    /// results) from `env`'s sky with [`environment_options`] for `has_sun`: drawing `env`
    /// then filters nothing on this thread. Changes to the HDRI file are noticed as usual.
    pub fn set_filtered_environment(
        &mut self,
        assets: &dyn AssetSource,
        env: &EnvironmentSettings,
        has_sun: bool,
        filtered: &FilteredEnvironment,
    ) {
        let (key, _) = environment_key(env, has_sun, None);
        self.renderer.set_filtered_environment(filtered);
        self.environment_files = file_times(assets, env.hdri.clone());
        self.environment = Some(key);
        self.predecoded_environment = None;
    }

    fn sync_environment(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        env: &EnvironmentSettings,
        sun: Option<SkySun>,
    ) {
        // With a directional light in the scene the HDRI's own sun is clamped
        // out of the lighting so it is not counted twice, unless the scene sets
        // its own limit (`ibl_max_radiance`).
        let has_sun = sun.is_some();
        let (key, source) = environment_key(env, has_sun, sun);
        if self.environment.as_ref() == Some(&key) {
            return;
        }
        self.environment_files = file_times(assets, env.hdri.clone());
        let options = environment_options(env, has_sun);
        let image = match source {
            SkySource::Gradient(sky) => {
                let (w, h) = ember_renderer::PROCEDURAL_SKY_SIZE;
                Some(ember_renderer::vertical_gradient_equirect(w, h, |d| {
                    sky.radiance(d)
                }))
            }
            SkySource::Physical(sky, sun) => Some(physical_sky_image(&sky, sun)),
            SkySource::Image => None,
        };
        if let Some(image) = image {
            if let Err(e) = self.renderer.set_environment_image(ctx, &image, &options) {
                self.errors.push(format!("environment: {e}"));
                let _ = self.renderer.set_environment_hdr(ctx, None);
            }
            self.environment = Some(key);
            return;
        }
        let predecoded = self
            .predecoded_environment
            .take()
            .filter(|(p, _)| env.hdri.as_deref() == Some(p.as_str()));
        let result = match predecoded {
            Some((_, image)) => self.renderer.set_environment_image(ctx, &image, &options),
            None => {
                let bytes = env.hdri.as_ref().and_then(|p| match assets.read(p) {
                    Ok(b) => Some(b),
                    Err(e) => {
                        self.errors.push(format!("{p}: {e}"));
                        None
                    }
                });
                self.renderer
                    .set_environment_hdr_with_options(ctx, bytes.as_deref(), &options)
            }
        };
        if let Err(e) = result {
            self.errors.push(format!("environment: {e}"));
            let _ = self.renderer.set_environment_hdr(ctx, None);
        }
        self.environment = Some(key);
    }

    fn material(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        m: &Material,
    ) -> MaterialParams {
        let mut tex = |p: &Option<String>, usage: TextureUse| {
            p.as_ref().and_then(|p| self.texture(ctx, assets, p, usage))
        };
        let mut params = MaterialParams {
            base_color: m.base_color,
            metallic: m.metallic.clamp(0.0, 1.0),
            roughness: m.roughness.clamp(0.0, 1.0),
            emissive: m.emissive,
            emissive_strength: m.emissive_strength,
            normal_scale: m.normal_scale,
            occlusion_strength: m.occlusion_strength,
            base_color_texture: tex(&m.base_color_texture, TextureUse::Color),
            metallic_roughness_texture: tex(&m.metallic_roughness_texture, TextureUse::Data),
            normal_texture: tex(&m.normal_texture, TextureUse::Normal),
            occlusion_texture: tex(&m.occlusion_texture, TextureUse::Data),
            emissive_texture: tex(&m.emissive_texture, TextureUse::Color),
            double_sided: m.double_sided,
            alpha_mode: alpha_mode(m.alpha_mode),
            uv_transforms: m.texture_transforms.slots().map(|t| uv_transform(&t)),
            uv_transform: uv_transform(&m.uv_transform),
            sampler: sampler_options(m),
            texture_samplers: slot_samplers(m),
            stylized: crate::render_effects::stylized(&m.stylized),
            layers: crate::render_effects::material_layers(&m.layers),
            atlas: (!m.atlas.is_off()).then_some(ember_renderer::TextureAtlas {
                columns: m.atlas.columns,
                rows: m.atlas.rows,
                inset: m.atlas.inset,
            }),
            custom: None,
        };
        self.shaders.apply(
            ctx,
            &mut self.renderer,
            assets,
            m,
            &mut params,
            &mut self.errors,
        );
        if let Some(custom) = params.custom.as_mut()
            && !m.shader_textures.is_empty()
        {
            // The shader's `// @texture`s, loaded as their declared kind needs.
            let slots: Vec<(usize, &String, TextureUse)> = self
                .renderer
                .custom_shader_info(custom.shader)
                .map(|info| {
                    info.textures
                        .iter()
                        .enumerate()
                        .filter_map(|(i, t)| {
                            Some((
                                i,
                                m.shader_textures.get(&t.name)?,
                                crate::material_shaders::texture_use(t.kind),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            for (slot, path, usage) in slots {
                custom.textures[slot] = self.texture(ctx, assets, path, usage);
            }
        }
        params
    }

    /// Whether custom shaders' `// @texture`s are bound on this GPU (else they read
    /// their kinds' fallbacks; see [`ember_renderer::Renderer::shader_textures_supported`]).
    pub fn shader_textures_supported(&self) -> bool {
        self.renderer.shader_textures_supported()
    }

    /// The state of a custom shader this renderer used: its declarations, or the error
    /// that made its materials render with the error material. `None` when no drawn
    /// material used `reference` yet.
    pub fn shader_status(
        &self,
        reference: &str,
    ) -> Option<Result<&ember_renderer::CustomShaderInfo, &str>> {
        self.shaders.status(reference)
    }

    /// The material an entity renders with: its material asset (with the overrides and the
    /// inline material's tint layered on, see [`lookdev::layer_material`]) or, without a
    /// loadable asset, `None` (the inline material or the glTF asset materials apply).
    fn asset_material(&mut self, assets: &dyn AssetSource, mr: &MeshRenderer) -> Option<Material> {
        let path = mr.material_asset.as_deref().filter(|p| !p.is_empty())?;
        self.layered_asset(assets, mr, path)
    }

    /// The material asset at `path` layered for `mr` (`None` when it does not load).
    fn layered_asset(
        &mut self,
        assets: &dyn AssetSource,
        mr: &MeshRenderer,
        path: &str,
    ) -> Option<Material> {
        let base = self.material_asset(assets, path)?;
        Some(lookdev::layer_material(
            &base,
            &mr.material,
            &mr.material_overrides,
        ))
    }

    /// The material of a glTF primitive from its slot asset `path` (see [`slot_asset`]), if
    /// it loads.
    fn slot_material(
        &mut self,
        assets: &dyn AssetSource,
        mr: &MeshRenderer,
        path: &str,
    ) -> Option<Material> {
        self.layered_asset(assets, mr, path)
    }

    /// Extracts the draws, lights and lines of `world` into internal buffers.
    fn extract(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
        camera: &CameraDesc,
        extra_lines: &[DebugLine],
        view: LodView,
    ) -> Option<DirectionalLightDesc> {
        let gather = ember_core::profiler::scope("extract: gather");
        self.lod_view = view;
        self.finish_model_loads(ctx);
        if view == LodView::Offscreen {
            self.wait_for_world_models(ctx, world);
        }
        self.maintain(world, assets);
        let inactive = world.inactive_entities();
        let scene = SceneContents::gather_lights(world, &inactive);
        // The editor's local view leaves everything outside the isolated set out of the
        // drawing (lights keep lighting what is drawn).
        let isolated = match (&self.isolation, view) {
            (Some(only), LodView::Live) => Some(isolation_hidden(world, &inactive, only)),
            _ => None,
        };
        let draw_inactive = isolated.as_ref().unwrap_or(&inactive);
        let sky_sun = sky_sun(world, &scene.suns);
        self.sync_environment(ctx, assets, &settings.environment, sky_sun);
        self.sync_lightmaps(ctx, assets, &settings.environment);
        self.point_lights.clear();
        self.spot_lights.clear();
        self.directional_lights.clear();
        self.lines.clear();
        self.decals.clear();
        drop(gather);
        self.lod_view = view;
        self.lod_views[view as usize].next.clear();
        self.lod_dt = match view {
            // Offscreen captures switch levels instantly.
            LodView::Offscreen => 0.0,
            LodView::Live => {
                let now = Instant::now();
                let wall = self
                    .lod_clock
                    .map_or(0.0, |t| now.duration_since(t).as_secs_f32().min(0.1));
                self.lod_clock = Some(now);
                self.lod_fade_step.unwrap_or(wall)
            }
        };
        self.extract_count += 1;
        self.sweep_editable_meshes();
        self.sweep_generated_meshes();
        self.sweep_painted_meshes();
        let meshes = ember_core::profiler::scope("extract: meshes");
        // Only what changed since the last extraction of this view when the draws are still
        // there, else everything.
        let retained = self
            .retained
            .as_ref()
            .filter(|r| r.view == view && r.epoch == self.draw_epoch);
        // Edits of more than half the world: everything again. Measured against the whole
        // world, not the drawn entities: animated skeletons edit hundreds of bones a frame
        // that are not drawn and cost the incremental path a lookup each.
        let limit = retained.map_or(0, |_| world.len() / 2 + 64);
        let (changes, cursor) = world.changes_since_for_globals(retained.map(|r| r.cursor), limit);
        // What changed besides transforms. A crowd's bones turn the change log stale every
        // frame; the content log still tells which entities changed anything but their
        // matrices, and the other kept draws only take their new matrices.
        let (contents, content_cursor) =
            world.content_changes_since(retained.map(|r| r.contents), limit);
        let mut redo = Redo::TooMany;
        if retained.is_some() {
            if let ember_core::Changes::Entities(ids) = &changes {
                redo = self.extract_changes(
                    ctx,
                    world,
                    assets,
                    camera,
                    draw_inactive,
                    Edits::Logged(ids),
                );
            }
            if redo == Redo::TooMany
                && let Some(contents) = &contents
            {
                redo = self.extract_changes(
                    ctx,
                    world,
                    assets,
                    camera,
                    draw_inactive,
                    Edits::Content(contents),
                );
            }
        }
        if redo != Redo::Done {
            self.extract_all(ctx, world, assets, camera, draw_inactive, view);
        }
        match (cursor, &mut self.retained) {
            (Some(cursor), Some(retained)) => {
                retained.cursor = cursor;
                retained.contents = content_cursor;
            }
            _ => self.retained = None,
        }
        self.deform_frame
            .joint_matrices
            .truncate(self.deform_frame.joint_len);
        self.deform_frame.pose(world);
        let memory = &mut self.lod_views[view as usize];
        if redo == Redo::Done {
            // Kept entities did not choose again unless their choice could change (see
            // `RetainedLod`): their memory stands, and the entities extracted again take
            // this frame's (or none, when they no longer have a level of detail).
            for id in &self.lod_redone {
                if !memory.next.contains_key(id) {
                    memory.choices.remove(id);
                }
            }
            memory.choices.extend(memory.next.drain());
        } else {
            std::mem::swap(&mut memory.choices, &mut memory.next);
        }
        drop(meshes);

        let lights = ember_core::profiler::scope("extract: lights & effects");
        let interpolated = has_interpolation(world);
        let suns = scene.suns;
        let drawn = |id: EntityId| {
            if interpolated {
                render_transform(world, id)
            } else {
                world.global_transform(id)
            }
        };
        let primary = primary_sun(suns.iter().map(|(_, l)| l));
        let mut sun = None;
        // A physical sky filters the primary sun through its air (orange at
        // sunset, moonlight at night).
        let atmosphere = settings
            .environment
            .physical_sky
            .filter(|_| settings.environment.hdri.is_none());
        let wanted = crate::light_textures::wanted(world, &|id| !inactive.contains(&id));
        self.light_textures
            .update(ctx, &mut self.renderer, assets, &wanted);
        self.errors.extend(self.light_textures.take_errors());
        for (i, (id, l)) in suns.iter().enumerate() {
            let g = drawn(*id).to_transform();
            let rot = g.rotation;
            let mut desc = DirectionalLightDesc {
                direction: rot * Vec3::NEG_Z,
                color: light_color(l.color, l.use_temperature, l.temperature),
                intensity: l.intensity,
                cast_shadows: l.cast_shadows && i == primary,
                cookie: self
                    .light_textures
                    .cookie_of(world, *id)
                    .map(|(texture, size)| ember_renderer::SunCookie {
                        texture,
                        size,
                        origin: g.translation,
                        rotation: rot,
                    }),
            };
            if i == primary
                && let Some(sky) = &atmosphere
            {
                let (direction, color, intensity) =
                    sky.sun_light(desc.direction, desc.color, desc.intensity);
                desc.direction = direction;
                desc.color = color;
                desc.intensity = intensity;
            }
            if i == primary {
                sun = Some(desc);
            } else {
                self.directional_lights.push(desc);
            }
        }

        for (id, l) in scene.point_lights {
            let g = drawn(id).to_transform();
            self.point_lights.push(PointLightDesc {
                position: g.translation,
                color: light_color(l.color, l.use_temperature, l.temperature),
                intensity: l.intensity,
                range: l.range,
                cast_shadows: l.cast_shadows,
                rotation: g.rotation,
                profile: self.light_textures.profile_of(world, id),
            });
        }
        for (id, l) in scene.spot_lights {
            let g = drawn(id).to_transform();
            self.spot_lights.push(SpotLightDesc {
                position: g.translation,
                direction: g.rotation * Vec3::NEG_Z,
                color: light_color(l.color, l.use_temperature, l.temperature),
                intensity: l.intensity,
                range: l.range,
                inner_angle: l.inner_angle.to_radians(),
                outer_angle: l.outer_angle.to_radians(),
                cast_shadows: l.cast_shadows,
                rotation: g.rotation,
                profile: self.light_textures.profile_of(world, id),
                cookie: self.light_textures.cookie_of(world, id).map(|(t, _)| t),
            });
        }
        self.lines.extend(extra_lines.iter().map(|l| RDebugLine {
            a: l.a,
            b: l.b,
            color: l.color,
            depth_test: true,
        }));
        self.lighting
            .update(ctx, &mut self.renderer, world, assets, &|id| {
                drawn(id).matrix()
            });
        self.errors.extend(self.lighting.take_errors());
        // Particles of active emitters; local-space ones follow the drawn transform.
        let exposure_ev = self.applied_exposure_ev(&settings.environment);
        let mut particles = std::mem::take(&mut self.particles);
        particles.only = self.live_isolation();
        crate::particles::extract(
            world,
            exposure_ev,
            &mut particles,
            &|id| drawn(id).matrix(),
            &mut |path| self.particle_texture(ctx, assets, path),
        );
        self.particles = particles;
        // Lights carried by particles take only the point-light slots the scene's own
        // lights leave free, so an effect never switches off a placed light.
        let free = ember_renderer::MAX_POINT_LIGHTS.saturating_sub(self.point_lights.len());
        crate::particles::extract_lights(
            world,
            &mut self.particle_lights,
            &|id| drawn(id).matrix(),
            camera.position,
            free,
            &mut self.point_lights,
        );
        for (id, mut decal) in crate::decals::gather(world, draw_inactive) {
            // A material asset supplies the maps and values (one that does not load leaves
            // the decal's own; the asset cache reports why).
            if let Some(m) = decal
                .material
                .clone()
                .and_then(|path| self.material_asset(assets, &path))
            {
                decal = decal.with_material(&m);
            }
            let mut load = |path: &Option<String>, usage: TextureUse| match path {
                Some(p) => self.texture(ctx, assets, p, usage).map(Some).ok_or(()),
                None => Ok(None),
            };
            let textures = [
                load(&decal.texture, TextureUse::Color),
                load(&decal.normal_texture, TextureUse::Normal),
                load(&decal.surface_texture, TextureUse::Data),
                load(&decal.emission_texture, TextureUse::Color),
            ];
            if let Some(desc) = crate::decals::describe(&decal, drawn(id).matrix(), textures) {
                self.decals.push(desc);
            }
        }
        self.extract_particle_draws(ctx, world, assets, &|id| drawn(id).matrix());
        drop(lights);
        sun
    }

    /// Extracts the draws of every mesh renderer of `world` (after `self.draws` was
    /// cleared) and keeps them for the next extraction of `view` (see [`RetainedDraws`]).
    fn extract_all(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        camera: &CameraDesc,
        inactive: &IdSet,
        view: LodView,
    ) {
        self.draws.clear();
        self.deform_frame.reset();
        let gather = ember_core::profiler::scope("extract: renderables");
        // Borrowed straight from the world: nothing is cloned per frame.
        let mut query = world.ecs().query::<(
            hecs::Entity,
            &Uid,
            &MeshRenderer,
            Option<&GlobalTransform>,
            Option<&Lod>,
            hecs::Satisfies<&Skin>,
        )>();
        let mut renderables: Vec<Renderable<'_>> = query
            .iter()
            .filter(|(_, u, mr, ..)| mr.visible && !inactive.contains(&u.0))
            .map(|(e, u, mr, g, lod, skinned)| {
                let transform = g.map_or(Mat4::IDENTITY, GlobalTransform::matrix);
                (u.0, mr, transform, lod, skinned, e)
            })
            .collect();
        renderables.sort_by_key(|r| r.0);
        if has_interpolation(world) {
            let posed: IdSet = world
                .ecs()
                .query::<(&Uid, &InterpolatedPose)>()
                .iter()
                .map(|(u, _)| u.0)
                .collect();
            // Whether an entity or one of its ancestors has a render pose, memoized
            // along the parent chains.
            let mut memo: IdMap<bool> = IdMap::default();
            for (id, _, transform, ..) in &mut renderables {
                if posed_in_chain(world, *id, &posed, &mut memo) {
                    *transform = render_transform(world, *id).matrix();
                }
            }
        }
        // Which cached draws are still valid: a comparison per entity, on the thread pool
        // for large scenes (it reads only the world and the cache). Valid entries are
        // marked as used. (Frames that keep their draws skip this: see `redo_entities`.)
        let (cache, epoch, now) = (&self.draw_cache, self.draw_epoch, self.extract_count);
        let valid = |&(id, mr, _, lod, ..): &Renderable<'_>| {
            let cached = cache.get(&id).filter(|c| c.made_for(epoch, mr, lod))?;
            cached.last_used.store(now, Ordering::Relaxed);
            Some(cached)
        };
        let mut hits: Vec<Option<&CachedDraws>> = Vec::new();
        if renderables.len() >= PARALLEL_CACHE_CHECK {
            use rayon::prelude::*;
            renderables
                .par_iter()
                .map(valid)
                .collect_into_vec(&mut hits);
        } else {
            hits.extend(renderables.iter().map(valid));
        }
        drop(gather);
        let drawn_entities = renderables.len();
        let _scope = ember_core::profiler::scope("extract: draws");
        let (mut entities, mut volatile, spare) = self
            .retained
            .take()
            .map(|r| (r.entities, r.volatile, r.spare))
            .unwrap_or_default();
        entities.clear();
        volatile.clear();
        if hits.iter().all(Option::is_some) {
            // Every entity draws its cached draws (a crowd that only moved): no asset is
            // resolved, so the draws are copied on the thread pool once each one's place
            // in the list and its deformation are reserved.
            let mut fills = Vec::with_capacity(renderables.len());
            // The fill each draw comes from.
            let mut owners: Vec<u32> = Vec::with_capacity(renderables.len());
            let mut total = 0usize;
            // Entities with levels of detail choose them once the draws are copied.
            let mut lods: Vec<(usize, &CachedLod, Mat4, EntityId)> = Vec::new();
            for (&(id, mr, transform, _, skinned, handle), cached) in renderables.iter().zip(&hits)
            {
                let Some(cached) = *cached else { continue };
                if let Some(lod) = &cached.lod {
                    lods.push((total, lod, transform, id));
                }
                let mark = self.deform_frame.mark();
                let deform = cached.deform.as_ref().and_then(|(model, node)| {
                    self.deform_frame
                        .reserve(world, id, skinned, model, *node, transform)
                });
                let (_, skin_job) = self.deform_frame.reserved_since(mark);
                let count = cached.items.len();
                let kind = if cached.deform.is_some() {
                    volatile.push(id);
                    DrawKind::Deformed
                } else if cached.lod.is_some() {
                    volatile.push(id);
                    DrawKind::Lod
                } else {
                    DrawKind::Rigid
                };
                entities.push(RetainedEntity {
                    id,
                    first: total as u32,
                    count: count as u32,
                    handle,
                    kind,
                    skin_job,
                    lod: NO_LOD,
                });
                owners.extend(std::iter::repeat_n(fills.len() as u32, count));
                fills.push(CachedFill {
                    first: total,
                    items: &cached.items,
                    transform,
                    deform,
                    fade: cached.lod.is_none().then_some(mr.fade),
                });
                total += count;
            }
            fill_draws(&mut self.draws, &fills, &owners);
            let selector = LodSelector {
                view: self.lod_view,
                overrides: &self.lod_overrides,
                dt: self.lod_dt,
            };
            for (first, lod, transform, id) in lods {
                let chosen = selector.select(
                    &mut self.lod_views,
                    camera,
                    id,
                    &lod.component,
                    Some(lod.bounds),
                    &transform,
                );
                let count = lod.draw_count() as usize;
                lod.place(
                    &mut self.draws[first..first + count],
                    transform,
                    chosen,
                    0,
                    None,
                );
            }
        } else {
            let mut cached = std::mem::take(&mut self.cache_hits);
            cached.clear();
            cached.extend(hits.iter().map(Option::is_some));
            drop(hits);
            for (renderable, &hit) in renderables.into_iter().zip(&cached) {
                let (id, first, handle) = (renderable.0, self.draws.len(), renderable.5);
                let mark = self.deform_frame.mark();
                let kind = self.extract_renderable(ctx, world, assets, camera, renderable, hit);
                let (reserved, skin_job) = self.deform_frame.reserved_since(mark);
                if reserved {
                    self.deform_frame.note_reserved(kind == DrawKind::Deformed);
                }
                if kind.volatile() {
                    volatile.push(id);
                }
                entities.push(RetainedEntity {
                    id,
                    first: first as u32,
                    count: (self.draws.len() - first) as u32,
                    handle,
                    kind,
                    skin_job,
                    lod: NO_LOD,
                });
            }
            self.cache_hits = cached;
        }
        drop(query);
        // Entries of entities that were not drawn this time go: hidden and inactive ones
        // once they outnumber the rest, despawned ones at once (as the incremental path
        // does), since they may hold the last reference to a replaced generated mesh
        // whose GPU mesh is freed when nothing else holds it.
        let now = self.extract_count;
        if self.draw_cache.len() > 64 + 2 * self.draws.len() {
            self.draw_cache.retain(|_, c| *c.last_used.get_mut() == now);
        } else if self.draw_cache.len() > drawn_entities {
            self.draw_cache
                .retain(|id, c| *c.last_used.get_mut() == now || world.contains(*id));
        }
        self.delta.revision += 1;
        self.delta.base = None;
        self.delta.kept = 0;
        self.delta.changed.clear();
        self.delta.added = 0;
        self.retained = Some(RetainedDraws {
            // Replaced by the caller (or the whole entry dropped without a cursor).
            cursor: world.change_cursor(),
            contents: world.content_cursor(),
            view,
            epoch: self.draw_epoch,
            entities,
            volatile,
            mesh_draws: self.draws.len(),
            holes: BTreeMap::new(),
            hole_draws: 0,
            spare,
            lods: Vec::new(),
            free_lods: Vec::new(),
            lod_camera: None,
        });
    }

    /// Extracts again only what changed since the last extraction (see [`Edits`]),
    /// rewriting the draws in place in the retained list and splicing in or out the
    /// entities that start or stop being drawn (see [`RetainedDraws`]). Unless it returns
    /// [`Redo::Done`], [`Self::extract_all`] must follow.
    fn extract_changes(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        camera: &CameraDesc,
        inactive: &IdSet,
        edits: Edits<'_>,
    ) -> Redo {
        let Some(mut retained) = self.retained.take() else {
            return Redo::TooMany;
        };
        let kept = retained.mesh_draws as u32;
        let redo = self.redo_entities(ctx, world, assets, camera, inactive, edits, &mut retained);
        if redo == Redo::Done {
            self.delta.revision += 1;
            self.delta.base = Some(self.delta.revision - 1);
            self.delta.kept = kept;
            self.delta.added = retained.mesh_draws - kept as usize;
        }
        self.retained = Some(retained);
        redo
    }

    /// The work of [`Self::extract_changes`] (`retained` taken out of `self`).
    ///
    /// Entities go one of two ways. The *slow* way extracts an entity again from its
    /// components, as a full extraction would: everything an edit may have changed (with
    /// the subtrees that follow it) and the entities resolved every frame
    /// ([`DrawKind::Volatile`]). The *fast* way only gives the entity's kept draws their
    /// new world matrix and deformation: the deformed entities that were not edited, and
    /// with [`Edits::Content`] every other kept entity. It reads the world transform
    /// through the handle kept with the entity and nothing else (no draw cache lookup, no
    /// mesh renderer comparison); while the deformed entities stay the same their
    /// deformation is kept too ([`DeformFrame::keep`]).
    #[allow(clippy::too_many_arguments)]
    fn redo_entities(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        camera: &CameraDesc,
        inactive: &IdSet,
        edits: Edits<'_>,
        retained: &mut RetainedDraws,
    ) -> Redo {
        let _scope = ember_core::profiler::scope("extract: kept draws");
        // Everything whose draws, world transform or activation follow an edit, ascending.
        let (affected, every_matrix) = match edits {
            Edits::Logged(ids) => (world.with_subtrees(ids), false),
            Edits::Content(contents) => {
                let mut affected = world.with_subtrees(&contents.reaching);
                if !contents.edited.is_empty() {
                    affected.extend_from_slice(&contents.edited);
                    affected.sort_unstable();
                    affected.dedup();
                }
                (affected, true)
            }
        };
        if affected.len() > world.len() / 2 + 64 {
            // Most of the world (a moved level root): the full extraction checks its
            // cache on the thread pool.
            return Redo::TooMany;
        }
        // The kept entities that only take their new matrices (indices into
        // `retained.entities`, ascending), and the volatile ones extracted again in full.
        let mut fast: Vec<u32> = Vec::with_capacity(if every_matrix {
            retained.entities.len()
        } else {
            0
        });
        let mut slow_volatile: Vec<EntityId> = Vec::new();
        {
            let mut edited = affected.iter().peekable();
            let mut not_edited = |id: EntityId| {
                while edited.next_if(|&&a| a < id).is_some() {}
                edited.peek() != Some(&&id)
            };
            let mut sort = |i: usize, e: &RetainedEntity| match e.kind {
                DrawKind::Volatile => slow_volatile.push(e.id),
                _ if not_edited(e.id) => fast.push(i as u32),
                // Edited: extracted again with the other edited entities.
                _ => {}
            };
            if every_matrix {
                for (i, e) in retained.entities.iter().enumerate() {
                    sort(i, e);
                }
            } else {
                let mut from = 0;
                for &id in &retained.volatile {
                    if let Some(i) = gallop(&retained.entities, from, id) {
                        sort(i, &retained.entities[i]);
                        from = i + 1;
                    }
                }
            }
        }
        self.draws.truncate(retained.mesh_draws);
        self.delta.changed.clear();
        let keeping = self.deform_frame.keep(world);
        let interpolated = has_interpolation(world);

        // The fast way. Entities whose handle or cached draws turn out not to be what was
        // kept (which the logs should rule out) go the slow way.
        let mut demoted: Vec<EntityId> = Vec::new();
        // The camera's levels of detail chosen in earlier frames stand while the camera
        // keeps its projection and stays within their slack (see `RetainedLod`); a new
        // projection or editor override makes them all again.
        let lod_camera = (lod_camera_key(camera), self.lod_overrides_gen);
        let lods_stand = retained.lod_camera == Some(lod_camera) && self.lod_overrides.is_empty();
        retained.lod_camera = Some(lod_camera);
        {
            let globals = world
                .ecs()
                .view::<(&Uid, Option<&GlobalTransform>, hecs::Satisfies<&Skin>)>();
            for &i in &fast {
                let e = retained.entities[i as usize];
                // Not edited, so not moved (the change log names whatever moved, as for
                // the rigid entities this loop does not visit).
                if e.kind == DrawKind::Lod
                    && lods_stand
                    && !every_matrix
                    && retained
                        .lods
                        .get(e.lod as usize)
                        .is_some_and(|l| l.stands(camera.position))
                {
                    continue;
                }
                let Some((uid, global, skinned)) = globals.get(e.handle) else {
                    demoted.push(e.id);
                    continue;
                };
                if uid.0 != e.id {
                    demoted.push(e.id);
                    continue;
                }
                let transform = if interpolated {
                    render_transform(world, e.id).matrix()
                } else {
                    global.map_or(Mat4::IDENTITY, GlobalTransform::matrix)
                };
                if e.kind == DrawKind::Lod {
                    let state = retained.lods.get(e.lod as usize);
                    if lods_stand
                        && state
                            .is_some_and(|l| l.transform == transform && l.stands(camera.position))
                    {
                        continue;
                    }
                    // The camera's level is chosen again, the views and capture ranges of
                    // every level follow.
                    let lod = self
                        .draw_cache
                        .get(&e.id)
                        .filter(|c| c.epoch == self.draw_epoch)
                        .and_then(|c| c.lod.as_ref())
                        .filter(|l| l.draw_count() == e.count);
                    let Some(lod) = lod else {
                        demoted.push(e.id);
                        continue;
                    };
                    let selector = LodSelector {
                        view: self.lod_view,
                        overrides: &self.lod_overrides,
                        dt: self.lod_dt,
                    };
                    let (chosen, same) = selector.select_again(
                        &mut self.lod_views,
                        camera,
                        e.id,
                        &lod.component,
                        Some(lod.bounds),
                        &transform,
                    );
                    // How far the camera may go before it must be chosen again (not while
                    // a cross-fade runs or the editor overrides it).
                    let slack = if chosen.1.is_none() && !self.lod_overrides.contains_key(&e.id) {
                        let (centre, radius) = crate::lod::bounding_sphere(&lod.bounds, &transform);
                        crate::lod::choice_slack(&lod.component, chosen.0, camera, centre, radius)
                    } else {
                        0.0
                    };
                    let state = RetainedLod {
                        transform,
                        eye: camera.position,
                        slack,
                    };
                    match retained.lods.get_mut(e.lod as usize) {
                        Some(kept) => *kept = state,
                        None => {
                            let slot = match retained.free_lods.pop() {
                                Some(slot) => {
                                    retained.lods[slot as usize] = state;
                                    slot
                                }
                                None => {
                                    retained.lods.push(state);
                                    (retained.lods.len() - 1) as u32
                                }
                            };
                            retained.entities[i as usize].lod = slot;
                        }
                    }
                    let first = e.first as usize;
                    // The draws are last frame's for this view: a still entity whose
                    // choice stands keeps them.
                    if same
                        && self
                            .draws
                            .get(first)
                            .is_some_and(|d| d.transform == transform)
                    {
                        continue;
                    }
                    lod.place(
                        &mut self.draws[first..first + e.count as usize],
                        transform,
                        chosen,
                        first,
                        Some(&mut self.delta.changed),
                    );
                    continue;
                }
                // `None`: the draws keep their deformation.
                let mut deform = None;
                if e.kind == DrawKind::Deformed {
                    if keeping {
                        if e.skin_job != NO_SKIN_JOB {
                            self.deform_frame.move_skin(e.skin_job, transform);
                        }
                    } else {
                        let cached = self
                            .draw_cache
                            .get(&e.id)
                            .filter(|c| c.epoch == self.draw_epoch)
                            .and_then(|c| c.deform.as_ref());
                        let Some((model, node)) = cached else {
                            demoted.push(e.id);
                            continue;
                        };
                        let mark = self.deform_frame.mark();
                        deform = Some(
                            self.deform_frame
                                .reserve(world, e.id, skinned, model, *node, transform),
                        );
                        let (_, skin_job) = self.deform_frame.reserved_since(mark);
                        retained.entities[i as usize].skin_job = skin_job;
                    }
                }
                let first = e.first as usize;
                for (k, draw) in self.draws[first..first + e.count as usize]
                    .iter_mut()
                    .enumerate()
                {
                    let moved = draw.transform != transform;
                    let deformed = deform.is_some_and(|d| d != draw.deform);
                    if moved || deformed {
                        draw.transform = transform;
                        if let Some(d) = deform {
                            draw.deform = d;
                        }
                        self.delta.changed.push((first + k) as u32);
                    }
                }
            }
        }

        // The slow way, in ascending id order (entities that start being drawn are merged
        // into the list in that order).
        let mut slow = affected;
        if !slow_volatile.is_empty() || !demoted.is_empty() {
            slow.extend_from_slice(&slow_volatile);
            slow.extend_from_slice(&demoted);
            slow.sort_unstable();
            slow.dedup();
        }
        let renderers = world.ecs().view::<(
            &MeshRenderer,
            Option<&GlobalTransform>,
            Option<&Lod>,
            hecs::Satisfies<&Skin>,
        )>();
        // Entities that start being drawn (ascending, like `slow`), and whether any entity
        // stopped being drawn or changed whether it is volatile.
        let mut added: Vec<RetainedEntity> = Vec::new();
        let (mut removed, mut volatile_changed) = (false, false);
        self.lod_redone.clear();
        self.lod_redone.extend_from_slice(&slow);
        for id in slow {
            let index = retained.entities.binary_search_by_key(&id, |e| e.id).ok();
            if let Some(i) = index {
                if retained.entities[i].kind == DrawKind::Deformed {
                    // Its kept deformation is no longer its draws'.
                    self.deform_frame.release(retained.entities[i].skin_job);
                }
                // Its level of detail is chosen again below.
                let mut entry = retained.entities[i];
                retained.forget_lod(&mut entry);
                retained.entities[i] = entry;
            }
            let handle = world.handle(id);
            let drawn = handle
                .and_then(|h| renderers.get(h).map(|r| (h, r)))
                .filter(|(_, (mr, ..))| mr.visible && !inactive.contains(&id));
            let Some((handle, (mr, global, lod, skinned))) = drawn else {
                if handle.is_none() {
                    // Despawned: its cached draws can go (hidden and inactive entities
                    // keep theirs for when they come back).
                    self.draw_cache.remove(&id);
                }
                if let Some(i) = index {
                    // Stops being drawn: its draws become a hole.
                    let entry = retained.entities[i];
                    retained.free(
                        &mut self.draws,
                        &mut self.delta.changed,
                        entry.first,
                        entry.count,
                    );
                    retained.entities[i].count = REMOVED;
                    removed = true;
                    volatile_changed |= entry.kind.volatile();
                }
                continue;
            };
            let transform = if interpolated {
                render_transform(world, id).matrix()
            } else {
                global.map_or(Mat4::IDENTITY, GlobalTransform::matrix)
            };
            let hit = self
                .draw_cache
                .get(&id)
                .is_some_and(|c| c.made_for(self.draw_epoch, mr, lod));
            let first = self.draws.len();
            let mark = self.deform_frame.mark();
            let kind = self.extract_renderable(
                ctx,
                world,
                assets,
                camera,
                (id, mr, transform, lod, skinned, handle),
                hit,
            );
            let (reserved, skin_job) = self.deform_frame.reserved_since(mark);
            if reserved {
                self.deform_frame.note_reserved(kind == DrawKind::Deformed);
            }
            let count = (self.draws.len() - first) as u32;
            match index.map(|i| (i, retained.entities[i])) {
                Some((i, entry)) if entry.count == count => {
                    // Only draws that differ are reported (an edit that changed nothing
                    // drawn, a volatile entity standing still, keeps the renderer's work).
                    let start = entry.first as usize;
                    for k in 0..count as usize {
                        if self.draws[first + k] != self.draws[start + k] {
                            self.draws[start + k] = self.draws[first + k];
                            self.delta.changed.push((start + k) as u32);
                        }
                    }
                    self.draws.truncate(first);
                    volatile_changed |= kind.volatile() != entry.kind.volatile();
                    retained.entities[i] = RetainedEntity {
                        handle,
                        kind,
                        skin_job,
                        ..entry
                    };
                }
                slot => {
                    // Starts being drawn or draws a different number of primitives: into a
                    // free range of its size, else it stays where it was appended.
                    if let Some((_, entry)) = slot {
                        retained.free(
                            &mut self.draws,
                            &mut self.delta.changed,
                            entry.first,
                            entry.count,
                        );
                    }
                    let placed = match retained.take_hole(count) {
                        Some(start) => {
                            let (start, n) = (start as usize, count as usize);
                            self.draws.copy_within(first..first + n, start);
                            self.delta.changed.extend(start as u32..(start + n) as u32);
                            self.draws.truncate(first);
                            start as u32
                        }
                        None => first as u32,
                    };
                    let entry = RetainedEntity {
                        id,
                        first: placed,
                        count,
                        handle,
                        kind,
                        skin_job,
                        lod: NO_LOD,
                    };
                    match slot {
                        Some((i, old)) => {
                            volatile_changed |= kind.volatile() != old.kind.volatile();
                            retained.entities[i] = entry;
                        }
                        None => {
                            volatile_changed |= kind.volatile();
                            added.push(entry);
                        }
                    }
                }
            }
        }
        drop(renderers);
        if removed {
            retained.entities.retain(|e| e.count != REMOVED);
        }
        if !added.is_empty() {
            merge_by_id(&mut retained.entities, &added, &mut retained.spare);
        }
        if volatile_changed {
            retained.volatile.clear();
            retained.volatile.extend(
                retained
                    .entities
                    .iter()
                    .filter(|e| e.kind.volatile())
                    .map(|e| e.id),
            );
        }
        retained.mesh_draws = self.draws.len();
        // Holes and the ranges they were filled from are reported out of order.
        self.delta.changed.sort_unstable();
        self.delta.changed.dedup();
        if retained.fragmented() {
            Redo::Fragmented
        } else {
            Redo::Done
        }
    }

    /// Appends the draws of one renderable: its cached draws when `hit` (they are valid),
    /// else resolved from its mesh renderer (and cached when they can be). Returns how
    /// its draws are made again next frame: cached (rigid or deformed: its palette and
    /// weights are reserved per frame) or volatile, extracted again every frame even when
    /// nothing about it is edited (a level of detail follows the camera; a custom shader
    /// is never cached).
    #[inline]
    fn extract_renderable(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        camera: &CameraDesc,
        renderable: Renderable<'_>,
        hit: bool,
    ) -> DrawKind {
        let (id, mr, transform, _, skinned, _) = renderable;
        // Resolving an earlier entity may have replaced an asset (a new epoch). One
        // lookup per hit: the cache, the draw list and the deformation buffers are
        // borrowed side by side.
        if hit
            && let Some(cached) = self.draw_cache.get_mut(&id)
            && cached.epoch == self.draw_epoch
            // A lightmapped mesh that moved is stale: resolve it again (without).
            && !cached
                .items
                .iter()
                .any(|i| i.lightmap.is_some() && !same_place(&i.transform, &transform))
        {
            *cached.last_used.get_mut() = self.extract_count;
            if let Some(lod) = &cached.lod {
                let first = self.draws.len();
                self.draws.extend_from_slice(&cached.items);
                let selector = LodSelector {
                    view: self.lod_view,
                    overrides: &self.lod_overrides,
                    dt: self.lod_dt,
                };
                let chosen = selector.select(
                    &mut self.lod_views,
                    camera,
                    id,
                    &lod.component,
                    Some(lod.bounds),
                    &transform,
                );
                lod.place(&mut self.draws[first..], transform, chosen, 0, None);
                return DrawKind::Lod;
            }
            let deform = cached.deform.as_ref().and_then(|(model, node)| {
                self.deform_frame
                    .reserve(world, id, skinned, model, *node, transform)
            });
            let fade = mr.fade;
            self.draws.extend(cached.items.iter().map(|item| DrawItem {
                transform,
                deform,
                fade,
                ..*item
            }));
            return if cached.deform.is_some() {
                DrawKind::Deformed
            } else {
                DrawKind::Rigid
            };
        }
        self.resolve_renderable(ctx, world, assets, camera, renderable)
    }

    /// [`Self::extract_renderable`] for a renderable whose cached draws are not valid:
    /// resolves them from the mesh renderer and caches them when they can be.
    fn resolve_renderable(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        camera: &CameraDesc,
        renderable: Renderable<'_>,
    ) -> DrawKind {
        if let Some(kind) = self.resolve_lod_levels(ctx, world, assets, camera, renderable) {
            return kind;
        }
        let (id, mr, transform, lod, ..) = renderable;
        let cacheable = lod.is_none();
        let first = self.draws.len();
        let (mesh, fading) = match &lod {
            Some(lod) => {
                let (choice, fade) =
                    self.select_lod(ctx, assets, camera, id, lod, &mr.mesh, &transform);
                let mesh = self.lod_mesh(ctx, assets, lod, &mr.mesh, choice);
                // A fade between two levels that draw the same mesh is no fade.
                let fading = fade.and_then(|f| {
                    let old = self.lod_mesh(ctx, assets, lod, &mr.mesh, f.from);
                    (old != mesh).then_some((old, f.fades()))
                });
                (mesh, fading)
            }
            None => (Some(&mr.mesh), None),
        };
        // Without a level of detail the mesh renderer's own fade (set by scripts) applies.
        let own_fade = if lod.is_none() { mr.fade } else { 0.0 };
        let (fade_in, fade_out) = fading.map_or((own_fade, 0.0), |(_, fades)| fades);
        if let Some(mesh) = mesh {
            self.push_mesh(ctx, world, assets, id, mr, mesh, transform, fade_in);
        }
        if let Some((Some(old), _)) = fading {
            self.push_mesh(ctx, world, assets, id, mr, old, transform, fade_out);
        }
        // Only entities with a mesh of their own are cached (no level of detail): the
        // deforming node is the mesh renderer's own.
        let deform = match mesh {
            Some(MeshSource::Gltf { path, node }) if cacheable => self
                .model(ctx, assets, path)
                .filter(|m| {
                    m.nodes
                        .get(*node)
                        .is_some_and(|n| n.skin.is_some() || !n.weights.is_empty())
                })
                .map(|m| (m, *node)),
            _ => None,
        };
        let items = &self.draws[first..];
        if cacheable && items.iter().all(|d| d.material.custom.is_none()) {
            let kind = if deform.is_some() {
                DrawKind::Deformed
            } else {
                DrawKind::Rigid
            };
            self.draw_cache.insert(
                id,
                CachedDraws {
                    mesh_renderer: mr.clone(),
                    deform,
                    epoch: self.draw_epoch,
                    last_used: AtomicU64::new(self.extract_count),
                    items: items.to_vec(),
                    lod: None,
                },
            );
            kind
        } else {
            self.draw_cache.remove(&id);
            DrawKind::Volatile
        }
    }

    /// [`Self::resolve_renderable`] for a renderable with a [`Lod`] whose levels are all
    /// loaded: appends the draws of every level (see [`CachedLod`]), placed for this frame,
    /// and caches them unless they deform (skin or morph targets: their deformation is
    /// this frame's) or a custom shader draws them, which are resolved again every frame.
    /// The levels of a skinned entity share one palette (they bind the same skin), so a
    /// skinned object costs its extra levels' draws, not a skin each. `None` (nothing
    /// appended) for other renderables.
    fn resolve_lod_levels(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        camera: &CameraDesc,
        (id, mr, transform, lod, ..): Renderable<'_>,
    ) -> Option<DrawKind> {
        let lod = lod?;
        let levels = lod.level_count();
        let mut deforming = false;
        for level in 0..=levels {
            if let MeshSource::Gltf { path, node } = lod.mesh(level, &mr.mesh)? {
                let model = self.model(ctx, assets, path)?;
                deforming |= model
                    .nodes
                    .get(*node)
                    .is_some_and(|n| n.skin.is_some() || !n.weights.is_empty());
            }
        }
        let bounds = self.mesh_bounds(ctx, assets, &mr.mesh)?;
        self.deform_frame.share_skin(Some(id));
        let first = self.draws.len();
        let mut spans: Vec<LodSpan> = Vec::new();
        let mut last: Option<&MeshSource> = None;
        for level in 0..=levels {
            let Some(mesh) = self.lod_mesh(ctx, assets, lod, &mr.mesh, LodChoice::Level(level))
            else {
                continue;
            };
            if let Some(span) = spans.last_mut()
                && last == Some(mesh)
            {
                span.coarsest = level;
                continue;
            }
            let start = self.draws.len();
            self.push_mesh(ctx, world, assets, id, mr, mesh, transform, 0.0);
            spans.push(LodSpan {
                finest: level,
                coarsest: level,
                first: (start - first) as u32,
                count: (self.draws.len() - start) as u32,
            });
            last = Some(mesh);
        }
        self.deform_frame.share_skin(None);
        let cached = CachedLod {
            component: lod.clone(),
            bounds,
            spans,
        };
        let selector = LodSelector {
            view: self.lod_view,
            overrides: &self.lod_overrides,
            dt: self.lod_dt,
        };
        let chosen = selector.select(
            &mut self.lod_views,
            camera,
            id,
            lod,
            Some(bounds),
            &transform,
        );
        cached.place(&mut self.draws[first..], transform, chosen, 0, None);
        let items = &self.draws[first..];
        if deforming || items.iter().any(|d| d.material.custom.is_some()) {
            self.draw_cache.remove(&id);
            return Some(DrawKind::Volatile);
        }
        self.draw_cache.insert(
            id,
            CachedDraws {
                mesh_renderer: mr.clone(),
                deform: None,
                epoch: self.draw_epoch,
                last_used: AtomicU64::new(self.extract_count),
                items: items.to_vec(),
                lod: Some(cached),
            },
        );
        Some(DrawKind::Lod)
    }

    /// Appends the draws of `mesh` (the mesh renderer's own mesh or one of its LOD levels)
    /// with the mesh renderer's material.
    #[allow(clippy::too_many_arguments)]
    fn push_mesh(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        id: EntityId,
        mr: &MeshRenderer,
        mesh: &MeshSource,
        transform: Mat4,
        fade: f32,
    ) {
        let first = self.draws.len();
        self.push_mesh_draws(ctx, world, assets, id, mr, mesh, transform, fade);
        if mr.lightmap.enabled {
            // Levels of detail have a lightmap per level (`lightmaps::lightmap_slot`); a
            // mesh no level draws gets none.
            let level = world
                .get::<Lod>(id)
                .map(|lod| lod_level_of(&lod, &mr.mesh, mesh).unwrap_or(usize::MAX));
            self.apply_lightmaps(id, mr.lightmap, mesh, &transform, first, level);
        }
    }

    /// [`Self::push_mesh`] without lightmaps.
    #[allow(clippy::too_many_arguments)]
    fn push_mesh_draws(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        assets: &dyn AssetSource,
        id: EntityId,
        mr: &MeshRenderer,
        mesh: &MeshSource,
        transform: Mat4,
        fade: f32,
    ) {
        // Painted colours belong to the renderer's own mesh, not its other levels of detail.
        let paint = (std::ptr::eq(mesh, &mr.mesh) && !mr.vertex_paint.is_empty())
            .then_some(&mr.vertex_paint);
        match mesh {
            MeshSource::Primitive(p) => {
                let mesh = match paint.and_then(|v| self.painted_part(ctx, assets, mesh, v, 0)) {
                    Some(painted) => painted,
                    None => self.primitive(ctx, *p),
                };
                let source = self.asset_material(assets, mr).unwrap_or_else(|| {
                    let mut m = mr.material.clone();
                    mr.material_overrides.apply(&mut m);
                    m
                });
                let material = self.material(ctx, assets, &source);
                self.draws.push(DrawItem {
                    mesh,
                    material,
                    transform,
                    cast_shadows: mr.cast_shadows,
                    single_sided_shadows: !mr.double_sided_shadows,
                    decal_layers: mr.decal_layers,
                    deform: None,
                    fade,
                    lod: DrawLod::ALL,
                    lightmap: None,
                });
            }
            MeshSource::Generated(m) => {
                let handle = match paint.and_then(|v| self.painted_part(ctx, assets, mesh, v, 0)) {
                    Some(painted) => painted,
                    None => self.generated(ctx, m),
                };
                let source = self.asset_material(assets, mr).unwrap_or_else(|| {
                    let mut m = mr.material.clone();
                    mr.material_overrides.apply(&mut m);
                    m
                });
                let material = self.material(ctx, assets, &source);
                self.draws.push(DrawItem {
                    mesh: handle,
                    material,
                    transform,
                    cast_shadows: mr.cast_shadows,
                    single_sided_shadows: !mr.double_sided_shadows,
                    decal_layers: mr.decal_layers,
                    deform: None,
                    fade,
                    lod: DrawLod::ALL,
                    lightmap: None,
                });
            }
            MeshSource::Editable(m) => {
                // Slot 0 and slots without an asset use the renderer's own material
                // (its asset or the inline one); slot `n` its `material_slots[n]` asset.
                let main = self.asset_material(assets, mr).unwrap_or_else(|| {
                    let mut m = mr.material.clone();
                    mr.material_overrides.apply(&mut m);
                    m
                });
                let main = self.material(ctx, assets, &main);
                for (part, (slot, handle)) in self.editable(ctx, m).into_iter().enumerate() {
                    let handle = paint
                        .and_then(|v| self.painted_part(ctx, assets, mesh, v, part))
                        .unwrap_or(handle);
                    let material = mr
                        .material_slots
                        .get(slot as usize)
                        .and_then(|p| p.as_deref())
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                        .and_then(|p| self.slot_material(assets, mr, &p))
                        .map_or(main, |m| self.material(ctx, assets, &m));
                    self.draws.push(DrawItem {
                        mesh: handle,
                        material,
                        transform,
                        cast_shadows: mr.cast_shadows,
                        single_sided_shadows: !mr.double_sided_shadows,
                        decal_layers: mr.decal_layers,
                        deform: None,
                        fade,
                        lod: DrawLod::ALL,
                        lightmap: None,
                    });
                }
            }
            MeshSource::Gltf { path, node } => {
                let Some(model) = self.model(ctx, assets, path) else {
                    return;
                };
                let Some(n) = model.nodes.get(*node) else {
                    return;
                };
                let remap = self
                    .models
                    .get(path.as_str())
                    .map_or_else(|| Arc::from(Vec::new()), |c| Arc::clone(&c.remap));
                // Precedence: the primitive's slot asset, the material asset, the inline
                // override, the model's material remap, then the glTF's own (see
                // `MeshRenderer::material_slots`).
                let override_material = match self.asset_material(assets, mr) {
                    Some(m) => Some(self.material(ctx, assets, &m)),
                    None => mr.material.override_asset.then(|| {
                        let mut m = mr.material.clone();
                        mr.material_overrides.apply(&mut m);
                        self.material(ctx, assets, &m)
                    }),
                };
                // A coarser LOD mesh is skinned only when it uses the same skin as the mesh
                // renderer's (the `Skin` component's joints belong to that one).
                let deform = if same_skin(&model, &mr.mesh, path, *node) {
                    let skinned = world.has::<Skin>(id);
                    self.deform_frame
                        .reserve(world, id, skinned, &model, *node, transform)
                } else {
                    None
                };
                for (index, (gpu_mesh, asset_material)) in n.primitives.iter().enumerate() {
                    // Deformed (skinned, morphed) meshes keep their own colours.
                    let gpu_mesh = match paint.filter(|_| deform.is_none()) {
                        Some(v) => self
                            .painted_part(ctx, assets, mesh, v, index)
                            .unwrap_or(*gpu_mesh),
                        None => *gpu_mesh,
                    };
                    let slot = slot_asset(&model, mr, path, *node, index)
                        .and_then(|p| self.slot_material(assets, mr, p));
                    // Below the instance's own choices: the model's material remap
                    // (its import settings), then the glTF's own material.
                    let remapped = if slot.is_none() && override_material.is_none() {
                        n.primitive_materials
                            .get(index)
                            .copied()
                            .flatten()
                            .and_then(|g| remap.get(g).cloned().flatten())
                            .and_then(|p| self.slot_material(assets, mr, &p))
                    } else {
                        None
                    };
                    let material = match (slot.or(remapped), &override_material) {
                        (Some(m), _) => self.material(ctx, assets, &m),
                        (None, Some(m)) => *m,
                        (None, None) => {
                            // The entity's shader applies to the model's own materials
                            // too (wind on an imported tree).
                            let mut params = layer_params(*asset_material, mr);
                            self.shaders.apply(
                                ctx,
                                &mut self.renderer,
                                assets,
                                &mr.material,
                                &mut params,
                                &mut self.errors,
                            );
                            params
                        }
                    };
                    self.draws.push(DrawItem {
                        mesh: gpu_mesh,
                        material,
                        transform,
                        cast_shadows: mr.cast_shadows,
                        single_sided_shadows: !mr.double_sided_shadows,
                        decal_layers: mr.decal_layers,
                        deform,
                        fade,
                        lod: DrawLod::ALL,
                        lightmap: None,
                    });
                }
            }
        }
    }

    /// Whether `mesh` names something drawable: a node of a loaded model that exists (a
    /// model that fails to load counts as missing); other sources always exist.
    fn mesh_node_exists(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        mesh: &MeshSource,
    ) -> bool {
        match mesh {
            MeshSource::Gltf { path, node } => self
                .model(ctx, assets, path)
                .is_some_and(|m| *node < m.nodes.len()),
            _ => true,
        }
    }

    /// The mesh drawn for `choice` of `lod`. A level whose model node is gone (its model now
    /// generates fewer levels than the component was made for) draws the next finer level
    /// that exists instead of nothing.
    fn lod_mesh<'a>(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        lod: &'a Lod,
        lod0: &'a MeshSource,
        choice: LodChoice,
    ) -> Option<&'a MeshSource> {
        match choice {
            LodChoice::Level(i) => (0..=i)
                .rev()
                .filter_map(|level| lod.mesh(level, lod0))
                .find(|mesh| self.mesh_node_exists(ctx, assets, mesh)),
            LodChoice::Culled => None,
        }
    }

    /// What a [`Lod`] draws this frame for `camera`, with hysteresis against the previous
    /// frame's choice of the same view (an editor preview override wins), and the live
    /// view's cross-fade from an earlier choice. The bounds of the mesh renderer's own mesh
    /// `lod0` measure it; an entity whose mesh is not loaded yet keeps full detail.
    #[allow(clippy::too_many_arguments)]
    fn select_lod(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        camera: &CameraDesc,
        id: EntityId,
        lod: &Lod,
        lod0: &MeshSource,
        transform: &Mat4,
    ) -> (LodChoice, Option<crate::lod::LodFade>) {
        let bounds = if self.lod_overrides.contains_key(&id) {
            None
        } else {
            self.mesh_bounds(ctx, assets, lod0)
        };
        let selector = LodSelector {
            view: self.lod_view,
            overrides: &self.lod_overrides,
            dt: self.lod_dt,
        };
        selector.select(&mut self.lod_views, camera, id, lod, bounds, transform)
    }

    /// The level-of-detail cross-fade `id` drew in the last live frame, if it was fading.
    pub fn lod_fade(&self, id: EntityId) -> Option<crate::lod::LodFade> {
        self.lod_views[LodView::Live as usize]
            .choices
            .get(&id)
            .and_then(|(_, fade)| *fade)
    }

    /// The level of detail drawn for `id` by the last frame (`None` without a [`Lod`]).
    pub fn lod_choice(&self, id: EntityId) -> Option<LodChoice> {
        self.lod_views[self.lod_view as usize]
            .choices
            .get(&id)
            .map(|(choice, _)| *choice)
    }

    /// Particles drawn by the last frame (after culling).
    pub fn drawn_particle_count(&self) -> usize {
        self.renderer.drawn_particle_count()
    }

    /// Trail strip vertices drawn by the last frame (after culling).
    pub fn drawn_trail_vertex_count(&self) -> usize {
        self.renderer.drawn_trail_vertex_count()
    }

    /// GPU particle pool slots drawn by the last frame (emitters simulated on the GPU; see
    /// [`crate::particles::ParticleSystem::set_gpu`]).
    pub fn drawn_gpu_particle_slots(&self) -> usize {
        self.renderer.drawn_gpu_particle_slots()
    }

    /// GPU particle pools this renderer holds (one per GPU-simulated emitter it drew
    /// lately).
    pub fn gpu_particle_pool_count(&self) -> usize {
        self.renderer.gpu_particle_pool_count()
    }

    /// Draw calls, triangles and GPU pass timings of the last frame (see
    /// [`ember_renderer::FrameStats`]), with the timed draws named after their meshes
    /// ([`Self::mesh_label`]).
    pub fn frame_stats(&self) -> ember_renderer::FrameStats {
        let mut stats = self.renderer.frame_stats();
        for d in stats.gpu_draws.iter_mut().flatten() {
            d.label = self
                .mesh_label(d.mesh)
                .unwrap_or_else(|| "(generated mesh)".to_owned());
        }
        stats
    }

    /// A name for a mesh this renderer loaded: the primitive (`Cube`), or the model's path
    /// and node (`models/crate.glb: Lid`, with the primitive's index when the node has
    /// several). `None` for meshes made elsewhere (terrain, text, meshes the host created).
    /// A linear search, meant for reports.
    pub fn mesh_label(&self, mesh: MeshHandle) -> Option<String> {
        if let Some((p, _)) = self.primitives.iter().find(|(_, h)| **h == mesh) {
            return Some(format!("{p:?}"));
        }
        let mut models: Vec<(&String, &Arc<ImportedModel>)> = self
            .models
            .iter()
            .filter_map(|(path, c)| c.model.as_ref().map(|m| (path, m)))
            .collect();
        // Several paths can share a mesh only through reloads; report the first by name.
        models.sort_by(|a, b| a.0.cmp(b.0));
        for (path, model) in models {
            for node in &model.nodes {
                let Some(i) = node.primitives.iter().position(|(h, _)| *h == mesh) else {
                    continue;
                };
                return Some(if node.primitives.len() > 1 {
                    format!("{path}: {} [{i}]", node.name)
                } else {
                    format!("{path}: {}", node.name)
                });
            }
        }
        None
    }

    /// Turns GPU pass timing on or off (off by default; see
    /// [`ember_renderer::Renderer::set_gpu_timing`]).
    pub fn set_gpu_timing(&mut self, timing: ember_renderer::GpuTiming) {
        self.renderer.set_gpu_timing(timing);
    }

    /// Whether draws leave out the faces facing away from the camera by direction (on by
    /// default; see [`ember_renderer::Renderer::set_facing_culling`]).
    pub fn set_facing_culling(&mut self, enabled: bool) {
        self.renderer.set_facing_culling(enabled);
    }

    /// Whether the prepass and shadow draws of opaque rigid meshes read the slim vertex
    /// stream (on by default; see [`ember_renderer::Renderer::set_slim_vertex_streams`]).
    pub fn set_slim_vertex_streams(&mut self, enabled: bool) {
        self.renderer.set_slim_vertex_streams(enabled);
    }

    /// Renders live frames ([`Self::prepare`] / [`Self::prepare_extracted`] and
    /// [`Self::record`]) at `scale` times the target's resolution and resamples them to it;
    /// the HUD is drawn over the result at full resolution. See
    /// [`ember_renderer::Renderer::set_render_scale`].
    pub fn set_render_scale(&mut self, scale: f32) {
        self.renderer.set_render_scale(scale);
    }

    /// Keeps GPU pass timing on for the next frames (see
    /// [`ember_renderer::Renderer::request_gpu_timing`]).
    pub fn request_gpu_timing(&mut self) {
        self.renderer.request_gpu_timing();
    }

    /// Runs the exposure meter on every frame for tools (see
    /// [`ember_renderer::Renderer::set_exposure_metering`]).
    pub fn set_exposure_metering(&mut self, on: bool) {
        self.renderer.set_exposure_metering(on);
    }

    /// Whether the exposure meter runs on every frame.
    #[must_use]
    pub fn exposure_metering(&self) -> bool {
        self.renderer.exposure_metering()
    }

    /// What the exposure meter measured in a recent frame, in camera EV100 (see
    /// [`ExposureReading`]); `None` until metering or auto exposure produced a reading.
    #[must_use]
    pub fn exposure_reading(&self) -> Option<ExposureReading> {
        self.renderer
            .exposure_meter()
            .map(ExposureReading::from_meter)
    }

    /// The exposure the image is drawn with, in stops: the fixed exposure, and with auto
    /// exposure on what eye adaptation has reached (from the meter's latest reading, a
    /// frame or two behind, which suits a value that moves over seconds). Particles'
    /// exposure weight takes part of it back
    /// ([`ember_core::particles::ParticleEmitter::exposed_intensity`]).
    #[must_use]
    pub fn applied_exposure_ev(&self, env: &EnvironmentSettings) -> f32 {
        let fixed = env.effective_exposure_ev();
        if !env.auto_exposure.enabled {
            return fixed;
        }
        self.renderer
            .exposure_meter()
            .filter(|m| m.auto_exposure && m.applied_stops().is_finite())
            .map_or(fixed, ember_renderer::ExposureMeter::applied_stops)
    }

    /// Whether drawing the same view again would still change the image: screen-space GI
    /// or temporal fog is still averaging frames since the view, the settings or the scene
    /// last changed, eye adaptation is on its way, or a dynamic irradiance volume is
    /// capturing, relighting or blending (see [`ember_renderer::Renderer::settling`]). A
    /// host that draws only when something happens (a tool view that redraws on input)
    /// keeps drawing while this holds, so a still view never stops on a half-converged
    /// frame.
    #[must_use]
    pub fn settling(&self) -> bool {
        self.renderer.settling() || self.lighting.relighting(&self.renderer)
    }

    /// [`Self::exposure_reading`] after waiting for the readback in flight (tools and
    /// tests that render a frame and want its measurement at once).
    pub fn read_exposure_reading(&mut self, ctx: &GpuContext) -> Option<ExposureReading> {
        self.renderer
            .read_exposure_meter(ctx)
            .map(ExposureReading::from_meter)
    }

    /// Times each forward draw too while GPU timing is on (off by default; see
    /// [`ember_renderer::Renderer::set_draw_timing`]).
    pub fn set_draw_timing(&mut self, on: bool) {
        self.renderer.set_draw_timing(on);
    }

    /// Keeps GPU pass and draw timing on for the next frames (see
    /// [`ember_renderer::Renderer::request_draw_timing`]).
    pub fn request_draw_timing(&mut self) {
        self.renderer.request_draw_timing();
    }

    /// Gets the renderer ready to draw `settings`' scenes without stalling: compiles the
    /// mesh, shadow and sky pipelines for its anti-aliasing and renders one small frame
    /// of a lit cube offscreen (the frame passes create theirs). Call it where a pause
    /// is acceptable, e.g. on a worker thread while a window opens; afterwards the first
    /// real frames only upload the scene.
    pub fn warm_up(&mut self, ctx: &GpuContext, settings: &SceneSettings) {
        let msaa = render_settings(&settings.environment).msaa_sample_count();
        self.renderer.warm_up_pipelines(ctx, msaa);
        let (width, height) = (64, 48);
        let texture = ctx
            .device
            .create_texture(&ember_renderer::wgpu::TextureDescriptor {
                label: Some("warm-up target"),
                size: ember_renderer::wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: ember_renderer::wgpu::TextureDimension::D2,
                format: self.renderer.output_format(),
                usage: ember_renderer::wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
        let view = texture.create_view(&Default::default());
        let mut world = World::new();
        let cube = world.spawn_named("warm-up cube");
        let _ = world.insert(cube, Transform::default());
        let _ = world.insert(
            cube,
            MeshRenderer::primitive(Primitive::Cube, Material::default()),
        );
        world.update_global_transforms();
        let camera = CameraDesc::look_at(
            Vec3::new(2.0, 1.5, 3.0),
            Vec3::ZERO,
            std::f32::consts::FRAC_PI_3,
            0.1,
            100.0,
        );
        self.render(
            ctx,
            &world,
            settings,
            &NoAssets,
            camera,
            &[],
            &[],
            &[],
            &view,
            width,
            height,
        );
    }

    /// Renders `world` from `camera` into `target` (a `width`×`height` view
    /// of the renderer's output format). `overlay` lines are drawn without
    /// depth testing (editor gizmos, selection outlines).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
        camera: CameraDesc,
        lines: &[DebugLine],
        overlay: &[RDebugLine],
        ui: &[UiCommand],
        target: &ember_renderer::wgpu::TextureView,
        width: u32,
        height: u32,
    ) {
        let prepared = self.prepare(
            ctx, world, settings, assets, camera, lines, overlay, width, height,
        );
        let encoder = self.record(ctx, prepared, ui, target);
        let start = Instant::now();
        {
            let _submit = ember_core::profiler::scope("renderer: submit");
            ctx.queue.submit([encoder.finish()]);
        }
        self.submitted(start, start.elapsed());
    }

    /// The first half of [`Self::render`] for hosts that submit frames themselves:
    /// extracts the scene and prepares the frame (culling, batching, uploads; see
    /// [`ember_renderer::Renderer::prepare`]) without needing the target yet. Record it
    /// with [`Self::record`].
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
        camera: CameraDesc,
        lines: &[DebugLine],
        overlay: &[RDebugLine],
        width: u32,
        height: u32,
    ) -> PreparedScene {
        let extracted = self.extract_frame(ctx, world, settings, assets, camera, lines, overlay);
        self.prepare_extracted(ctx, &extracted, width, height)
    }

    /// The part of [`Self::prepare`] that reads the world: extracts the scene into the
    /// renderer's buffers (and captures due reflection probes). [`Self::prepare_extracted`]
    /// finishes the frame without the world, so a host can let the simulation advance
    /// meanwhile (`ember-player` prepares frame N on a second thread while it simulates
    /// frame N + 1).
    #[allow(clippy::too_many_arguments)]
    pub fn extract_frame(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
        camera: CameraDesc,
        lines: &[DebugLine],
        overlay: &[RDebugLine],
    ) -> ExtractedScene {
        if ember_core::profiler::is_enabled() {
            // GPU pass times feed the profiler; timing stays on while it runs.
            self.renderer.request_gpu_timing();
        }
        let extract = ember_core::profiler::scope("render: extract");
        // An edit of the scene restarts the settling of the frame-averaged effects (the
        // renderer notices view and settings changes itself).
        let cursor = world.change_cursor();
        if self.settle_cursor != Some(cursor) {
            self.settle_cursor = Some(cursor);
            self.renderer.restart_settling();
        }
        self.note_scenario(settings);
        let sun = self.extract(ctx, world, settings, assets, &camera, lines, LodView::Live);
        self.sync_lut(
            ctx,
            assets,
            settings.environment.color_lut.as_ref(),
            settings.environment.color_lut_input,
        );
        self.sync_lens_dirt(ctx, assets, settings.environment.bloom_lens_dirt.as_deref());
        drop(extract);
        let render_settings = render_settings(&settings.environment);
        let mode = crate::render_effects::CaptureMode::Live;
        let probes = ember_core::profiler::scope("render: probes");
        let faces = settings.environment.reflection_probes.face_budget_clamped();
        self.update_probes(ctx, world, &render_settings, camera, sun, (mode, faces));
        drop(probes);
        let gi = ember_core::profiler::scope("render: dynamic gi");
        self.relight_volumes(ctx, &render_settings, camera, sun, &settings.environment);
        drop(gi);
        let camera = graded_camera(world, settings, camera);
        self.lines.extend_from_slice(overlay);
        ExtractedScene {
            camera,
            sun,
            settings: render_settings,
        }
    }

    /// Prepares the [extracted](Self::extract_frame) scene for a `width`×`height` target
    /// (culling, batching, uploads; see [`ember_renderer::Renderer::prepare`]). Can run
    /// again for another size until the next extraction.
    pub fn prepare_extracted(
        &mut self,
        ctx: &GpuContext,
        extracted: &ExtractedScene,
        width: u32,
        height: u32,
    ) -> PreparedScene {
        let now = Instant::now();
        let delta_time = self
            .last_render
            .map_or(0.0, |t| now.duration_since(t).as_secs_f32().min(0.25));
        self.last_render = Some(now);
        self.time = (self.time + delta_time) % SHADER_TIME_WRAP;
        let frame = FrameDesc {
            camera: extracted.camera,
            sun: extracted.sun,
            directional_lights: &self.directional_lights,
            point_lights: &self.point_lights,
            spot_lights: &self.spot_lights,
            draws: &self.draws,
            draw_changes: Some(self.delta.changes()),
            debug_lines: &self.lines,
            debug_triangles: &self.triangles,
            settings: &extracted.settings,
            joint_matrices: &self.deform_frame.joint_matrices,
            morph_weights: &self.deform_frame.morph_weights,
            debug_view: self.debug_view,
            delta_time,
            particle_batches: &self.particles.batches,
            particles: &self.particles.instances,
            gpu_particles: &self.particles.gpu,
            gpu_particle_spawns: &self.particles.gpu_spawns,
            trail_batches: &self.trails.batches,
            trail_strips: &self.trails.strips,
            trail_points: &self.trails.points,
            instance_batches: &self.instance_batches,
            mesh_instances: &self.mesh_particles.instances,
            reflection_probes: self.probes.descs(),
            time: self.time,
            decals: &self.decals,
            irradiance_volumes: if self.baked_gi {
                self.lighting.volume_descs()
            } else {
                &[]
            },
            area_lights: self.lighting.area_lights(),
        };
        PreparedScene {
            frame: self.renderer.prepare(ctx, &frame, width, height),
            size: (width, height),
        }
    }

    /// Records a [prepared](Self::prepare) frame and the HUD into `target` (a view of
    /// the prepared size) without submitting them. Submit the encoder, then call
    /// [`Self::submitted`], before the next frame's uploads (see
    /// [`ember_renderer::Renderer::set_queue_gate`]).
    pub fn record(
        &mut self,
        ctx: &GpuContext,
        prepared: PreparedScene,
        ui: &[UiCommand],
        target: &ember_renderer::wgpu::TextureView,
    ) -> ember_renderer::wgpu::CommandEncoder {
        // The HUD writes its buffers through the queue too.
        self.renderer.before_queue_writes();
        let has_frame = prepared.frame.is_some();
        let mut encoder = match prepared.frame {
            Some(frame) => self.renderer.record(ctx, frame, target),
            None => {
                ctx.device
                    .create_command_encoder(&ember_renderer::wgpu::CommandEncoderDescriptor {
                        label: Some("empty frame"),
                    })
            }
        };
        if ember_core::profiler::is_enabled() {
            record_frame_stats(&self.renderer.frame_stats());
        }
        let format = self.renderer.output_format();
        let _hud = ember_core::profiler::scope("hud");
        // World-space canvases are depth-tested against the frame just recorded.
        let depth = if has_frame {
            self.renderer.scene_depth()
        } else {
            None
        };
        self.hud
            .encode(ctx, &mut encoder, target, format, prepared.size, ui, depth);
        encoder
    }

    /// Translucent triangles drawn into every following frame (live and screenshots) until
    /// replaced, hidden behind scene geometry and under the debug lines: the editor's
    /// navmesh fill. At most [`MAX_OVERLAY_TRIANGLES`] are kept.
    pub fn set_overlay_triangles(&mut self, triangles: &[ember_renderer::DebugTriangle]) {
        self.triangles.clear();
        self.triangles
            .extend_from_slice(&triangles[..triangles.len().min(MAX_OVERLAY_TRIANGLES)]);
    }

    /// Sets the hook called before the renderer writes to the queue; see
    /// [`ember_renderer::Renderer::set_queue_gate`].
    pub fn set_queue_gate(&mut self, gate: Option<ember_renderer::QueueGate>) {
        self.renderer.set_queue_gate(gate);
    }

    /// Reports that the encoder of the last [`Self::record`] was submitted (at `start`,
    /// taking `duration`).
    pub fn submitted(&mut self, start: Instant, duration: Duration) {
        self.renderer.frame_submitted(start, duration);
    }

    /// Renders to an RGBA8 image (top row first).
    #[allow(clippy::too_many_arguments)]
    pub fn render_to_rgba(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
        camera: CameraDesc,
        lines: &[DebugLine],
        ui: &[UiCommand],
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, RenderError> {
        let sun = self.extract(
            ctx,
            world,
            settings,
            assets,
            &camera,
            lines,
            LodView::Offscreen,
        );
        self.sync_lut(
            ctx,
            assets,
            settings.environment.color_lut.as_ref(),
            settings.environment.color_lut_input,
        );
        self.sync_lens_dirt(ctx, assets, settings.environment.bloom_lens_dirt.as_deref());
        let render_settings = render_settings(&settings.environment);
        self.note_scenario(settings);
        // Screenshots capture every due probe now: never a stale or missing reflection.
        let mode = crate::render_effects::CaptureMode::Immediate;
        self.update_probes(ctx, world, &render_settings, camera, sun, (mode, u32::MAX));
        let camera = graded_camera(world, settings, camera);
        // Screenshots adapt instantly (no eye-adaptation history).
        let frame = FrameDesc {
            camera,
            sun,
            directional_lights: &self.directional_lights,
            point_lights: &self.point_lights,
            spot_lights: &self.spot_lights,
            draws: &self.draws,
            draw_changes: Some(self.delta.changes()),
            debug_lines: &self.lines,
            debug_triangles: &self.triangles,
            settings: &render_settings,
            joint_matrices: &self.deform_frame.joint_matrices,
            morph_weights: &self.deform_frame.morph_weights,
            debug_view: self.debug_view,
            delta_time: 0.0,
            particle_batches: &self.particles.batches,
            particles: &self.particles.instances,
            gpu_particles: &self.particles.gpu,
            gpu_particle_spawns: &self.particles.gpu_spawns,
            trail_batches: &self.trails.batches,
            trail_strips: &self.trails.strips,
            trail_points: &self.trails.points,
            instance_batches: &self.instance_batches,
            mesh_instances: &self.mesh_particles.instances,
            reflection_probes: self.probes.descs(),
            time: self.time,
            decals: &self.decals,
            irradiance_volumes: if self.baked_gi {
                self.lighting.volume_descs()
            } else {
                &[]
            },
            area_lights: self.lighting.area_lights(),
        };
        let hud = &mut self.hud;
        self.renderer.render_to_rgba_with_overlay(
            ctx,
            &frame,
            width,
            height,
            &mut |ctx, encoder, view, format, depth| {
                hud.encode(ctx, encoder, view, format, (width, height), ui, depth);
            },
        )
    }

    /// Captures due reflection probes from this frame's extracted draws and lights.
    /// Another lighting scenario took over since the last frame: every reflection probe
    /// shows the old lighting, so all of them recapture (the static ones too).
    fn note_scenario(&mut self, settings: &SceneSettings) {
        let scenario = settings.lighting_scenarios.active_name();
        if self
            .scenario
            .as_ref()
            .is_some_and(|s| s.as_deref() != scenario)
        {
            self.probes.request_bake();
        }
        if self
            .scenario
            .as_ref()
            .is_none_or(|s| s.as_deref() != scenario)
        {
            self.scenario = Some(scenario.map(str::to_owned));
        }
    }

    fn update_probes(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &RenderSettings,
        camera: CameraDesc,
        sun: Option<DirectionalLightDesc>,
        (mode, face_budget): (crate::render_effects::CaptureMode, u32),
    ) {
        let frame = FrameDesc {
            sun,
            directional_lights: &self.directional_lights,
            point_lights: &self.point_lights,
            spot_lights: &self.spot_lights,
            draws: &self.draws,
            // Captures keep their own prepared draws (`ember_renderer`'s capture storage):
            // a probe refreshed every frame prepares only what changed.
            draw_changes: Some(self.delta.changes()),
            joint_matrices: &self.deform_frame.joint_matrices,
            morph_weights: &self.deform_frame.morph_weights,
            time: self.time,
            decals: &self.decals,
            area_lights: self.lighting.area_lights(),
            // A probe inside a baked room sees its walls lit by the bake, not the sky.
            irradiance_volumes: self.lighting.volume_descs(),
            ..FrameDesc::new(camera, settings)
        };
        self.probes
            .update(ctx, &mut self.renderer, world, &frame, mode, face_budget);
        self.errors.extend(self.probes.take_errors());
    }

    /// Lights probes of dynamic irradiance volumes again from this frame's extracted draws
    /// and lights (see [`crate::render_lighting::LightingCache::relight`]). Live frames
    /// only: a screenshot shows the volumes as they are.
    fn relight_volumes(
        &mut self,
        ctx: &GpuContext,
        settings: &RenderSettings,
        camera: CameraDesc,
        sun: Option<DirectionalLightDesc>,
        env: &EnvironmentSettings,
    ) {
        // Copied out: the cache relighting is the one holding them (a scene has few).
        let area_lights = self.lighting.area_lights().to_vec();
        let frame = FrameDesc {
            sun,
            directional_lights: &self.directional_lights,
            point_lights: &self.point_lights,
            spot_lights: &self.spot_lights,
            draws: &self.draws,
            // Irradiance captures keep their own prepared draws, like probe captures.
            draw_changes: Some(self.delta.changes()),
            joint_matrices: &self.deform_frame.joint_matrices,
            morph_weights: &self.deform_frame.morph_weights,
            time: self.time,
            decals: &self.decals,
            area_lights: &area_lights,
            ..FrameDesc::new(camera, settings)
        };
        let sky = crate::render_lighting::SkyKey::new(env);
        self.lighting
            .relight(ctx, &mut self.renderer, &frame, &env.dynamic_gi, &sky);
        self.errors.extend(self.lighting.take_errors());
    }

    /// Recaptures every reflection probe, starting with the next rendered frame (after
    /// the scene around them changed). Live frames capture at most
    /// [`crate::render_effects::MAX_CAPTURES_PER_FRAME`] probe each, so a bake of many
    /// probes completes over several frames; an offscreen render finishes it at once.
    pub fn bake_reflection_probes(&mut self) {
        self.probes.request_bake();
    }

    /// Whether a requested bake has probes left to capture.
    pub fn reflection_probe_bake_pending(&self) -> bool {
        self.probes.bake_pending()
    }

    /// Requests a bake when `generation` (a host's count of bake requests) differs from
    /// the last one seen; the first call only records it (probes capture on first sight
    /// anyway).
    pub fn sync_probe_bakes(&mut self, generation: u64) {
        self.probes.sync_bake_generation(generation);
    }

    /// Where the current capture of reflection probe entity `id` was taken (`None` before
    /// its first capture).
    pub fn reflection_probe_capture_position(&self, id: EntityId) -> Option<Vec3> {
        self.probes.capture_position(id)
    }

    /// Number of reflection probes with a capture.
    pub fn reflection_probe_count(&self) -> usize {
        self.probes.captured_count()
    }

    /// Number of baked irradiance volume files uploaded.
    pub fn irradiance_volume_count(&self) -> usize {
        self.lighting.loaded_volume_count()
    }

    /// Number of dynamic irradiance volume entities with an upload of their own.
    pub fn dynamic_irradiance_volume_count(&self) -> usize {
        self.lighting.dynamic_volume_count()
    }

    /// Whether dynamic irradiance volume entity `id` has a relight due or under way after
    /// a light change (see [`ember_core::lighting::GiUpdate::OnLightChange`]).
    pub fn irradiance_relight_due(&self, id: EntityId) -> bool {
        self.lighting.relight_due(id)
    }

    /// Whether dynamic irradiance volume entity `id` captured the surfaces of every probe,
    /// so its relights run (see
    /// [`ember_core::lighting::DynamicGiSettings::captures_per_frame`]).
    pub fn irradiance_relight_warm(&self, id: EntityId) -> bool {
        self.lighting.relight_warm(id)
    }

    /// Reads the probes dynamic irradiance volume entity `id` shows back from the GPU,
    /// waiting for it (tools and tests; `None` when it has no upload or the read failed).
    pub fn read_dynamic_irradiance_volume(
        &self,
        ctx: &GpuContext,
        id: EntityId,
    ) -> Option<ember_renderer::IrradianceVolumeData> {
        let handle = self.lighting.dynamic_volume(id)?;
        self.renderer.read_irradiance_volume(ctx, handle).ok()
    }

    /// Reads the surface cache of dynamic irradiance volume entity `id` back from the GPU,
    /// waiting for it (tools and tests; `None` until every probe is captured, or when the
    /// read failed). Its `irradiance_hash` is 0.
    pub fn read_dynamic_irradiance_surfaces(
        &self,
        ctx: &GpuContext,
        id: EntityId,
    ) -> Option<ember_renderer::IrradianceSurfaceData> {
        let handle = self.lighting.dynamic_volume(id)?;
        self.renderer
            .read_irradiance_surfaces(ctx, handle)
            .ok()
            .flatten()
    }

    /// GPU memory held for irradiance volumes in bytes (probes, and what dynamic volumes
    /// keep for their relights: see `ember_renderer::Renderer::irradiance_volume_memory`).
    pub fn irradiance_volume_memory(&self) -> u64 {
        self.renderer.irradiance_volume_memory()
    }

    /// Starts baking irradiance volume entity `id` of `world` (replacing a running bake);
    /// [`Self::step_irradiance_bake`] advances it.
    pub fn start_irradiance_bake(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        id: EntityId,
    ) -> Result<BakeProgress, String> {
        let render_settings = render_settings(&settings.environment);
        self.baker
            .start(ctx, &mut self.renderer, world, &render_settings, id)
    }

    /// The volume entity whose bake is running.
    pub fn irradiance_bake_entity(&self) -> Option<EntityId> {
        self.baker.entity()
    }

    /// The surface captures of the bake that last finished, for a dynamic volume (taken:
    /// a second call returns `None`). Save them at
    /// [`ember_core::lighting::irradiance_surfaces_path`] of the volume file
    /// ([`ember_renderer::IrradianceSurfaceData::to_bytes`]): the volume then relights as
    /// soon as it loads.
    pub fn take_irradiance_bake_surfaces(
        &mut self,
    ) -> Option<ember_renderer::IrradianceSurfaceData> {
        self.renderer.take_irradiance_bake_surfaces()
    }

    /// Abandons the running bake. Returns the entity it was baking.
    pub fn cancel_irradiance_bake(&mut self) -> Option<EntityId> {
        self.baker.cancel(&mut self.renderer)
    }

    /// Advances the running bake by as many cube face captures of `world` as fit in
    /// `budget` (judged by the captures so far, at least one face; see
    /// [`crate::render_lighting::IrradianceBaker::faces_within`]). Like
    /// [`Self::step_irradiance_bake`] otherwise.
    pub fn step_irradiance_bake_within(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
        budget: Duration,
    ) -> Result<BakeStatus, String> {
        let faces = self.baker.faces_within(budget);
        self.step_bake(ctx, world, settings, assets, faces)
    }

    /// Advances the running bake by up to `max_probes` probe captures of `world` as it is
    /// now; never waits for the GPU. Returns [`BakeStatus::Finished`] with the probes once
    /// done (the bake is then over), [`BakeStatus::Idle`] when no bake runs. An error ends
    /// the bake.
    pub fn step_irradiance_bake(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
        max_probes: u32,
    ) -> Result<BakeStatus, String> {
        self.step_bake(
            ctx,
            world,
            settings,
            assets,
            max_probes.max(1).saturating_mul(6),
        )
    }

    /// Advances the running bake by up to `max_faces` cube face captures (six per probe).
    fn step_bake(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
        max_faces: u32,
    ) -> Result<BakeStatus, String> {
        let Some(id) = self.baker.entity() else {
            return Ok(BakeStatus::Idle);
        };
        // The probes see everything up to the game camera's far plane, each choosing levels
        // of detail from its own position (the camera's choice casts the shadows).
        let center = crate::render_lighting::volume_entity(world, id)
            .map_or(Vec3::ZERO, |v| v.world.w_axis.truncate());
        let far = game_camera(world).far.max(100.0);
        let camera = CameraDesc::look_at(center, center + Vec3::NEG_Z, 1.0, 0.05, far);
        let sun = self.extract(
            ctx,
            world,
            settings,
            assets,
            &camera,
            &[],
            LodView::Offscreen,
        );
        let render_settings = render_settings(&settings.environment);
        let frame = FrameDesc {
            sun,
            directional_lights: &self.directional_lights,
            point_lights: &self.point_lights,
            spot_lights: &self.spot_lights,
            draws: &self.draws,
            joint_matrices: &self.deform_frame.joint_matrices,
            morph_weights: &self.deform_frame.morph_weights,
            reflection_probes: self.probes.descs(),
            area_lights: self.lighting.area_lights(),
            // The capture storage prepared the last step's draws: a step over the same
            // world prepares only what changed (every level of detail is a draw, so
            // preparing them all again each step cost more than its faces' culling).
            draw_changes: Some(self.delta.changes()),
            ..FrameDesc::new(camera, &render_settings)
        };
        let before = self.renderer.irradiance_bake_faces_done().unwrap_or(0);
        let started = Instant::now();
        let status = self
            .renderer
            .step_irradiance_bake_faces(ctx, &frame, max_faces.max(1));
        match status {
            Ok(BakeStatus::Running(p)) => {
                let after = self.renderer.irradiance_bake_faces_done().unwrap_or(before);
                let faces = u32::try_from(after.saturating_sub(before)).unwrap_or(u32::MAX);
                self.baker.record_step(faces, started.elapsed());
                Ok(BakeStatus::Running(p))
            }
            Ok(other) => {
                self.baker.finish();
                Ok(other)
            }
            Err(e) => {
                self.baker.finish();
                Err(e.to_string())
            }
        }
    }

    /// Local-space bounds of an entity's mesh, if it has one loaded.
    pub fn local_bounds(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        world: &World,
        id: EntityId,
    ) -> Option<Aabb> {
        let mesh = world.get::<MeshRenderer>(id)?.mesh.clone();
        self.mesh_bounds(ctx, assets, &mesh)
    }

    /// Local-space bounds of a mesh, if it is loaded.
    fn mesh_bounds(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        mesh: &MeshSource,
    ) -> Option<Aabb> {
        match mesh {
            MeshSource::Primitive(p) => {
                let h = self.primitive(ctx, *p);
                self.renderer.mesh_bounds(h)
            }
            MeshSource::Editable(m) => {
                let (min, max) = m.bounds()?;
                Some(Aabb { min, max })
            }
            MeshSource::Generated(m) => {
                // The GPU mesh's bounds (kept with it) instead of walking the vertices.
                let h = self.generated(ctx, m);
                self.renderer.mesh_bounds(h)
            }
            MeshSource::Gltf { path, node } => {
                let model = self.model(ctx, assets, path)?;
                let n = model.nodes.get(*node)?;
                n.primitives
                    .iter()
                    .filter_map(|(m, _)| self.renderer.mesh_bounds(*m))
                    .reduce(|a, b| Aabb {
                        min: a.min.min(b.min),
                        max: a.max.max(b.max),
                    })
            }
        }
    }

    /// The closest visible mesh entity hit by a world-space ray (editor
    /// picking). Uses each mesh's oriented bounding box.
    pub fn pick(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        world: &World,
        origin: Vec3,
        dir: Vec3,
    ) -> Option<EntityId> {
        let inactive = world.inactive_entities();
        let mut ids: Vec<EntityId> = world
            .ecs()
            .query::<(&Uid, &MeshRenderer)>()
            .iter()
            .filter(|(u, m)| m.visible && !inactive.contains(&u.0))
            .map(|(u, _)| u.0)
            .collect();
        ids.sort_unstable();
        let mut best: Option<(f32, EntityId)> = None;
        for id in ids {
            let Some(bounds) = self.local_bounds(ctx, assets, world, id) else {
                continue;
            };
            let m = world.global_transform(id).matrix();
            if let Some(t) = ray_obb(origin, dir, m, bounds)
                && best.is_none_or(|(bt, _)| t < bt)
            {
                best = Some((t, id));
            }
        }
        best.map(|(_, id)| id)
    }
}

/// What a frame draws from a world: visible meshes, directional and point
/// lights of active entities, each in ascending entity order. Separated
/// from the GPU work so it can be tested without an adapter.
#[derive(Debug, Default)]
pub struct SceneContents {
    /// `(entity, mesh, world matrix)` of every visible, active mesh.
    pub meshes: Vec<(EntityId, MeshRenderer, Mat4)>,
    /// Active directional lights (the first shadow caster is the primary sun).
    pub suns: Vec<(EntityId, DirectionalLight)>,
    /// Active point lights.
    pub point_lights: Vec<(EntityId, PointLight)>,
    /// Active spot lights.
    pub spot_lights: Vec<(EntityId, SpotLight)>,
}

impl SceneContents {
    /// Gathers the drawable contents of `world` (using the cached global
    /// transforms).
    pub fn gather(world: &World) -> Self {
        let inactive = world.inactive_entities();
        let mut contents = Self::gather_lights(world, &inactive);
        let mut meshes: Vec<(EntityId, MeshRenderer, Mat4)> = world
            .ecs()
            .query::<(&Uid, &MeshRenderer, Option<&GlobalTransform>)>()
            .iter()
            .filter(|(u, mr, _)| mr.visible && !inactive.contains(&u.0))
            .map(|(u, mr, g)| {
                (
                    u.0,
                    mr.clone(),
                    g.map(|g| g.matrix()).unwrap_or(Mat4::IDENTITY),
                )
            })
            .collect();
        meshes.sort_by_key(|(id, _, _)| *id);
        contents.meshes = meshes;
        contents
    }

    /// The lights of [`Self::gather`] only (`meshes` stays empty), skipping the
    /// `inactive` entities.
    pub fn gather_lights(world: &World, inactive: &IdSet) -> Self {
        let mut suns: Vec<(EntityId, DirectionalLight)> = world
            .ecs()
            .query::<(&Uid, &DirectionalLight)>()
            .iter()
            .filter(|(u, _)| !inactive.contains(&u.0))
            .map(|(u, l)| (u.0, *l))
            .collect();
        suns.sort_by_key(|(id, _)| *id);
        let mut point_lights: Vec<(EntityId, PointLight)> = world
            .ecs()
            .query::<(&Uid, &PointLight)>()
            .iter()
            .filter(|(u, _)| !inactive.contains(&u.0))
            .map(|(u, l)| (u.0, *l))
            .collect();
        point_lights.sort_by_key(|(id, _)| *id);
        let mut spot_lights: Vec<(EntityId, SpotLight)> = world
            .ecs()
            .query::<(&Uid, &SpotLight)>()
            .iter()
            .filter(|(u, _)| !inactive.contains(&u.0))
            .map(|(u, l)| (u.0, *l))
            .collect();
        spot_lights.sort_by_key(|(id, _)| *id);
        Self {
            meshes: Vec::new(),
            suns,
            point_lights,
            spot_lights,
        }
    }
}

/// Whether `id` or one of its ancestors is in `posed` (has a render pose); results for the
/// entities along the way are remembered in `memo`.
fn posed_in_chain(world: &World, id: EntityId, posed: &IdSet, memo: &mut IdMap<bool>) -> bool {
    let mut chain = Vec::new();
    let mut cursor = Some(id);
    let mut found = false;
    while let Some(c) = cursor {
        if let Some(&known) = memo.get(&c) {
            found = known;
            break;
        }
        if posed.contains(&c) {
            found = true;
            break;
        }
        chain.push(c);
        // A corrupt parent cycle ends the walk.
        if chain.len() > 1024 {
            break;
        }
        cursor = world.parent(c);
    }
    for c in chain {
        memo.insert(c, found);
    }
    found
}

/// Intersects a world ray with a box given in the local space of `model`.
/// Returns the world-space distance along `dir` (normalized) to the entry
/// point, or `None`.
pub fn ray_obb(origin: Vec3, dir: Vec3, model: Mat4, bounds: Aabb) -> Option<f32> {
    let dir = dir.normalize_or_zero();
    if dir == Vec3::ZERO || model.determinant().abs() < 1e-12 {
        return None;
    }
    let inv = model.inverse();
    let o = inv.transform_point3(origin);
    let d = inv.transform_vector3(dir);
    let mut tmin = f32::NEG_INFINITY;
    let mut tmax = f32::INFINITY;
    for axis in 0..3 {
        let (o, d, lo, hi) = (o[axis], d[axis], bounds.min[axis], bounds.max[axis]);
        if d.abs() < 1e-12 {
            if o < lo || o > hi {
                return None;
            }
        } else {
            let t1 = (lo - o) / d;
            let t2 = (hi - o) / d;
            tmin = tmin.max(t1.min(t2));
            tmax = tmax.min(t1.max(t2));
        }
    }
    if tmax < tmin.max(0.0) {
        return None;
    }
    let t_local = if tmin >= 0.0 { tmin } else { tmax };
    // `d` is not unit length in local space; map back to world distance.
    let world_point = model.transform_point3(o + d * t_local);
    Some((world_point - origin).length())
}

/// The node structure of a glTF model, independent of the GPU.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelNode {
    /// Node name.
    pub name: String,
    /// Parent node index.
    pub parent: Option<usize>,
    /// Local transform.
    pub transform: Transform,
    /// Whether the node has geometry.
    pub has_mesh: bool,
    /// Joint node indices of the node's (valid) skin, in skin order.
    pub skin: Option<Vec<usize>>,
    /// Local-space bounds (min, max) of the node's mesh in its rest pose, when known (CPU
    /// parses know them, layouts of GPU-imported models do not). Used to fit generated
    /// colliders.
    pub bounds: Option<(Vec3, Vec3)>,
    /// Whether the node is shown (false when it or an ancestor is hidden with the glTF
    /// `KHR_node_visibility` extension): its mesh renderer starts hidden.
    pub visible: bool,
    /// The node's glTF physics (`OMI_physics_body`): [`instantiate_model`] gives its entity
    /// the body, collider and trigger (see [`crate::model_physics`]). Known from CPU parses
    /// only (layouts of GPU-imported models have none).
    pub physics: Option<ember_renderer::gltf_physics::GltfNodePhysics>,
}

/// The node structure of a glTF model plus the names of its animation clips.
/// Dereferences to the node list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelLayout {
    /// Nodes in document order.
    pub nodes: Vec<ModelNode>,
    /// Animation names in document order.
    pub animations: Vec<String>,
}

impl std::ops::Deref for ModelLayout {
    type Target = [ModelNode];

    fn deref(&self) -> &[ModelNode] {
        &self.nodes
    }
}

/// Node structure of a model imported into the renderer.
pub fn model_nodes(model: &ImportedModel) -> ModelLayout {
    ModelLayout {
        nodes: model
            .nodes
            .iter()
            .map(|n| ModelNode {
                name: n.name.clone(),
                parent: n.parent,
                transform: Transform {
                    translation: n.translation,
                    rotation: n.rotation,
                    scale: n.scale,
                },
                has_mesh: !n.primitives.is_empty(),
                skin: n
                    .skin
                    .and_then(|s| model.skins.get(s))
                    .map(|s| s.joints.clone()),
                bounds: None,
                visible: n.visible,
                physics: None,
            })
            .collect(),
        animations: model.animations.iter().map(|a| a.name.clone()).collect(),
    }
}

/// Parses a glTF/GLB asset on the CPU (no GPU needed, textures are not
/// decoded) and returns its node structure and animation names (those it borrows
/// from other models included).
pub fn load_model_nodes(assets: &dyn AssetSource, path: &str) -> Result<ModelLayout, String> {
    let parsed =
        crate::asset_import::parse_model(assets, path, crate::asset_import::ModelDetail::Layout)?;
    let mut layout = scene_layout(&parsed.scene);
    // Animations borrowed from other models count too: the placed model gets an animator.
    if !crate::asset_import::model_settings(assets, path)
        .0
        .animation_sources
        .is_empty()
        && let Ok(library) = crate::animation::load_library(assets, path)
    {
        layout.animations = library.clip_names();
    }
    Ok(layout)
}

/// Node structure and animation names of a parsed glTF document (CPU only; what
/// [`load_model_nodes`] returns, for callers that parsed the model already, e.g. on a
/// worker thread).
pub fn scene_layout(scene: &ember_renderer::gltf_import::GltfScene) -> ModelLayout {
    ModelLayout {
        nodes: scene
            .nodes
            .iter()
            .map(|n| ModelNode {
                name: n.name.clone(),
                parent: n.parent,
                transform: Transform {
                    translation: n.translation,
                    rotation: n.rotation,
                    scale: n.scale,
                },
                has_mesh: n
                    .mesh
                    .is_some_and(|m| scene.meshes.get(m).is_some_and(|p| !p.is_empty())),
                skin: n
                    .skin
                    .and_then(|s| scene.skins.get(s))
                    .map(|s| s.joints.clone()),
                bounds: n
                    .mesh
                    .and_then(|m| scene.meshes.get(m))
                    .and_then(|prims| {
                        prims
                            .iter()
                            .filter_map(|p| p.mesh.aabb())
                            .reduce(|a, b| a.union(&b))
                    })
                    .map(|b| (b.min, b.max)),
                visible: n.visible,
                physics: n.physics,
            })
            .collect(),
        animations: scene.animations.iter().map(|a| a.name.clone()).collect(),
    }
}

/// Spawns entities mirroring a glTF model's node hierarchy. Every node with
/// geometry gets a [`MeshRenderer`] referencing `path`; skinned meshes get a
/// [`Skin`] bound to the joint entities, and an animated model's root gets an
/// [`Animator`] for its clips (nothing plays until a script, the animator's
/// `autoplay` or an RPC client starts a clip). Meshes of nodes hidden with
/// `KHR_node_visibility` (or under a hidden node) start with
/// [`MeshRenderer::visible`] off. Nodes with glTF physics (`OMI_physics_body`) get
/// their rigid body, collider and trigger (see [`crate::model_physics`]). Returns the
/// new root entity (all model roots are parented under it).
///
/// Level-of-detail meshes (siblings named `<name>_LOD0`, `<name>_LOD1`, ...; see
/// [`crate::lod::lod_groups`]) become one entity: the finest level's node gets the
/// mesh renderer and a [`Lod`] listing the others. The coarser levels' nodes get no
/// entity of their own unless something needs it (children, skin joints, or the
/// animator's node bindings in animated models), in which case they stay as empty
/// entities. Every level is drawn with the finest level's transform, so the levels'
/// nodes should share its placement (their own node transforms are not applied).
pub fn instantiate_model(
    world: &mut World,
    layout: &ModelLayout,
    path: &str,
    name: &str,
) -> EntityId {
    instantiate_model_nodes(world, layout, path, name).0
}

/// [`instantiate_model`], also returning the entity of every node (by node index;
/// [`EntityId::INVALID`] for the coarser LOD levels that get no entity).
pub fn instantiate_model_nodes(
    world: &mut World,
    layout: &ModelLayout,
    path: &str,
    name: &str,
) -> (EntityId, Vec<EntityId>) {
    let nodes = &layout.nodes;
    let groups = crate::lod::lod_groups(nodes);
    let lod_nodes = crate::lod::lod_level_nodes(&groups);
    let joints: BTreeSet<usize> = nodes
        .iter()
        .filter_map(|n| n.skin.as_ref())
        .flatten()
        .copied()
        .collect();
    let parents: BTreeSet<usize> = nodes.iter().filter_map(|n| n.parent).collect();
    let skipped = |i: usize| {
        lod_nodes.contains(&i)
            && layout.animations.is_empty()
            && !joints.contains(&i)
            && !parents.contains(&i)
    };
    let root = world.spawn_named(name);
    let mut ids = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        if skipped(i) {
            ids.push(EntityId::INVALID);
            continue;
        }
        let id = world.spawn();
        let _ = world.insert(id, Name(node.name.clone()));
        let _ = world.insert(id, node.transform);
        if node.has_mesh && !lod_nodes.contains(&i) {
            let _ = world.insert(
                id,
                MeshRenderer {
                    mesh: MeshSource::Gltf {
                        path: path.to_string(),
                        node: i,
                    },
                    visible: node.visible,
                    ..MeshRenderer::default()
                },
            );
        }
        ids.push(id);
    }
    for (i, node) in nodes.iter().enumerate() {
        if !ids[i].is_valid() {
            continue;
        }
        let parent = node
            .parent
            .filter(|p| *p != i)
            .and_then(|p| ids.get(p).copied())
            .filter(|p| p.is_valid())
            .unwrap_or(root);
        let _ = world.insert(ids[i], Parent(parent));
    }
    for group in &groups {
        if let Some(&id) = ids.get(group.primary) {
            let _ = world.insert(id, crate::lod::group_component(group, path));
        }
    }
    for (i, node) in nodes.iter().enumerate() {
        if let (true, Some(joints)) = (node.has_mesh && !lod_nodes.contains(&i), &node.skin) {
            let joints = joints
                .iter()
                .map(|&j| ids.get(j).copied().unwrap_or(EntityId::INVALID))
                .collect();
            let _ = world.insert(ids[i], Skin { joints });
        }
    }
    for (i, node) in nodes.iter().enumerate() {
        if let Some(physics) = &node.physics
            && ids[i].is_valid()
        {
            crate::model_physics::apply(world, ids[i], physics, path);
        }
    }
    if !layout.animations.is_empty() {
        let _ = world.insert(root, Animator::new(path, ids.clone()));
    }
    world.update_global_transforms();
    (root, ids)
}

/// Converts a world-space debug line color helper.
pub fn line(a: Vec3, b: Vec3, color: Vec4) -> RDebugLine {
    RDebugLine {
        a,
        b,
        color,
        depth_test: false,
    }
}

/// Whether glTF node `node` of `path` may use the skinning of the mesh renderer's mesh
/// `lod0`: the same model and the same skin (both unskinned counts as the same).
fn same_skin(model: &ImportedModel, lod0: &MeshSource, path: &str, node: usize) -> bool {
    match lod0 {
        MeshSource::Gltf { path: p, node: n } if p == path => {
            *n == node
                || model.nodes.get(*n).map(|a| a.skin) == model.nodes.get(node).map(|b| b.skin)
        }
        _ => false,
    }
}

/// Index of the primary (shadowed) directional light among lights in entity order: the
/// first one that casts shadows, else the first one (0 for an empty list).
pub fn primary_sun<'a>(mut lights: impl Iterator<Item = &'a DirectionalLight>) -> usize {
    lights.position(|l| l.cast_shadows).unwrap_or(0)
}

/// Converts a scene UV transform (degrees) to the renderer's (radians).
fn uv_transform(t: &lookdev::UvTransform) -> UvTransform {
    UvTransform {
        offset: t.offset,
        rotation: t.rotation.to_radians(),
        scale: t.scale,
    }
}

/// The renderer sampler for filter and wrap modes.
fn sampler_from(s: lookdev::TextureSampling) -> SamplerOptions {
    let wrap = |w: TextureWrap| match w {
        TextureWrap::Repeat => ember_renderer::TextureWrap::Repeat,
        TextureWrap::Clamp => ember_renderer::TextureWrap::Clamp,
        TextureWrap::Mirror => ember_renderer::TextureWrap::Mirror,
    };
    SamplerOptions {
        filter: match s.filter {
            TextureFilter::Linear => ember_renderer::TextureFilter::Linear,
            TextureFilter::Nearest => ember_renderer::TextureFilter::Nearest,
        },
        wrap_u: wrap(s.wrap_u),
        wrap_v: wrap(s.wrap_v),
    }
}

/// The renderer sampler for a material's filter and wrap modes.
fn sampler_options(m: &Material) -> SamplerOptions {
    sampler_from(m.sampling())
}

/// The renderer samplers of the texture slots that have their own.
fn slot_samplers(m: &Material) -> [Option<SamplerOptions>; 5] {
    m.texture_samplers.slots().map(|s| s.map(sampler_from))
}

/// A glTF model's own material with the entity's overrides and inline tint layered on, the
/// same rules as [`lookdev::layer_material`] in renderer terms.
/// The slot asset of the mesh renderer that applies to primitive `index` of node `node` of
/// the model at `path` ([`MeshRenderer::material_slot`]). Slots belong to the model of the
/// mesh renderer's own node (`mr.mesh`): they are found by the primitive's glTF material
/// name, else by its position in the own node; a LOD level drawn instead uses the position
/// of the own primitive with the same glTF material, so an extracted material follows the
/// model to its coarser levels instead of landing on whatever primitive has the same
/// position, and a level's own materials find their slots by name.
fn slot_asset<'a>(
    model: &ImportedModel,
    mr: &'a MeshRenderer,
    path: &str,
    node: usize,
    index: usize,
) -> Option<&'a str> {
    if mr.material_slots.is_empty() {
        return None;
    }
    let MeshSource::Gltf {
        path: own_path,
        node: own_node,
    } = &mr.mesh
    else {
        return None;
    };
    if own_path != path {
        return None;
    }
    let material = *model.nodes.get(node)?.primitive_materials.get(index)?;
    let position = if *own_node == node {
        Some(index)
    } else {
        material.and_then(|m| {
            model
                .nodes
                .get(*own_node)?
                .primitive_materials
                .iter()
                .position(|o| *o == Some(m))
        })
    };
    let names = &model.material_names;
    let key = material.map_or(Cow::Borrowed(""), |m| {
        ember_core::material_slot_key(names, m)
    });
    mr.material_slot(position, &key, |k| {
        ember_core::is_material_slot_key(names, k)
    })
}

fn layer_params(mut m: MaterialParams, mr: &MeshRenderer) -> MaterialParams {
    let o = &mr.material_overrides;
    let inline = &mr.material;
    // Run the scalar overrides through the scene-side implementation so both paths clamp
    // and validate identically.
    let mut scalars = Material {
        metallic: m.metallic,
        roughness: m.roughness,
        emissive: m.emissive,
        emissive_strength: m.emissive_strength,
        normal_scale: m.normal_scale,
        occlusion_strength: m.occlusion_strength,
        ..Material::default()
    };
    o.apply(&mut scalars);
    m.metallic = scalars.metallic;
    m.roughness = scalars.roughness;
    m.normal_scale = scalars.normal_scale;
    m.occlusion_strength = scalars.occlusion_strength;
    if o.uv_transform.is_some() {
        m.uv_transform = uv_transform(&scalars.uv_transform);
    }
    m.base_color *= inline.base_color;
    m.emissive =
        scalars.emissive * scalars.emissive_strength + inline.emissive * inline.emissive_strength;
    m.emissive_strength = 1.0;
    // A non-opaque entity mode overrides the asset's (fading).
    if inline.alpha_mode != ember_core::AlphaMode::Opaque {
        m.alpha_mode = alpha_mode(inline.alpha_mode);
    }
    m
}

/// Maps the scene material alpha mode onto the renderer's.
fn alpha_mode(mode: ember_core::AlphaMode) -> ember_renderer::AlphaMode {
    match mode {
        ember_core::AlphaMode::Opaque => ember_renderer::AlphaMode::Opaque,
        ember_core::AlphaMode::Mask(cutoff) => {
            ember_renderer::AlphaMode::Mask(if cutoff.is_finite() {
                cutoff.clamp(0.0, 1.0)
            } else {
                ember_core::AlphaMode::DEFAULT_CUTOFF
            })
        }
        ember_core::AlphaMode::Blend => ember_renderer::AlphaMode::Blend,
    }
}

/// Forwards what the renderer measured in its last frame (CPU phases, GPU
/// pass groups, draw calls and triangles) to the frame profiler.
fn record_frame_stats(stats: &ember_renderer::FrameStats) {
    use ember_core::profiler;
    // Submission is timed by a scope where it happens (`render`, the player's render
    // thread), not twice.
    for t in stats.cpu.iter().filter(|t| t.name != "renderer: submit") {
        profiler::record_span(t.name, t.start, t.duration);
    }
    if let Some(passes) = &stats.gpu_passes {
        profiler::record_gpu(passes.iter().map(|p| (p.name, p.ms)));
    }
    profiler::record_counter("draw calls", f64::from(stats.draw_calls));
    profiler::record_counter("triangles", stats.triangles as f64);
}

/// An exposure meter reading ([`SceneRenderer::exposure_reading`]) on the camera's EV100
/// scale (15 a sunny day, see [`lookdev::REFERENCE_EV100`]): what a light meter
/// would say about the view and what the camera is set to.
#[derive(Clone, Debug, PartialEq)]
pub struct ExposureReading {
    /// The camera EV100 that would expose the view's average luminance as middle grey.
    pub scene_ev100: f32,
    /// The camera EV100 the frame was exposed with (the fixed exposure and compensations,
    /// and eye adaptation when it is on).
    pub camera_ev100: f32,
    /// Where eye adaptation is heading (camera EV100), when it is on.
    pub target_ev100: Option<f32>,
    /// Share of the view in each histogram bin (see [`Self::bin_ev100`]).
    pub histogram: Vec<f32>,
}

impl ExposureReading {
    fn from_meter(m: &ember_renderer::ExposureMeter) -> Self {
        let reference = lookdev::REFERENCE_EV100;
        Self {
            scene_ev100: reference + m.average_ev,
            camera_ev100: reference - m.applied_stops(),
            target_ev100: m
                .auto_exposure
                .then_some(reference - (m.exposure_stops - m.target_ev)),
            histogram: m.histogram.clone(),
        }
    }

    /// The scene EV100 at the centre of histogram bin `bin` (a pixel in it is exposed as
    /// middle grey by a camera at that EV100).
    #[must_use]
    pub fn bin_ev100(bin: usize) -> f32 {
        lookdev::REFERENCE_EV100 + ember_renderer::ExposureMeter::bin_ev(bin)
    }

    /// Stops between the camera's exposure and the scene's: positive when the view is
    /// rendered brighter than a light meter would expose it.
    #[must_use]
    pub fn stops_over(&self) -> f32 {
        self.scene_ev100 - self.camera_ev100
    }
}

/// An asset source without files: what [`SceneRenderer::warm_up`] draws needs none.
#[derive(Debug)]
struct NoAssets;

impl AssetSource for NoAssets {
    fn read(&self, path: &str) -> Result<Vec<u8>, ember_core::assets::AssetError> {
        Err(ember_core::assets::AssetError::NotFound(path.to_string()))
    }
    fn exists(&self, _path: &str) -> bool {
        false
    }
    fn list(&self) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_physical_sky_wins_over_the_gradient_and_follows_the_sun() {
        let sun = |towards: Vec3| SkySun {
            towards: towards.normalize(),
            illuminance: Vec3::splat(3.0),
        };
        let mut env = EnvironmentSettings {
            sky_gradient: Some(SkyGradient::default()),
            physical_sky: Some(PhysicalSky::default()),
            ..Default::default()
        };
        let (key, source) = environment_key(&env, true, Some(sun(Vec3::new(0.3, 0.8, 0.1))));
        assert!(matches!(source, SkySource::Physical(..)));
        assert!(key.gradient.is_none());
        // A hair of sun movement keeps the sky; a real move rebuilds it.
        let (same, _) = environment_key(&env, true, Some(sun(Vec3::new(0.3, 0.8, 0.100_001))));
        assert_eq!(key, same);
        let (moved, _) = environment_key(&env, true, Some(sun(Vec3::new(0.3, 0.2, 0.1))));
        assert_ne!(key, moved);
        // Without a sun the physical sky uses the renderer's default sun.
        let (_, source) = environment_key(&env, false, None);
        assert!(matches!(source, SkySource::Physical(_, s) if s == SkySun::default()));
        // An HDRI wins over both, and the physical sky is not rotated.
        assert_eq!(render_settings(&env).environment_rotation, 0.0);
        env.hdri = Some("sky.hdr".into());
        env.hdri_rotation = 90.0;
        let (key, source) = environment_key(&env, true, None);
        assert_eq!(source, SkySource::Image);
        assert!(key.physical.is_none() && key.gradient.is_none());
        assert!(render_settings(&env).environment_rotation > 1.5);
    }

    #[test]
    fn the_physical_sky_image_puts_the_sun_where_the_renderer_looks() {
        let towards = Vec3::new(0.0, 0.5, 0.8).normalize();
        let sun = SkySun {
            towards,
            illuminance: Vec3::splat(3.0),
        };
        let image = physical_sky_image(&PhysicalSky::default(), sun);
        let (w, h) = PHYSICAL_SKY_SIZE;
        assert_eq!((image.width, image.height), (w, h));
        assert_eq!(image.pixels.len(), (w * h * 4) as usize);
        assert!(image.pixels.iter().all(|c| c.is_finite() && *c >= 0.0));
        // The brightest pixel lies in the sun's direction (equirect: u from
        // atan2(z, x), v from the top).
        let brightest = (0..(w * h) as usize)
            .max_by(|a, b| image.pixels[a * 4 + 1].total_cmp(&image.pixels[b * 4 + 1]))
            .unwrap();
        let (x, y) = ((brightest as u32 % w) as f32, (brightest as u32 / w) as f32);
        let u = towards.z.atan2(towards.x) / std::f32::consts::TAU + 0.5;
        let v = towards.y.acos() / std::f32::consts::PI;
        assert!(
            (x + 0.5 - u * w as f32).abs() < 3.0,
            "{x} vs {}",
            u * w as f32
        );
        assert!(
            (y + 0.5 - v * h as f32).abs() < 3.0,
            "{y} vs {}",
            v * h as f32
        );
        // The zenith is blue.
        let top = &image.pixels[(w as usize / 2) * 4..(w as usize / 2) * 4 + 3];
        assert!(top[2] > top[0] * 2.0, "{top:?}");
    }

    #[test]
    fn joint_palettes_match_the_reference_palette() {
        use ember_core::glam::{EulerRot, Quat};
        let mesh = Mat4::from_scale_rotation_translation(
            Vec3::splat(0.01),
            Quat::from_rotation_y(0.7),
            Vec3::new(3.0, 0.0, -2.0),
        );
        let joints: Vec<Option<Mat4>> = (0..6)
            .map(|i| {
                let i = i as f32;
                (i != 3.0).then(|| {
                    mesh * Mat4::from_scale_rotation_translation(
                        Vec3::new(1.0, 1.0 + 0.1 * i, 0.9),
                        Quat::from_euler(EulerRot::XYZ, 0.2 * i, -0.4, 0.1 * i),
                        Vec3::new(i, 20.0 * i, -5.0),
                    )
                })
            })
            .collect();
        let binds: Vec<Mat4> = (0..5)
            .map(|i| Mat4::from_translation(Vec3::new(0.0, -10.0 * i as f32, 1.0)))
            .collect();
        let mut reference = Vec::new();
        ember_animation::joint_palette(&mesh, &joints, &binds, &mut reference);
        let mut rows = vec![JointMatrix::default(); joints.len()];
        joint_palette_into(&mesh, &binds, |i| joints[i], &mut rows);
        // A missing joint (3) and a joint without a bind matrix (5) are the identity.
        reference.push(Mat4::IDENTITY);
        assert_eq!(rows.len(), reference.len());
        for (row, m) in rows.iter().zip(&reference) {
            assert_eq!(row.to_mat4(), *m);
        }
        let mut flat = vec![JointMatrix::default(); 2];
        joint_palette_into(&Mat4::ZERO, &binds, |i| joints[i], &mut flat);
        assert_eq!(flat, vec![JointMatrix::IDENTITY; 2]);
        let mut bad = vec![JointMatrix::default(); 1];
        joint_palette_into(&mesh, &binds, |_| Some(Mat4::NAN), &mut bad);
        assert_eq!(bad, vec![JointMatrix::IDENTITY]);
    }

    #[test]
    fn deform_reservations_share_a_skin_between_levels_of_detail() {
        use ember_renderer::gltf_import::GltfSkin;
        let node = |skin: Option<usize>, weights: Vec<f32>| ember_renderer::ImportedNode {
            name: String::new(),
            parent: None,
            translation: Vec3::ZERO,
            rotation: glam::Quat::IDENTITY,
            scale: Vec3::ONE,
            primitives: Vec::new(),
            primitive_materials: Vec::new(),
            skin,
            weights,
            visible: true,
        };
        let skin = GltfSkin {
            joints: vec![0, 1, 2],
            inverse_bind_matrices: vec![Mat4::IDENTITY; 3],
            name: String::new(),
            skeleton: None,
        };
        let model = Arc::new(ImportedModel {
            // LOD 0 and LOD 1 bind skin 0 (LOD 1 also morphs), a third node skin 1.
            nodes: vec![
                node(Some(0), Vec::new()),
                node(Some(0), vec![0.5, 0.25]),
                node(Some(1), Vec::new()),
            ],
            skins: vec![skin.clone(), skin],
            ..ImportedModel::default()
        });
        let mut world = World::new();
        let id = world.spawn_named("character");
        let other = world.spawn_named("other");
        let mut frame = DeformFrame::default();
        frame.reset();
        frame.share_skin(Some(id));
        let lod0 = frame
            .reserve(&world, id, true, &model, 0, Mat4::IDENTITY)
            .unwrap();
        let lod1 = frame
            .reserve(&world, id, true, &model, 1, Mat4::IDENTITY)
            .unwrap();
        // Another skin and another entity get palettes of their own.
        let skin1 = frame
            .reserve(&world, id, true, &model, 2, Mat4::IDENTITY)
            .unwrap();
        let elsewhere = frame
            .reserve(&world, other, true, &model, 0, Mat4::IDENTITY)
            .unwrap();
        frame.share_skin(None);
        let after = frame
            .reserve(&world, id, true, &model, 0, Mat4::IDENTITY)
            .unwrap();
        assert_eq!(
            (lod1.joint_offset, lod1.joint_count),
            (lod0.joint_offset, lod0.joint_count)
        );
        assert_eq!((lod1.weight_count, lod0.weight_count), (2, 0));
        assert_ne!(skin1.joint_offset, lod0.joint_offset);
        assert_ne!(elsewhere.joint_offset, lod0.joint_offset);
        assert_ne!(after.joint_offset, lod0.joint_offset, "sharing ended");
        assert_eq!(frame.skin_jobs.len(), 4);
        assert_eq!(frame.joint_len, 12);
    }

    /// The editor builds its scene renderer on a worker thread while the window opens.
    #[test]
    fn the_scene_renderer_can_start_on_a_worker_thread() {
        fn send<T: Send>() {}
        send::<SceneRenderer>();
    }

    /// Warming up compiles the common pipelines and draws offscreen without errors; a
    /// real frame follows normally.
    #[test]
    fn warming_up_draws_offscreen_and_leaves_the_renderer_ready() {
        let Ok(ctx) = GpuContext::new_headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let format = ember_renderer::wgpu::TextureFormat::Rgba8UnormSrgb;
        let mut renderer = SceneRenderer::new(&ctx, format).unwrap();
        let settings = SceneSettings::default();
        renderer.warm_up(&ctx, &settings);
        assert!(renderer.take_errors().is_empty());
        let mut world = World::new();
        let cube = world.spawn_named("cube");
        world
            .insert(
                cube,
                MeshRenderer::primitive(Primitive::Sphere, Material::default()),
            )
            .unwrap();
        world.update_global_transforms();
        let pixels = renderer
            .render_to_rgba(
                &ctx,
                &world,
                &settings,
                &NoAssets,
                CameraDesc::look_at(
                    Vec3::new(0.0, 0.0, 3.0),
                    Vec3::ZERO,
                    std::f32::consts::FRAC_PI_3,
                    0.1,
                    50.0,
                ),
                &[],
                &[],
                32,
                32,
            )
            .unwrap();
        assert_eq!(pixels.len(), 32 * 32 * 4);
    }

    /// With screen-space GI on, a still view settles after the frames its accumulation
    /// needs; an edit of the scene or a camera move starts it over, and without
    /// frame-averaged effects there is nothing to wait for.
    #[test]
    fn a_still_view_settles_and_edits_start_it_over() {
        let Ok(ctx) = GpuContext::new_headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let mut renderer =
            SceneRenderer::new(&ctx, ember_renderer::wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let (width, height) = (64, 48);
        let texture = ctx
            .device
            .create_texture(&ember_renderer::wgpu::TextureDescriptor {
                label: Some("settle target"),
                size: ember_renderer::wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: ember_renderer::wgpu::TextureDimension::D2,
                format: renderer.output_format(),
                usage: ember_renderer::wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
        let target = texture.create_view(&Default::default());
        let mut world = World::new();
        let ball = world.spawn_named("ball");
        world.insert(ball, Transform::default()).unwrap();
        world
            .insert(
                ball,
                MeshRenderer::primitive(Primitive::Sphere, Material::default()),
            )
            .unwrap();
        world.update_global_transforms();
        let mut settings = SceneSettings::default();
        settings.environment.ssgi.enabled = true;
        let camera = |z: f32| {
            CameraDesc::look_at(
                Vec3::new(0.0, 0.5, z),
                Vec3::ZERO,
                std::f32::consts::FRAC_PI_3,
                0.1,
                50.0,
            )
        };
        let draw = |r: &mut SceneRenderer, w: &World, s: &SceneSettings, z: f32, n: usize| {
            for _ in 0..n {
                r.render(
                    &ctx,
                    w,
                    s,
                    &NoAssets,
                    camera(z),
                    &[],
                    &[],
                    &[],
                    &target,
                    width,
                    height,
                );
            }
            r.settling()
        };
        assert!(
            draw(&mut renderer, &world, &settings, 3.0, 2),
            "just started"
        );
        assert!(!draw(&mut renderer, &world, &settings, 3.0, 80), "settled");
        assert!(
            !draw(&mut renderer, &world, &settings, 3.0, 1),
            "stays settled"
        );

        world.get_mut::<Transform>(ball).unwrap().translation.x = 0.3;
        world.update_global_transforms();
        assert!(
            draw(&mut renderer, &world, &settings, 3.0, 1),
            "an edit starts over"
        );
        assert!(!draw(&mut renderer, &world, &settings, 3.0, 80));

        assert!(
            draw(&mut renderer, &world, &settings, 2.5, 1),
            "the camera moved"
        );
        assert!(!draw(&mut renderer, &world, &settings, 2.5, 80));

        settings.environment.ssgi.enabled = false;
        assert!(
            !draw(&mut renderer, &world, &settings, 2.5, 1),
            "nothing averages over frames"
        );

        // With eye adaptation the particles' exposure is the one the image got.
        let fixed = settings.environment.effective_exposure_ev();
        assert_eq!(renderer.applied_exposure_ev(&settings.environment), fixed);
        settings.environment.auto_exposure.enabled = true;
        draw(&mut renderer, &world, &settings, 2.5, 10);
        let reading = renderer.read_exposure_reading(&ctx).expect("a reading");
        let applied = renderer.applied_exposure_ev(&settings.environment);
        assert!(
            (applied - (lookdev::REFERENCE_EV100 - reading.camera_ev100)).abs() < 1e-4,
            "{applied} vs {reading:?}"
        );
        assert!(renderer.take_errors().is_empty());
    }

    /// The editor's local view draws only the isolated entities in live frames (their
    /// lights still on); clearing it draws everything again.
    #[test]
    fn a_local_view_draws_only_the_isolated_entities() {
        let Ok(ctx) = GpuContext::new_headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let mut renderer =
            SceneRenderer::new(&ctx, ember_renderer::wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let (width, height) = (64, 48);
        let texture = ctx
            .device
            .create_texture(&ember_renderer::wgpu::TextureDescriptor {
                label: Some("isolation target"),
                size: ember_renderer::wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: ember_renderer::wgpu::TextureDimension::D2,
                format: renderer.output_format(),
                usage: ember_renderer::wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
        let target = texture.create_view(&Default::default());
        let mut world = World::new();
        let mut cubes = Vec::new();
        for x in [-1.0, 0.0, 1.0] {
            let cube = world.spawn_named("cube");
            world
                .insert(cube, Transform::from_translation(Vec3::new(x, 0.0, 0.0)))
                .unwrap();
            world
                .insert(
                    cube,
                    MeshRenderer::primitive(Primitive::Cube, Material::default()),
                )
                .unwrap();
            cubes.push(cube);
        }
        world.update_global_transforms();
        let settings = SceneSettings::default();
        let camera = CameraDesc::look_at(
            Vec3::new(0.0, 1.0, 5.0),
            Vec3::ZERO,
            std::f32::consts::FRAC_PI_3,
            0.1,
            50.0,
        );
        let draws = |r: &mut SceneRenderer| {
            r.render(
                &ctx,
                &world,
                &settings,
                &NoAssets,
                camera,
                &[],
                &[],
                &[],
                &target,
                width,
                height,
            );
            r.frame_stats().triangles
        };
        let all = draws(&mut renderer);
        let only: IdSet = [cubes[1]].into_iter().collect();
        renderer.set_isolation(Some(&only));
        assert_eq!(renderer.isolation(), Some(&only));
        let isolated = draws(&mut renderer);
        assert!(
            isolated < all,
            "{isolated} triangles isolated, {all} in all"
        );
        // Offscreen renders (thumbnails, captures) still see the whole scene.
        let pixels = renderer
            .render_to_rgba(&ctx, &world, &settings, &NoAssets, camera, &[], &[], 32, 32)
            .unwrap();
        assert_eq!(pixels.len(), 32 * 32 * 4);
        renderer.set_isolation(None);
        assert_eq!(draws(&mut renderer), all, "everything again");
        assert!(renderer.take_errors().is_empty());
    }

    /// `builtin:` particle textures are generated without any file, uploaded once and
    /// survive the path cache being cleared by a texture reload.
    #[test]
    fn builtin_particle_textures_need_no_files() {
        use ember_core::pak::{PakAssetSource, PakWriter};
        let Ok(ctx) = GpuContext::new_headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let assets = PakAssetSource::from_bytes(PakWriter::new().to_bytes()).unwrap();
        let mut renderer =
            SceneRenderer::new(&ctx, ember_renderer::wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let flame = renderer
            .particle_texture(&ctx, &assets, "builtin:flame")
            .expect("generated");
        renderer.particle_textures.clear();
        assert_eq!(
            renderer.particle_texture(&ctx, &assets, "builtin:flame"),
            Some(flame),
            "uploaded once"
        );
        for b in BuiltinParticleTexture::ALL {
            assert!(
                renderer
                    .particle_texture(&ctx, &assets, &b.path())
                    .is_some()
            );
        }
        assert_eq!(
            renderer.particle_texture(&ctx, &assets, "builtin:nope"),
            None
        );
    }

    /// A skinned entity with a level of detail sends every level, its capture ranges and
    /// one palette, like a rigid one (captures choose their own levels); the main view
    /// draws the camera's choice.
    #[test]
    fn skinned_levels_of_detail_reach_captures() {
        use ember_core::import_settings::{ModelImportSettings, settings_text};
        use ember_core::pak::{PakAssetSource, PakWriter};
        let Ok(ctx) = GpuContext::new_headless() else {
            eprintln!("skipping GPU test: no adapter");
            return;
        };
        let mut pak = PakWriter::new();
        pak.add(
            "arm.glb",
            ember_renderer::samples::rigged_arm_glb().unwrap(),
        )
        .unwrap();
        let import = ModelImportSettings {
            lod_count: 1,
            ..ModelImportSettings::default()
        };
        pak.add(
            "arm.glb.import.ron",
            settings_text("test", &import).unwrap().into_bytes(),
        )
        .unwrap();
        let assets = PakAssetSource::from_bytes(pak.to_bytes()).unwrap();
        let layout = load_model_nodes(&assets, "arm.glb").unwrap();
        let mut world = World::new();
        instantiate_model(&mut world, &layout, "arm.glb", "Arm");
        world.update_global_transforms();
        let id = world
            .entities()
            .into_iter()
            .find(|&e| world.get::<Lod>(e).is_some())
            .expect("the generated level makes a LOD group");
        assert!(world.has::<Skin>(id));
        let mut renderer =
            SceneRenderer::new(&ctx, ember_renderer::wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let camera = CameraDesc::look_at(Vec3::new(0.0, 1.0, 4.0), Vec3::Y, 0.8, 0.1, 100.0);
        let settings = SceneSettings::default();
        for _ in 0..2 {
            renderer.extract(
                &ctx,
                &world,
                &settings,
                &assets,
                &camera,
                &[],
                LodView::Offscreen,
            );
            let draws: Vec<&DrawItem> = renderer
                .draws
                .iter()
                .filter(|d| d.deform.is_some())
                .collect();
            assert_eq!(draws.len(), 2, "both levels are sent");
            assert_eq!(draws.iter().filter(|d| d.lod.main).count(), 1);
            assert!(draws[0].lod.main, "the camera is close: LOD 0");
            assert_eq!(draws[0].lod.near, 0.0);
            assert_eq!(draws[0].lod.far, draws[1].lod.near, "the ranges meet");
            assert_eq!(draws[1].lod.far, f32::INFINITY);
            let joints = |d: &DrawItem| d.deform.map(|d| (d.joint_offset, d.joint_count));
            assert_eq!(joints(draws[0]), joints(draws[1]), "one palette");
            assert_eq!(renderer.deform_frame.skin_jobs.len(), 1);
        }
    }

    #[test]
    fn alpha_modes_map_to_the_renderer() {
        use ember_core::AlphaMode as Scene;
        use ember_renderer::AlphaMode as Gpu;
        assert_eq!(alpha_mode(Scene::Opaque), Gpu::Opaque);
        assert_eq!(alpha_mode(Scene::Blend), Gpu::Blend);
        assert_eq!(alpha_mode(Scene::Mask(0.3)), Gpu::Mask(0.3));
        assert_eq!(alpha_mode(Scene::Mask(4.0)), Gpu::Mask(1.0));
        assert_eq!(alpha_mode(Scene::Mask(f32::NAN)), Gpu::Mask(0.5));
    }

    #[test]
    fn ray_hits_unit_box() {
        let b = Aabb {
            min: Vec3::splat(-0.5),
            max: Vec3::splat(0.5),
        };
        let t = ray_obb(Vec3::new(0.0, 0.0, 5.0), Vec3::NEG_Z, Mat4::IDENTITY, b).unwrap();
        assert!((t - 4.5).abs() < 1e-5);
        assert!(ray_obb(Vec3::new(2.0, 0.0, 5.0), Vec3::NEG_Z, Mat4::IDENTITY, b).is_none());
        assert!(ray_obb(Vec3::new(0.0, 0.0, 5.0), Vec3::Z, Mat4::IDENTITY, b).is_none());
        // From inside the box the exit distance is returned.
        let t = ray_obb(Vec3::ZERO, Vec3::X, Mat4::IDENTITY, b).unwrap();
        assert!((t - 0.5).abs() < 1e-5);
    }

    #[test]
    fn ray_hits_scaled_rotated_box() {
        use ember_core::glam::Quat;
        let b = Aabb {
            min: Vec3::splat(-0.5),
            max: Vec3::splat(0.5),
        };
        let m = Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 1.0, 1.0),
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            Vec3::new(0.0, 0.0, -10.0),
        );
        // Rotated 90°: the 4-unit long axis now lies along Z.
        let t = ray_obb(Vec3::new(0.0, 0.0, 0.0), Vec3::NEG_Z, m, b).unwrap();
        assert!((t - 8.0).abs() < 1e-4, "{t}");
        assert!(ray_obb(Vec3::ZERO, Vec3::NEG_Z, Mat4::ZERO, b).is_none());
    }

    #[test]
    fn settings_mapping() {
        let mut env = EnvironmentSettings {
            tonemapping: Tonemapping::AgX,
            exposure_ev: 1.0,
            ..EnvironmentSettings::default()
        };
        env.shadows.cascades = 9;
        env.bloom.enabled = false;
        env.bloom.size = 1.5;
        env.bloom.lens_dirt_intensity = 2.0;
        env.fog.enabled = true;
        env.fog.mode = FogMode::ExponentialSquared;
        env.fog.density = 0.3;
        env.grading.saturation = 0.5;
        env.grading.lut_strength = 0.25;
        env.auto_exposure.enabled = true;
        env.auto_exposure.max_ev100 = 18.0;
        env.hdri_rotation = 90.0;
        env.sky_intensity = 0.5;
        env.msaa_samples = 4;
        env.fxaa = false;
        env.ssao.direct_lighting = 0.75;
        env.shadows.max_local_shadows = 2;
        env.ibl_tint = Vec3::new(1.0, 0.5, 0.25);
        env.flat_ambient_color = Vec3::new(1.0, 0.5, 0.0);
        env.flat_ambient_intensity = 0.25;
        let s = render_settings(&env);
        assert_eq!(s.tonemapper, Tonemapper::AgX);
        assert_eq!(s.exposure, 2.0);
        assert_eq!(s.shadows.cascades, 4);
        assert!(!s.bloom.enabled);
        assert_eq!((s.bloom.spread, s.bloom.dirt_intensity), (1.5, 2.0));
        assert!(s.fog.enabled && s.fog.density == 0.3);
        assert_eq!(s.fog.mode, ember_renderer::FogMode::ExponentialSquared);
        assert_eq!(s.grading.saturation, 0.5);
        assert_eq!(s.grading.lut_strength, 0.25);
        assert!(
            s.auto_exposure.enabled && s.auto_exposure.max_ev == 3.0,
            "EV100 18 is 3 over the reference"
        );
        assert!((s.environment_rotation - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        assert_eq!(s.sky_intensity, 0.5);
        assert_eq!(s.msaa_samples, 4);
        assert!(!s.fxaa);
        assert_eq!(s.ssao.direct_lighting_strength, 0.75);
        assert_eq!(s.shadows.max_local_shadows, 2);
        assert_eq!(s.ibl_tint, Vec3::new(1.0, 0.5, 0.25));
        assert_eq!(s.ambient_light, Vec3::new(0.25, 0.125, 0.0));
    }

    #[test]
    fn orthographic_cameras_and_rays() {
        let mut w = World::new();
        let c = w.spawn();
        w.insert(
            c,
            Camera {
                orthographic: true,
                ortho_size: 4.0,
                exposure_compensation: -1.0,
                override_grading: true,
                ..Camera::default()
            },
        )
        .unwrap();
        w.insert(c, Transform::from_translation(Vec3::new(0.0, 0.0, 10.0)))
            .unwrap();
        w.update_global_transforms();
        let d = camera_desc(&w, c).unwrap();
        assert_eq!(d.ortho_half_height, Some(4.0));
        assert_eq!(d.exposure_compensation, -1.0);
        assert!(d.grading.is_some());
        // Orthographic rays are parallel: two pixels give parallel rays from different
        // origins on the near plane.
        let size = Vec2::new(200.0, 100.0);
        let (o1, d1) = screen_ray(&d, Vec2::new(0.0, 50.0), size);
        let (o2, d2) = screen_ray(&d, Vec2::new(200.0, 50.0), size);
        assert!(d1.abs_diff_eq(Vec3::NEG_Z, 1e-4) && d2.abs_diff_eq(Vec3::NEG_Z, 1e-4));
        // Half height 4 at aspect 2: the view spans x = -8..8.
        assert!(
            (o1.x + 8.0).abs() < 1e-3 && (o2.x - 8.0).abs() < 1e-3,
            "{o1} {o2}"
        );
        // The ray round-trips through world_to_screen.
        let p = Vec3::new(3.0, -1.0, -20.0);
        let s = world_to_screen(&d, p, size).unwrap();
        let (o, dir) = screen_ray(&d, s, size);
        let t = (p - o).dot(dir);
        assert!((o + dir * t).abs_diff_eq(p, 1e-3));
    }

    #[test]
    fn primary_sun_is_the_first_shadow_caster() {
        let lit = DirectionalLight {
            cast_shadows: false,
            ..DirectionalLight::default()
        };
        let shadowed = DirectionalLight::default();
        assert_eq!(primary_sun([lit, shadowed, shadowed].iter()), 1);
        assert_eq!(primary_sun([lit, lit].iter()), 0);
        assert_eq!(primary_sun([].iter()), 0);
    }

    #[test]
    fn light_temperature_tints_colors() {
        assert_eq!(light_color(Vec3::ONE, false, 2000.0), Vec3::ONE);
        let warm = light_color(Vec3::ONE, true, 2700.0);
        assert!(warm.x > warm.z);
        let tinted = light_color(Vec3::new(0.0, 1.0, 0.0), true, 2700.0);
        assert_eq!(tinted.x, 0.0, "multiplies the authored color");
        assert!(light_color(Vec3::ONE, true, f32::NAN).is_finite());
    }

    /// Slots number the primitives of the mesh renderer's own node; a LOD level uses the
    /// slot of the own primitive with the same glTF material, not the same position.
    /// Named slots follow their material through reorders and onto a level's own materials.
    #[test]
    fn lod_levels_use_the_slot_of_their_gltf_material() {
        let node = |materials: Vec<Option<usize>>| ember_renderer::ImportedNode {
            name: String::new(),
            parent: None,
            translation: Vec3::ZERO,
            rotation: glam::Quat::IDENTITY,
            scale: Vec3::ONE,
            primitives: Vec::new(),
            primitive_materials: materials,
            skin: None,
            weights: Vec::new(),
            visible: true,
        };
        let model = ImportedModel {
            nodes: vec![
                node(vec![Some(0), Some(1)]),
                // A coarser level with the materials in the other order and a third one.
                node(vec![Some(1), Some(0), Some(2), None]),
            ],
            material_names: vec!["a".into(), "b".into(), "c".into()],
            ..ImportedModel::default()
        };
        let own = MeshSource::Gltf {
            path: "m.glb".into(),
            node: 0,
        };
        // Unnamed slots (older scenes): by position.
        let by_index = MeshRenderer {
            mesh: own.clone(),
            material_slots: vec![Some("0".into()), Some("1".into())],
            ..MeshRenderer::default()
        };
        let slot = |mr: &MeshRenderer, path: &str, node: usize, index: usize| {
            slot_asset(&model, mr, path, node, index).map(str::to_string)
        };
        assert_eq!(slot(&by_index, "m.glb", 0, 1).as_deref(), Some("1"));
        assert_eq!(slot(&by_index, "m.glb", 1, 0).as_deref(), Some("1"));
        assert_eq!(slot(&by_index, "m.glb", 1, 1).as_deref(), Some("0"));
        assert_eq!(slot(&by_index, "m.glb", 1, 2), None, "no slot");
        assert_eq!(slot(&by_index, "m.glb", 1, 3), None, "default");
        assert_eq!(slot(&by_index, "other.glb", 0, 0), None);
        let elsewhere = MeshRenderer {
            mesh: MeshSource::default(),
            ..by_index.clone()
        };
        assert_eq!(slot(&elsewhere, "m.glb", 0, 0), None);
        // Named slots, written for the opposite primitive order, plus the level's own `c`.
        let named = MeshRenderer {
            mesh: own,
            material_slots: vec![Some("B".into()), Some("A".into()), Some("C".into())],
            material_slot_names: vec!["b".into(), "a".into(), "c".into()],
            ..MeshRenderer::default()
        };
        assert_eq!(slot(&named, "m.glb", 0, 0).as_deref(), Some("A"));
        assert_eq!(slot(&named, "m.glb", 0, 1).as_deref(), Some("B"));
        assert_eq!(slot(&named, "m.glb", 1, 0).as_deref(), Some("B"));
        assert_eq!(slot(&named, "m.glb", 1, 2).as_deref(), Some("C"));
        assert_eq!(slot(&named, "m.glb", 1, 3), None, "default");
    }

    #[test]
    fn gltf_materials_take_overrides_and_tint() {
        let own = MaterialParams {
            roughness: 0.9,
            metallic: 0.2,
            emissive: Vec3::new(1.0, 0.0, 0.0),
            emissive_strength: 4.0,
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            ..MaterialParams::default()
        };
        let mut mr = MeshRenderer::default();
        // Nothing set: the model's own material, unchanged except for premultiplied glow.
        let m = layer_params(own, &mr);
        assert_eq!(m.roughness, 0.9);
        assert_eq!(m.emissive, Vec3::new(4.0, 0.0, 0.0));
        assert_eq!(m.emissive_strength, 1.0);
        assert_eq!(m.base_color, own.base_color);
        mr.material_overrides.roughness = Some(0.3);
        mr.material_overrides.emissive_strength = Some(1.0);
        mr.material_overrides.uv_transform = Some(lookdev::UvTransform {
            scale: Vec2::splat(3.0),
            ..lookdev::UvTransform::default()
        });
        mr.material.base_color = Vec4::new(1.0, 0.0, 1.0, 1.0);
        mr.material.emissive = Vec3::new(0.0, 1.0, 0.0);
        mr.material.alpha_mode = ember_core::AlphaMode::Blend;
        let m = layer_params(own, &mr);
        assert_eq!(m.roughness, 0.3);
        assert_eq!(m.metallic, 0.2, "not overridden");
        assert_eq!(m.uv_transform.scale, Vec2::splat(3.0));
        assert_eq!(m.base_color, Vec4::new(0.5, 0.0, 0.5, 1.0));
        // The inline glow is added once, not scaled by the model's strength.
        assert_eq!(m.emissive, Vec3::new(1.0, 1.0, 0.0));
        assert_eq!(m.alpha_mode, alpha_mode(ember_core::AlphaMode::Blend));
        // Same result as the scene-side rules for an equivalent material.
        let scene_side = lookdev::layer_material(
            &Material {
                roughness: 0.9,
                metallic: 0.2,
                emissive: Vec3::new(1.0, 0.0, 0.0),
                emissive_strength: 4.0,
                base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
                ..Material::default()
            },
            &mr.material,
            &mr.material_overrides,
        );
        assert_eq!(scene_side.emissive, m.emissive);
        assert_eq!(scene_side.roughness, m.roughness);
        assert_eq!(scene_side.base_color, m.base_color);
    }

    #[test]
    fn material_uv_and_samplers_map_to_the_renderer() {
        let m = Material {
            uv_transform: lookdev::UvTransform {
                scale: Vec2::splat(2.0),
                offset: Vec2::new(0.5, 0.0),
                rotation: 90.0,
            },
            filter: TextureFilter::Nearest,
            wrap_u: TextureWrap::Clamp,
            wrap_v: TextureWrap::Mirror,
            ..Material::default()
        };
        let t = uv_transform(&m.uv_transform);
        assert!((t.rotation - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        assert_eq!(t.scale, Vec2::splat(2.0));
        let s = sampler_options(&m);
        assert_eq!(s.filter, ember_renderer::TextureFilter::Nearest);
        assert_eq!(s.wrap_u, ember_renderer::TextureWrap::Clamp);
        assert_eq!(s.wrap_v, ember_renderer::TextureWrap::Mirror);
        // Slots with their own sampler keep it; the others follow the material.
        let mut own = m.clone();
        own.texture_samplers.normal = Some(lookdev::TextureSampling::default());
        let slots = slot_samplers(&own);
        assert_eq!(slots[2], Some(SamplerOptions::default()));
        assert!(slots[0].is_none() && slots[4].is_none());
        assert_eq!(slot_samplers(&m), [None; 5]);
    }

    #[test]
    fn inactive_entities_are_not_drawn() {
        let mut w = World::new();
        let group = w.spawn_named("group");
        let mesh = w.spawn_named("mesh");
        w.insert(
            mesh,
            MeshRenderer::primitive(Primitive::Cube, Material::default()),
        )
        .unwrap();
        w.set_parent(mesh, Some(group)).unwrap();
        let lamp = w.spawn_named("lamp");
        w.insert(lamp, PointLight::default()).unwrap();
        w.set_parent(lamp, Some(group)).unwrap();
        let sun = w.spawn_named("sun");
        w.insert(sun, DirectionalLight::default()).unwrap();
        let cam = w.spawn_named("cam");
        w.insert(cam, Camera::default()).unwrap();
        let cam2 = w.spawn_named("cam2");
        w.insert(cam2, Camera::default()).unwrap();
        w.update_global_transforms();
        let c = SceneContents::gather(&w);
        assert_eq!(
            (c.meshes.len(), c.suns.len(), c.point_lights.len()),
            (1, 1, 1)
        );
        assert_eq!(active_camera(&w), Some(cam));

        w.set_active(group, false).unwrap();
        w.set_active(sun, false).unwrap();
        w.set_active(cam, false).unwrap();
        let c = SceneContents::gather(&w);
        assert!(c.meshes.is_empty() && c.suns.is_empty() && c.point_lights.is_empty());
        assert_eq!(
            active_camera(&w),
            Some(cam2),
            "inactive cameras are skipped"
        );

        w.set_active(group, true).unwrap();
        let c = SceneContents::gather(&w);
        assert_eq!(c.meshes[0].0, mesh, "drawn again after reactivation");
        assert_eq!(c.point_lights[0].0, lamp);
    }

    #[test]
    fn camera_from_entity() {
        let mut w = World::new();
        let c = w.spawn();
        w.insert(c, Camera::default()).unwrap();
        w.insert(c, Transform::from_translation(Vec3::new(0.0, 0.0, 5.0)))
            .unwrap();
        w.update_global_transforms();
        let d = camera_desc(&w, c).unwrap();
        assert!(
            d.view
                .transform_point3(Vec3::ZERO)
                .abs_diff_eq(Vec3::new(0.0, 0.0, -5.0), 1e-5)
        );
        assert_eq!(d.position, Vec3::new(0.0, 0.0, 5.0));
        assert!(camera_desc(&w, EntityId(99)).is_none());
        let g = game_camera(&w);
        assert_eq!(g.position, d.position);
        let empty = World::new();
        assert!(game_camera(&empty).position.length() > 0.0);
    }

    #[test]
    fn model_instantiation_mirrors_hierarchy() {
        use ember_core::glam::Quat;
        let node = |name: &str, parent, has_mesh| ModelNode {
            name: name.into(),
            parent,
            transform: Transform {
                translation: Vec3::X,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
            has_mesh,
            skin: None,
            bounds: None,
            visible: true,
            physics: None,
        };
        let mut hidden = node("hidden", Some(0), true);
        hidden.visible = false;
        let nodes = ModelLayout {
            nodes: vec![
                node("root", None, false),
                node("child", Some(0), true),
                hidden,
            ],
            animations: vec![],
        };
        let mut w = World::new();
        let root = instantiate_model(&mut w, &nodes, "m.glb", "Model");
        assert!(!w.has::<Animator>(root), "no clips, no animator");
        let kids = w.children(root);
        assert_eq!(kids.len(), 1);
        assert_eq!(w.name(kids[0]), "root");
        let grand = w.children(kids[0]);
        assert_eq!(w.name(grand[0]), "child");
        assert!(w.get::<MeshRenderer>(grand[0]).unwrap().visible);
        assert_eq!(w.name(grand[1]), "hidden");
        assert!(
            !w.get::<MeshRenderer>(grand[1]).unwrap().visible,
            "KHR_node_visibility hides the mesh"
        );
        assert!(
            w.global_transform(grand[0])
                .translation()
                .abs_diff_eq(Vec3::new(2.0, 0.0, 0.0), 1e-5)
        );
        assert!(
            !w.has::<MeshRenderer>(kids[0]),
            "nodes without geometry have no renderer"
        );
        assert_eq!(
            w.get::<MeshRenderer>(grand[0]).unwrap().mesh,
            MeshSource::Gltf {
                path: "m.glb".into(),
                node: 1
            }
        );
    }

    #[test]
    fn sandbox_model_loads_on_the_cpu() {
        let dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
        let assets = ember_core::assets::FsAssetSource::new(dir);
        let nodes = load_model_nodes(&assets, "assets/models/textured_crate.glb").unwrap();
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes.iter().filter(|n| n.has_mesh).count(), 2);
        assert!(nodes.animations.is_empty());

        // The rigged arm: a skinned mesh bound to three joints, and three clips.
        let arm = load_model_nodes(&assets, "assets/models/rigged_arm.glb").unwrap();
        assert_eq!(arm.animations, ["wave", "bend", "walk"]);
        let mut w = World::new();
        let root = instantiate_model(&mut w, &arm, "assets/models/rigged_arm.glb", "Arm");
        let animator = (*w.get::<Animator>(root).unwrap()).clone();
        assert_eq!(animator.source, "assets/models/rigged_arm.glb");
        assert_eq!(animator.nodes.len(), 5);
        let mesh = animator.nodes[3];
        assert_eq!(w.name(mesh), "ArmMesh");
        let skin = (*w.get::<Skin>(mesh).unwrap()).clone();
        let names: Vec<String> = skin.joints.iter().map(|j| w.name(*j)).collect();
        assert_eq!(names, ["Bone0", "Bone1", "Bone2"]);
        assert!(load_model_nodes(&assets, "assets/models/missing.glb").is_err());
        assert!(
            load_model_nodes(&assets, "ember.project.ron").is_err(),
            "not a glTF file"
        );
    }
}
