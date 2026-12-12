//! Offscreen pictures of assets: a material on a sphere, a material graph on its chosen
//! preview mesh (sphere, cube or plane), a model or a prefab framed by its bounds, an HDRI
//! sky around a mirror ball.
//!
//! The asset browser's thumbnails, the material inspector's preview sphere
//! ([`crate::gui::previews`]) and the `asset.preview` RPC method all draw through
//! [`render`], so an agent sees the same picture a user does. A preview is a small world of
//! its own (the asset plus a key light) rendered with the engine's `SceneRenderer`; give it a
//! renderer that does not draw the scene, so the scene's cached assets and level-of-detail
//! memory stay untouched.
//!
//! Rendering is split in two so the editor never stalls on a big file: [`prepare`] does
//! the CPU work (reading and decoding the model, its textures, the HDRI) and can run on a
//! worker thread; [`render_prepared`] uploads what was decoded and draws, on the thread that
//! owns the GPU. [`render`] does both in a row for callers without a worker (RPC hosts).
//!
//! Materials and models are lit the way the project chose ([`PreviewEnvironment`]): by
//! default like the open scene (its sky, ambient light, exposure and sun), so a thumbnail
//! shows what placing the asset will show. Skies are expensive to switch to (the panorama is
//! filtered for image-based lighting on the GPU), so a worker with a GPU filters them
//! itself, scaled down to [`PREVIEW_SKY_WIDTH`], and keeps the last few
//! ([`PreviewSkies`]); the thread that draws then only switches bind groups.

use std::collections::{BTreeSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::SystemTime;

use ember_runtime::asset_import::{self, ModelDetail};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{EulerRot, Quat, Vec3, Vec4};
use ember_runtime::core::import_settings::TextureUse;
use ember_runtime::core::lookdev::MATERIAL_EXTENSION;
use ember_runtime::core::prefab::{ExpandedPrefab, PrefabCache};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::world::{EntityRecord, OutsideRefs};
use ember_runtime::core::{
    DirectionalLight, Material, MeshRenderer, MeshSource, Primitive, Transform, World,
};
use ember_runtime::render::{
    ModelLayout, SceneRenderer, environment_options, instantiate_model, scene_layout,
};
use ember_runtime::renderer::image_data::RgbaF32Image;
use ember_runtime::renderer::{
    CameraDesc, EnvironmentFilter, EnvironmentOptions, FilteredEnvironment, GpuContext,
};
use ember_runtime::scene_manager::{
    AssetUploadQueue, DecodedAsset, add_material_textures, material_asset_textures, scene_assets,
};
use ember_runtime::texture_cache;
use serde::Serialize;

pub use crate::core::PreviewEnvironment;
use crate::core::{EditorCore, EditorError, EditorResult};

/// HDRI files larger than this are not previewed (decoding would stall the editor).
const MAX_HDRI_BYTES: u64 = 256 * 1024 * 1024;
/// Widest sky panorama a preview uses (a 4K or 8K HDRI is scaled down first): enough for a
/// sharp sky behind a 256-pixel preview, and filtering it takes a fraction of the time.
pub const PREVIEW_SKY_WIDTH: u32 = 1024;
/// Filtered skies a [`PreviewSkies`] keeps (about 8 MiB of GPU memory each).
pub const MAX_PREVIEW_SKIES: usize = 8;
/// Smallest and largest preview edge in pixels.
pub const SIZE_RANGE: (u32, u32) = (16, 1024);

/// What a preview shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    /// A `.material.ron` on a sphere.
    Material,
    /// A `.matgraph` material graph on its preview mesh.
    MaterialGraph,
    /// A glTF model framed by its bounds.
    Model,
    /// An HDRI sky around a mirror ball.
    Hdri,
    /// A `.prefab.ron`: everything it draws (nested prefabs expanded), framed by its
    /// bounds. A prefab that draws nothing (a light, an empty with a script) has no
    /// picture and keeps its icon.
    Prefab,
}

impl PreviewKind {
    /// The preview kind of an asset path, if it has previews.
    pub fn of(path: &str) -> Option<Self> {
        let p = path.to_ascii_lowercase();
        if p.ends_with(MATERIAL_EXTENSION) {
            Some(Self::Material)
        } else if ember_runtime::core::material_graph::is_graph_path(&p)
            || ember_runtime::core::material_graph::is_function_path(&p)
        {
            Some(Self::MaterialGraph)
        } else if p.ends_with(".glb") || p.ends_with(".gltf") {
            Some(Self::Model)
        } else if p.ends_with(".hdr") {
            Some(Self::Hdri)
        } else if p.ends_with(".prefab.ron") {
            Some(Self::Prefab)
        } else {
            None
        }
    }
}

/// One preview to render.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewJob {
    /// The asset.
    pub path: String,
    /// Edge length in pixels.
    pub size: u32,
    /// What to draw.
    pub kind: PreviewKind,
    /// Rotation of a model's root from older import settings that apply the up-axis fix to
    /// placed instances ([`crate::core::ModelImportSettings::placement_transform`]); newer
    /// settings bake it into the model itself, and this is the identity.
    pub root_rotation: Quat,
    /// A model's extracted material assets by glTF material index (its import settings):
    /// the preview shows what placing the model shows.
    pub materials: Vec<Option<String>>,
    /// The glTF material slot keys those were extracted for
    /// ([`crate::core::ModelImportSettings::material_names`]), so a re-exported model with
    /// its materials in another order still gets the right ones.
    pub material_names: Vec<String>,
    /// How materials and models are lit (HDRI previews light with their own sky).
    pub stage: PreviewStage,
    /// For a material: unsaved values to show instead of the file's (the material editor
    /// while a value is dragged).
    pub draft: Option<Material>,
    /// For a prefab: its expansion (nested prefabs resolved), or why it cannot be read.
    pub prefab: Option<Result<Arc<ExpandedPrefab>, String>>,
}

impl PreviewJob {
    /// The preview of a project asset at `size` pixels (clamped to [`SIZE_RANGE`]).
    pub fn for_asset(core: &EditorCore, path: &str, size: u32) -> EditorResult<Self> {
        let path = ember_runtime::core::assets::normalize_path(path)
            .map_err(|e| EditorError::Invalid(e.to_string()))?;
        let kind = PreviewKind::of(&path).ok_or_else(|| {
            EditorError::Invalid(format!(
                "`{path}` has no preview (materials, .glb/.gltf models, prefabs and .hdr skies do)"
            ))
        })?;
        // Expanding reads only the small prefab files; the models and textures they draw
        // are decoded by `prepare`, off the UI thread.
        let prefab = (kind == PreviewKind::Prefab).then(|| {
            let assets: Arc<dyn AssetSource> = core.assets.clone();
            PrefabCache::new(assets)
                .expand(&path)
                .map_err(|e| e.to_string())
        });
        let settings = match kind {
            PreviewKind::Model => core.model_import_settings(&path).unwrap_or_default(),
            _ => crate::core::ModelImportSettings::default(),
        };
        let stage = match kind {
            PreviewKind::Hdri => PreviewStage::studio(),
            _ => PreviewStage::of(core, core.preview_environment()),
        };
        Ok(Self {
            path,
            size: size.clamp(SIZE_RANGE.0, SIZE_RANGE.1),
            kind,
            root_rotation: settings
                .placement_transform()
                .map_or(Quat::IDENTITY, |(rotation, _)| rotation),
            materials: settings.materials,
            material_names: settings.material_names,
            stage,
            draft: None,
            prefab,
        })
    }

    /// The sky this preview is lit with and how it is filtered (the same options the
    /// renderer would use), if it is an HDRI.
    pub fn sky(&self) -> Option<(String, EnvironmentOptions)> {
        let settings = stage_settings(self);
        let env = &settings.environment;
        let hdri = env.hdri.clone()?;
        Some((hdri, environment_options(env, self.light().is_some())))
    }

    /// The directional light of the preview.
    fn light(&self) -> Option<PreviewSun> {
        match self.kind {
            PreviewKind::Hdri => PreviewStage::studio().sun,
            _ => self.stage.sun,
        }
    }
}

/// The directional light of a preview.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PreviewSun {
    /// World rotation of the light (it shines along its -Z).
    pub rotation: Quat,
    /// Colour and intensity (never casts shadows here).
    pub light: DirectionalLight,
}

/// The lighting of a material or model preview: the sky and ambient settings (the sky
/// itself is not shown; previews sit on a neutral background) and the key light.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PreviewStage {
    /// Sky, ambient light, exposure and tone mapping (no fog, no eye adaptation).
    pub environment: ember_runtime::core::scene::EnvironmentSettings,
    /// The key light, if any.
    pub sun: Option<PreviewSun>,
}

impl PreviewStage {
    /// The neutral studio: the built-in sky and a fixed key light from the upper left.
    pub fn studio() -> Self {
        let mut environment = SceneSettings::default().environment;
        // A neutral grey sky: the default procedural sky is blue and tinted every material.
        environment.sky_gradient = Some(crate::core::sky_presets::studio_gradient());
        environment.show_skybox = false;
        environment.clear_color = Vec3::new(0.035, 0.037, 0.045);
        environment.fog.enabled = false;
        environment.auto_exposure.enabled = false;
        Self {
            environment,
            sun: Some(PreviewSun {
                rotation: Quat::from_euler(EulerRot::YXZ, -0.7, -0.75, 0.0),
                light: DirectionalLight {
                    cast_shadows: false,
                    ..DirectionalLight::default()
                },
            }),
        }
    }

    /// The stage `choice` describes in `core`'s project and open scene.
    pub fn of(core: &EditorCore, choice: &PreviewEnvironment) -> Self {
        let mut stage = Self::studio();
        match choice {
            PreviewEnvironment::Studio => {}
            PreviewEnvironment::Hdri(path) => stage.environment.hdri = Some(path.clone()),
            PreviewEnvironment::Sky(preset) => {
                preset.apply_environment(&mut stage.environment);
                stage.environment.show_skybox = false;
                let (elevation, intensity, _) = preset.sun_and_exposure();
                if let Some(sun) = stage.sun.as_mut() {
                    sun.rotation = crate::core::sky_presets::sun_rotation(elevation, 200.0);
                    sun.light.intensity = intensity;
                }
            }
            PreviewEnvironment::Scene => {
                let scene = &core.settings.environment;
                let env = &mut stage.environment;
                env.hdri = scene.hdri.clone();
                env.sky_gradient = scene.sky_gradient;
                env.physical_sky = scene.physical_sky;
                env.hdri_rotation = scene.hdri_rotation;
                env.ibl_intensity = scene.ibl_intensity;
                env.ibl_tint = scene.ibl_tint;
                env.ibl_max_radiance = scene.ibl_max_radiance;
                env.flat_ambient_color = scene.flat_ambient_color;
                env.flat_ambient_intensity = scene.flat_ambient_intensity;
                env.exposure_ev = scene.exposure_ev;
                env.legacy_exposure = scene.legacy_exposure;
                env.tonemapping = scene.tonemapping;
                stage.sun = scene_sun(&core.world);
            }
        }
        stage
    }

    /// A number that changes when the stage's settings or its sky file change (cached
    /// previews lit by an older stage render again).
    pub fn fingerprint(&self, assets: &dyn AssetSource) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        serde_json::to_string(self).unwrap_or_default().hash(&mut h);
        let modified: Option<SystemTime> = self
            .environment
            .hdri
            .as_deref()
            .and_then(|p| assets.modified(p));
        modified.hash(&mut h);
        h.finish()
    }
}

/// The first active directional light of `world` (lowest id), for previews lit like the
/// scene.
fn scene_sun(world: &World) -> Option<PreviewSun> {
    let mut ids = world.entities();
    ids.sort();
    ids.into_iter().find_map(|id| {
        if !world.is_active(id) {
            return None;
        }
        let light = *world.get::<DirectionalLight>(id)?;
        let rotation = world.global_transform(id).to_transform().rotation;
        Some(PreviewSun {
            rotation: if rotation.is_finite() {
                rotation.normalize()
            } else {
                Quat::IDENTITY
            },
            light: DirectionalLight {
                cast_shadows: false,
                ..light
            },
        })
    })
}

/// Settings of the preview stage: an HDRI preview shows its sky; materials and models sit
/// on a neutral background lit by the job's stage. No fog or eye adaptation.
fn stage_settings(job: &PreviewJob) -> SceneSettings {
    let mut s = SceneSettings::default();
    match job.kind {
        PreviewKind::Hdri => {
            let env = &mut s.environment;
            env.hdri = Some(job.path.clone());
            env.show_skybox = true;
            env.fog.enabled = false;
            env.auto_exposure.enabled = false;
        }
        _ => s.environment = job.stage.environment.clone(),
    }
    s
}

/// A world with the preview's key light.
fn stage_world(job: &PreviewJob) -> World {
    let mut world = World::new();
    add_stage_light(&mut world, job);
    world
}

/// Adds the preview's key light to `world`.
fn add_stage_light(world: &mut World, job: &PreviewJob) {
    if let Some(sun) = job.light() {
        let id = world.spawn_named("Preview light");
        let _ = world.insert(
            id,
            Transform {
                rotation: sun.rotation,
                ..Transform::default()
            },
        );
        let _ = world.insert(id, sun.light);
    }
}

fn sphere(world: &mut World, renderer: MeshRenderer) {
    let id = world.spawn_named("Preview sphere");
    let _ = world.insert(id, Transform::default());
    let _ = world.insert(
        id,
        MeshRenderer {
            mesh: MeshSource::Primitive(Primitive::Sphere),
            cast_shadows: false,
            ..renderer
        },
    );
}

/// The CPU half of a preview (see the module docs): decoded assets ready for upload and
/// what the preview world needs.
#[derive(Debug, Default)]
pub struct Prepared {
    /// Model, textures and HDRI decoded for upload.
    pub decoded: Vec<DecodedAsset>,
    /// The previewed material (material and material graph previews).
    pub material: Option<Material>,
    /// The mesh a material graph previews on.
    pub shape: ember_runtime::core::material_graph::PreviewShape,
    /// The model's node structure (model previews).
    pub layout: Option<ModelLayout>,
    /// The model's primitive materials and slot keys with the extracted material of each
    /// of its glTF materials (`PreviewJob::materials` matched to the model as it is now), to
    /// fill the instance's slots as on a placed instance.
    pub slot_info: Option<(crate::core::ModelMaterials, Vec<Option<String>>)>,
    /// The sky, filtered by a worker ([`PreviewSkies`]); without it the renderer filters
    /// the sky itself when it draws.
    pub environment: Option<FilteredEnvironment>,
    /// A prefab's entities (prefab previews).
    pub world: Option<World>,
}

/// A plain copy of an expanded prefab in a world of its own (no instance links), as
/// placing it would draw it.
pub fn prefab_world(prefab: &ExpandedPrefab) -> Result<World, String> {
    let records: Vec<EntityRecord> = prefab
        .entities
        .iter()
        .map(|e| EntityRecord {
            prefab_instance: None,
            ..e.record.clone()
        })
        .collect();
    let mut world = World::new();
    let ids = world
        .instantiate_records(&records, OutsideRefs::Clear)
        .map_err(|e| format!("{}: {e}", prefab.path))?;
    // At the origin, as a fresh placement shows it (the root keeps the position it was
    // made at).
    if let Some(&root) = ids.first()
        && let Some(mut t) = world.get_mut::<Transform>(root)
    {
        t.translation = Vec3::ZERO;
    }
    Ok(world)
}

/// The files a prefab's picture depends on besides the prefab itself: the prefabs nested
/// in it, the models it draws and their material assets.
pub fn prefab_dependencies(prefab: &ExpandedPrefab) -> Vec<String> {
    let mut files: BTreeSet<String> = prefab.dependencies.clone();
    if let Ok(world) = prefab_world(prefab) {
        let used = scene_assets(&world);
        files.extend(used.models);
        files.extend(used.materials);
    }
    files.remove(&prefab.path);
    files.into_iter().collect()
}

/// Reads and decodes an HDRI for a preview, scaled down to [`PREVIEW_SKY_WIDTH`].
fn read_sky(assets: &dyn AssetSource, path: &str) -> Result<RgbaF32Image, String> {
    let size = assets.size(path).unwrap_or(0);
    if size > MAX_HDRI_BYTES {
        return Err(format!("{path} is too large to preview"));
    }
    let bytes = assets.read(path).map_err(|e| format!("{path}: {e}"))?;
    let image = ember_runtime::renderer::image_data::decode_hdr(&bytes)
        .map_err(|e| format!("{path}: {e}"))?;
    Ok(image.downscaled(PREVIEW_SKY_WIDTH).unwrap_or(image))
}

/// What a filtered sky was made from: the file and its state, and the radiance limit.
type SkyKey = (String, Option<SystemTime>, u32);

/// Filters the skies previews are lit with on the thread that owns it (the previews'
/// worker) and keeps the last [`MAX_PREVIEW_SKIES`], so browsing a folder of HDRIs, or
/// thumbnails lit by the scene's sky, never filters on the UI thread and never filters a
/// sky twice while it is in use.
pub struct PreviewSkies {
    ctx: GpuContext,
    /// Built on first use (compiling the pipelines takes a moment).
    filter: Option<EnvironmentFilter>,
    /// Least recently used first.
    cache: VecDeque<(SkyKey, FilteredEnvironment)>,
    /// Skies filtered so far (for tests and statistics).
    filtered: usize,
}

impl std::fmt::Debug for PreviewSkies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewSkies")
            .field("cached", &self.cache.len())
            .field("filtered", &self.filtered)
            .finish_non_exhaustive()
    }
}

impl PreviewSkies {
    /// Skies filtered on the device of `ctx`.
    pub fn new(ctx: GpuContext) -> Self {
        Self {
            ctx,
            filter: None,
            cache: VecDeque::new(),
            filtered: 0,
        }
    }

    /// How many skies were filtered (cache misses) so far.
    pub fn filtered(&self) -> usize {
        self.filtered
    }

    /// The filtered sky `job` is lit with (`None` when it has no HDRI), from the cache or
    /// filtered now; blocks until the GPU finished it.
    pub fn sky(
        &mut self,
        assets: &dyn AssetSource,
        job: &PreviewJob,
    ) -> Result<Option<FilteredEnvironment>, String> {
        let Some((path, options)) = job.sky() else {
            return Ok(None);
        };
        let key = (
            path.clone(),
            assets.modified(&path),
            options.max_radiance.to_bits(),
        );
        if let Some(i) = self.cache.iter().position(|(k, _)| *k == key) {
            let entry = self.cache.remove(i).ok_or("sky cache")?;
            let env = entry.1.clone();
            self.cache.push_back(entry);
            return Ok(Some(env));
        }
        let image = read_sky(assets, &path)?;
        let filter = self
            .filter
            .get_or_insert_with(|| EnvironmentFilter::new(&self.ctx));
        let env = filter
            .filter_and_wait(&self.ctx, &image, &options)
            .map_err(|e| format!("{path}: {e}"))?;
        self.filtered += 1;
        // An older state of the same sky is useless now.
        self.cache.retain(|(k, _)| k.0 != key.0 || k.2 != key.2);
        if self.cache.len() >= MAX_PREVIEW_SKIES {
            self.cache.pop_front();
        }
        self.cache.push_back((key, env.clone()));
        Ok(Some(env))
    }
}

/// [`prepare`] on a worker that owns [`PreviewSkies`]: the sky is filtered here as well
/// (on the calling thread; the decoding runs on the import pool), so the thread that draws
/// does no filtering. An HDRI preview whose sky is cached reads nothing at all. A sky that
/// fails to load is left to the renderer (which reports it when it draws), except for an
/// HDRI preview, whose sky is the picture.
pub fn prepare_with_skies(
    assets: &dyn AssetSource,
    job: &PreviewJob,
    skies: &mut PreviewSkies,
) -> Result<Prepared, String> {
    let environment = match skies.sky(assets, job) {
        Ok(env) => env,
        Err(e) if job.kind == PreviewKind::Hdri => return Err(e),
        Err(e) => {
            log::debug!("preview sky of {}: {e}", job.path);
            None
        }
    };
    if job.kind == PreviewKind::Hdri && environment.is_some() {
        return Ok(Prepared {
            environment,
            ..Prepared::default()
        });
    }
    let mut prepared = asset_import::on_import_pool(|| prepare(assets, job))?;
    prepared.environment = environment;
    Ok(prepared)
}

/// Reads a material asset (bounded) with its parents applied.
fn read_graph(
    assets: &dyn AssetSource,
    path: &str,
) -> Result<ember_runtime::core::material_graph::MaterialGraph, String> {
    use ember_runtime::core::material_graph::{MAX_GRAPH_BYTES, parse_graph};
    if assets
        .size(path)
        .is_some_and(|n| n > MAX_GRAPH_BYTES as u64)
    {
        return Err(format!("{path} is too large"));
    }
    let bytes = assets.read(path).map_err(|e| format!("{path}: {e}"))?;
    let text = String::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8 text"))?;
    parse_graph(&text).map_err(|e| format!("{path}: {e}"))
}

/// The material a graph preview shows: a neutral material whose shader is the graph, with
/// the graph's default textures and an alpha mode that lets its opacity show.
pub fn graph_preview_material(assets: &dyn AssetSource, path: &str) -> Result<Material, String> {
    let graph = read_graph(assets, path)?;
    let mut material = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        roughness: 0.5,
        shader: Some(path.to_string()),
        shader_textures: graph.default_textures(),
        ..Material::default()
    };
    let compiled = ember_runtime::material_shaders::graph_shader(assets, path);
    if let Ok(shader) = compiled {
        if shader.uses_opacity {
            material.alpha_mode = ember_runtime::core::AlphaMode::Blend;
        }
        if shader.moves_vertices {
            material.double_sided = true;
        }
    }
    Ok(material)
}

fn read_material(assets: &dyn AssetSource, path: &str) -> Result<Material, String> {
    // Instances preview with their parents applied.
    ember_runtime::core::material_instance::load_material(path, &mut |f| {
        assets.read(f).map_err(|e| e.to_string())
    })
    .map(|l| l.material)
    .map_err(|e| format!("{path}: {e}"))
}

/// Decodes textures for upload (or reads their stored compressed version; a preview never
/// compresses one itself); ones that fail are left to the renderer (which reports them when
/// it draws).
fn decode_textures(
    assets: &dyn AssetSource,
    textures: BTreeSet<(String, TextureUse)>,
) -> Vec<DecodedAsset> {
    textures
        .into_iter()
        .filter_map(|(path, usage)| {
            let (options, _) = asset_import::texture_options(assets, &path, usage);
            let pixels = texture_cache::load_texture_with(assets, &path, &options, false).ok()?;
            Some(DecodedAsset::Texture {
                path,
                usage,
                options,
                pixels,
            })
        })
        .collect()
}

/// The CPU work of a preview: reads and decodes everything the picture needs. Needs no
/// GPU and is safe to run on a worker thread.
pub fn prepare(assets: &dyn AssetSource, job: &PreviewJob) -> Result<Prepared, String> {
    if !(SIZE_RANGE.0..=SIZE_RANGE.1).contains(&job.size) {
        return Err(format!("preview size {} is out of range", job.size));
    }
    let mut out = Prepared::default();
    match job.kind {
        PreviewKind::Material => {
            if !assets.exists(&job.path) {
                return Err(format!("{} does not exist", job.path));
            }
            let material = match &job.draft {
                Some(draft) => draft.clone(),
                None => read_material(assets, &job.path)?,
            };
            let mut textures = BTreeSet::new();
            add_material_textures(&material, &mut textures);
            out.decoded = decode_textures(assets, textures);
            out.material = Some(material);
        }
        PreviewKind::MaterialGraph => {
            let material = graph_preview_material(assets, &job.path)?;
            out.shape = read_graph(assets, &job.path)?.preview;
            let mut textures = BTreeSet::new();
            add_material_textures(&material, &mut textures);
            textures.extend(ember_runtime::material_shaders::shader_texture_uses(
                assets, &material,
            ));
            out.decoded = decode_textures(assets, textures);
            out.material = Some(material);
        }
        PreviewKind::Hdri => {
            let image = read_sky(assets, &job.path)?;
            out.decoded.push(DecodedAsset::Environment {
                path: job.path.clone(),
                image: Box::new(image),
            });
        }
        PreviewKind::Model => {
            let parsed = asset_import::parse_model(assets, &job.path, ModelDetail::Full)?;
            let scene = parsed.scene;
            out.layout = Some(scene_layout(&scene));
            let keys = ember_runtime::core::material_slot_keys(
                &scene
                    .materials
                    .iter()
                    .map(|m| m.name.as_str())
                    .collect::<Vec<_>>(),
            );
            let extracted = crate::core::ModelImportSettings {
                materials: job.materials.clone(),
                material_names: job.material_names.clone(),
                ..Default::default()
            }
            .extracted_materials(&keys);
            let used: BTreeSet<String> = extracted.iter().flatten().cloned().collect();
            if !used.is_empty() {
                let info = crate::core::ModelMaterials {
                    names: Vec::new(),
                    materials: Vec::new(),
                    nodes: scene
                        .nodes
                        .iter()
                        .map(|n| {
                            n.mesh
                                .and_then(|m| scene.meshes.get(m))
                                .map(|prims| prims.iter().map(|p| p.material).collect())
                                .unwrap_or_default()
                        })
                        .collect(),
                    keys,
                };
                out.slot_info = Some((info, extracted));
            }
            out.decoded = decode_textures(assets, material_asset_textures(assets, &used));
            out.decoded.push(DecodedAsset::Model {
                path: job.path.clone(),
                scene: Box::new(scene),
                files: parsed.files,
            });
        }
        PreviewKind::Prefab => {
            let prefab = match &job.prefab {
                Some(Ok(p)) => p.clone(),
                Some(Err(e)) => return Err(e.clone()),
                None => return Err(format!("{} was not expanded", job.path)),
            };
            let world = prefab_world(&prefab)?;
            let used = scene_assets(&world);
            let mut textures = used.textures;
            // Materials extracted from the placed models replace theirs (the renderer
            // reads the import settings): their textures are decoded here too.
            let mut materials = used.materials.clone();
            for model in &used.models {
                let (settings, _) = asset_import::model_settings(assets, model);
                materials.extend(settings.materials.into_iter().flatten());
            }
            textures.extend(material_asset_textures(assets, &materials));
            out.decoded = decode_textures(assets, textures);
            for model in &used.models {
                // A model that cannot be read is left out of the picture (the renderer
                // reports it when the prefab is placed).
                match asset_import::parse_model(assets, model, ModelDetail::Full) {
                    Ok(parsed) => out.decoded.push(DecodedAsset::Model {
                        path: model.clone(),
                        scene: Box::new(parsed.scene),
                        files: parsed.files,
                    }),
                    Err(e) => log::debug!("preview of {}: {model}: {e}", job.path),
                }
            }
            out.world = Some(world);
        }
    }
    Ok(out)
}

/// Renders one preview: RGBA8 (sRGB), `job.size`² pixels, top row first. Does the CPU
/// work ([`prepare`]) in the calling thread.
pub fn render(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    assets: &dyn AssetSource,
    job: &PreviewJob,
) -> Result<Vec<u8>, String> {
    let prepared = prepare(assets, job)?;
    render_prepared(ctx, renderer, assets, job, prepared)
}

/// The GPU half of a preview: uploads what [`prepare`] decoded and draws the picture.
pub fn render_prepared(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    assets: &dyn AssetSource,
    job: &PreviewJob,
    prepared: Prepared,
) -> Result<Vec<u8>, String> {
    if !(SIZE_RANGE.0..=SIZE_RANGE.1).contains(&job.size) {
        return Err(format!("preview size {} is out of range", job.size));
    }
    // Files changed since the last preview are read again, then the fresh decodes go in.
    renderer.reload_changed_materials(assets);
    renderer.reload_changed_assets(assets);
    let mut queue = AssetUploadQueue::default();
    for asset in prepared.decoded {
        queue.push(asset);
    }
    renderer.upload_pending(ctx, assets, &mut queue, u64::MAX);
    let settings = stage_settings(job);
    if let Some(env) = &prepared.environment {
        renderer.set_filtered_environment(
            assets,
            &settings.environment,
            job.light().is_some(),
            env,
        );
    }
    let mut world = stage_world(job);
    let camera = match job.kind {
        PreviewKind::Material => {
            // Drawn inline (same values as the asset with nothing layered on it), so the
            // uploaded textures count as used by this world.
            let material = prepared
                .material
                .ok_or_else(|| format!("{} was not prepared", job.path))?;
            sphere(
                &mut world,
                MeshRenderer {
                    material,
                    ..MeshRenderer::default()
                },
            );
            world.update_global_transforms();
            CameraDesc::look_at(Vec3::new(0.0, 0.0, 1.55), Vec3::ZERO, 0.75, 0.05, 20.0)
        }
        PreviewKind::MaterialGraph => {
            use ember_runtime::core::material_graph::PreviewShape;
            let material = prepared
                .material
                .ok_or_else(|| format!("{} was not prepared", job.path))?;
            let id = world.spawn_named("Preview mesh");
            let (primitive, transform, eye) = match prepared.shape {
                PreviewShape::Sphere => (
                    Primitive::Sphere,
                    Transform::default(),
                    Vec3::new(0.0, 0.0, 1.55),
                ),
                PreviewShape::Cube => (
                    Primitive::Cube,
                    Transform {
                        scale: Vec3::splat(0.62),
                        ..Transform::default()
                    },
                    Vec3::new(0.85, 0.7, 1.15),
                ),
                PreviewShape::Plane => (
                    Primitive::Plane,
                    Transform {
                        // Facing the camera (+Z).
                        rotation: Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
                        scale: Vec3::splat(0.95),
                        ..Transform::default()
                    },
                    Vec3::new(0.0, 0.0, 1.45),
                ),
            };
            let _ = world.insert(id, transform);
            let _ = world.insert(
                id,
                MeshRenderer {
                    mesh: MeshSource::Primitive(primitive),
                    cast_shadows: false,
                    material,
                    ..MeshRenderer::default()
                },
            );
            world.update_global_transforms();
            CameraDesc::look_at(eye, Vec3::ZERO, 0.75, 0.05, 20.0)
        }
        PreviewKind::Hdri => {
            let mut mirror = MeshRenderer::default();
            mirror.material.base_color = Vec4::ONE;
            mirror.material.metallic = 1.0;
            mirror.material.roughness = 0.06;
            sphere(&mut world, mirror);
            world.update_global_transforms();
            CameraDesc::look_at(Vec3::new(0.0, 0.25, 2.2), Vec3::ZERO, 1.25, 0.05, 50.0)
        }
        PreviewKind::Model => {
            let layout = prepared
                .layout
                .ok_or_else(|| format!("{} was not prepared", job.path))?;
            let name = job.path.rsplit('/').next().unwrap_or(&job.path).to_string();
            let root = instantiate_model(&mut world, &layout, &job.path, &name);
            // Extracted materials, as on a placed instance.
            if let Some((info, extracted)) = &prepared.slot_info {
                let mut ids = world.entities();
                ids.sort();
                for id in ids {
                    let node = match world.get::<MeshRenderer>(id).map(|mr| mr.mesh.clone()) {
                        Some(MeshSource::Gltf { node, .. }) => node,
                        _ => continue,
                    };
                    let levels = crate::core::lod_level_nodes(&world, id, &job.path);
                    let (slots, keys) = info.slots_for(node, &levels, extracted);
                    if let Some(mut mr) = world.get_mut::<MeshRenderer>(id) {
                        mr.material_slots = slots;
                        mr.material_slot_names = keys;
                    }
                }
            }
            let _ = world.insert(
                root,
                Transform {
                    rotation: job.root_rotation,
                    ..Transform::default()
                },
            );
            world.update_global_transforms();
            let (center, radius) = model_bounds(ctx, renderer, assets, &world)
                .ok_or_else(|| format!("{} has no visible meshes", job.path))?;
            framing_camera(center, radius)
        }
        PreviewKind::Prefab => {
            let mut prefab = prepared
                .world
                .ok_or_else(|| format!("{} was not prepared", job.path))?;
            add_stage_light(&mut prefab, job);
            world = prefab;
            world.update_global_transforms();
            let (center, radius) = model_bounds(ctx, renderer, assets, &world)
                .ok_or_else(|| format!("{} draws nothing", job.path))?;
            framing_camera(center, radius)
        }
    };
    let pixels = renderer
        .render_to_rgba(
            ctx,
            &world,
            &settings,
            assets,
            camera,
            &[],
            &[],
            job.size,
            job.size,
        )
        .map_err(|e| e.to_string())?;
    for e in renderer.take_errors() {
        log::debug!("preview of {}: {e}", job.path);
    }
    Ok(pixels)
}

/// World-space bounding sphere (centre, radius) of every mesh in `world`.
fn model_bounds(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    assets: &dyn AssetSource,
    world: &World,
) -> Option<(Vec3, f32)> {
    let mut ids = world.entities();
    ids.sort();
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    let inactive = world.inactive_entities();
    for id in ids {
        if !world.get::<MeshRenderer>(id).is_some_and(|mr| mr.visible) || inactive.contains(&id) {
            continue;
        }
        let Some(b) = renderer.local_bounds(ctx, assets, world, id) else {
            continue;
        };
        let m = world.global_transform(id).matrix();
        for i in 0..8 {
            let corner = Vec3::new(
                if i & 1 == 0 { b.min.x } else { b.max.x },
                if i & 2 == 0 { b.min.y } else { b.max.y },
                if i & 4 == 0 { b.min.z } else { b.max.z },
            );
            let p = m.transform_point3(corner);
            min = min.min(p);
            max = max.max(p);
        }
    }
    if !(min.is_finite() && max.is_finite()) {
        return None;
    }
    let center = (min + max) * 0.5;
    let radius = ((max - min).length() * 0.5).max(1e-3);
    Some((center, radius))
}

/// A three-quarter view that fits a bounding sphere.
pub fn framing_camera(center: Vec3, radius: f32) -> CameraDesc {
    let fov: f32 = 0.7;
    let distance = radius / (fov * 0.5).sin() * 1.02;
    let dir = Vec3::new(0.8, 0.55, 1.0).normalize();
    let eye = center + dir * distance;
    let near = (distance - radius * 1.5).max(distance * 0.001).max(1e-4);
    let far = distance + radius * 4.0;
    CameraDesc::look_at(eye, center, fov, near, far)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::renderer::wgpu;

    fn editor_with_crate() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb");
        std::fs::create_dir_all(dir.path().join("models")).unwrap();
        std::fs::copy(src, dir.path().join("models/crate.glb")).unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    #[test]
    fn materials_models_prefabs_and_skies_have_previews() {
        assert_eq!(
            PreviewKind::of("a/b.material.ron"),
            Some(PreviewKind::Material)
        );
        assert_eq!(PreviewKind::of("m.GLB"), Some(PreviewKind::Model));
        assert_eq!(PreviewKind::of("m.gltf"), Some(PreviewKind::Model));
        assert_eq!(PreviewKind::of("sky.hdr"), Some(PreviewKind::Hdri));
        assert_eq!(
            PreviewKind::of("prefabs/Lamp.PREFAB.ron"),
            Some(PreviewKind::Prefab)
        );
        assert_eq!(PreviewKind::of("t.png"), None);
        assert_eq!(PreviewKind::of("main.scene.ron"), None);
        assert_eq!(PreviewKind::of("m.glb.import.ron"), None);
    }

    #[test]
    fn jobs_validate_the_asset() {
        let (_dir, mut core) = editor_with_crate();
        core.set_model_import_settings(
            "models/crate.glb",
            crate::core::ModelImportSettings {
                up_axis: crate::core::UpAxis::Z,
                ..Default::default()
            },
        )
        .unwrap();
        let job = PreviewJob::for_asset(&core, "models/crate.glb", 5000).unwrap();
        assert_eq!(job.size, SIZE_RANGE.1);
        assert_eq!(
            job.root_rotation,
            Quat::IDENTITY,
            "Z-up stands up in the model itself"
        );
        assert!(PreviewJob::for_asset(&core, "../x.glb", 64).is_err());
        assert!(PreviewJob::for_asset(&core, "a.png", 64).is_err());
    }

    #[test]
    fn framing_fits_the_bounds() {
        let cam = framing_camera(Vec3::new(1.0, 2.0, 3.0), 2.0);
        let d = cam.position.distance(Vec3::new(1.0, 2.0, 3.0));
        assert!(d > 2.0 / (0.35f32).sin() && d < 2.0 / (0.35f32).sin() * 1.1);
        assert!(cam.near > 0.0 && cam.near < d - 2.0 && cam.far > d + 2.0);
    }

    #[test]
    fn previews_render_on_the_gpu() {
        let Ok(gpu) = GpuContext::new_headless() else {
            log::warn!("no GPU adapter: skipping the preview render test");
            return;
        };
        let (_dir, mut core) = editor_with_crate();
        core.create_material(
            "red.material.ron",
            Some(serde_json::json!({"base_color": [1.0, 0.0, 0.0, 1.0], "roughness": 0.4})),
            false,
        )
        .unwrap();
        let mut renderer = SceneRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let job = PreviewJob::for_asset(&core, "red.material.ron", 64).unwrap();
        let pixels = render(&gpu, &mut renderer, core.assets.as_ref(), &job).unwrap();
        assert_eq!(pixels.len(), 64 * 64 * 4);
        let centre = &pixels[(32 * 64 + 32) * 4..][..4];
        assert!(
            centre[0] > 60 && centre[0] > centre[1] * 2 && centre[0] > centre[2] * 2,
            "a red sphere in the middle: {centre:?}"
        );
        let corner = &pixels[..4];
        assert!(corner[0] < 40, "dark background: {corner:?}");

        let job = PreviewJob::for_asset(&core, "models/crate.glb", 64).unwrap();
        let pixels = render(&gpu, &mut renderer, core.assets.as_ref(), &job).unwrap();
        let centre = &pixels[(32 * 64 + 32) * 4..][..4];
        assert!(
            centre[..3].iter().map(|c| u32::from(*c)).sum::<u32>() > 60,
            "the crate fills the middle: {centre:?}"
        );

        let missing = PreviewJob {
            path: "nope.glb".into(),
            ..job.clone()
        };
        assert!(render(&gpu, &mut renderer, core.assets.as_ref(), &missing).is_err());

        // The model shows its extracted materials (here: the red one on every primitive),
        // drawn from what a worker prepared.
        let red = PreviewJob {
            materials: vec![Some("red.material.ron".into())],
            ..job
        };
        let prepared = prepare(core.assets.as_ref(), &red).unwrap();
        assert!(prepared.slot_info.is_some());
        let pixels =
            render_prepared(&gpu, &mut renderer, core.assets.as_ref(), &red, prepared).unwrap();
        let centre = &pixels[(32 * 64 + 32) * 4..][..4];
        assert!(
            centre[0] > centre[1] * 2 && centre[0] > centre[2] * 2,
            "the crate is red: {centre:?}"
        );

        // A prefab: the model it places (red here), wherever it was made, framed in the
        // middle; its nested files are what the picture depends on.
        let placed = core
            .import_model(
                "models/crate.glb",
                None,
                Some(Transform {
                    translation: Vec3::new(40.0, 3.0, -7.0),
                    ..Transform::default()
                }),
            )
            .unwrap();
        let mut ids = core.world.entities();
        ids.sort();
        for id in ids {
            if let Some(mut mr) = core.world.get_mut::<MeshRenderer>(id) {
                mr.material_asset = Some("red.material.ron".into());
            }
        }
        core.create_prefab(placed, "prefabs/crate.prefab.ron")
            .unwrap();
        let job = PreviewJob::for_asset(&core, "prefabs/crate.prefab.ron", 64).unwrap();
        let expanded = job.prefab.clone().unwrap().unwrap();
        let deps = prefab_dependencies(&expanded);
        assert!(
            deps.contains(&"models/crate.glb".to_string())
                && deps.contains(&"red.material.ron".to_string()),
            "{deps:?}"
        );
        let prepared = prepare(core.assets.as_ref(), &job).unwrap();
        assert!(
            prepared.decoded.iter().any(
                |d| matches!(d, DecodedAsset::Model { path, .. } if path == "models/crate.glb")
            ),
            "the model is decoded off the UI thread"
        );
        let pixels =
            render_prepared(&gpu, &mut renderer, core.assets.as_ref(), &job, prepared).unwrap();
        let centre = &pixels[(32 * 64 + 32) * 4..][..4];
        assert!(
            centre[0] > 60 && centre[0] > centre[1] * 2 && centre[0] > centre[2] * 2,
            "the red crate fills the middle: {centre:?}"
        );
        // A prefab that draws nothing keeps its icon; a broken one says why.
        let empty = core.create_entity("Marker", None, None).unwrap();
        core.create_prefab(empty, "prefabs/marker.prefab.ron")
            .unwrap();
        let job = PreviewJob::for_asset(&core, "prefabs/marker.prefab.ron", 64).unwrap();
        let err = render(&gpu, &mut renderer, core.assets.as_ref(), &job).unwrap_err();
        assert!(err.contains("draws nothing"), "{err}");
        std::fs::write(core.project_dir.join("prefabs/broken.prefab.ron"), "(oops").unwrap();
        let job = PreviewJob::for_asset(&core, "prefabs/broken.prefab.ron", 64).unwrap();
        assert!(render(&gpu, &mut renderer, core.assets.as_ref(), &job).is_err());

        // An HDRI sky: decoded by `prepare`, filtered and drawn by `render_prepared`.
        let hdr = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr");
        std::fs::copy(hdr, core.project_dir.join("sky.hdr")).unwrap();
        let sky = PreviewJob::for_asset(&core, "sky.hdr", 32).unwrap();
        let prepared = prepare(core.assets.as_ref(), &sky).unwrap();
        assert!(matches!(
            prepared.decoded.as_slice(),
            [DecodedAsset::Environment { .. }]
        ));
        let mut sky_renderer =
            SceneRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
        let pixels = render_prepared(
            &gpu,
            &mut sky_renderer,
            core.assets.as_ref(),
            &sky,
            prepared,
        )
        .unwrap();
        let top = &pixels[(2 * 32 + 16) * 4..][..4];
        assert!(
            top[..3].iter().map(|c| u32::from(*c)).sum::<u32>() > 60,
            "a lit sky above the ball: {top:?}"
        );
    }
}
