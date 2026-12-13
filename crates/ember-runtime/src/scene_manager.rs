//! Runtime scene management: atomic scene switches, persistent entities,
//! additive scenes, asynchronous loading and asset hot reload.
//!
//! A scene switch used to clear the running world first and then try to
//! load the new scene, so a typo in a level file left the player in an empty
//! world, and scripts never got `on_destroy`. Now every switch is two-phase:
//!
//! 1. **Prepare** (fallible, no side effects): read and parse the file,
//!    build its world, expand linked prefab instances. Asynchronous loads do
//!    this on a worker thread and also decode the scene's textures, glTF
//!    models and sound clips there.
//! 2. **Apply** (infallible): run `on_destroy` once for every script that is
//!    going away, then carry over [`Persistent`] entities (as `on_destroy`
//!    left them) with their ids, script instances and sounds, stop the
//!    other sounds, swap the world and start it.
//!
//! If phase 1 fails the previous scene keeps running and the error is
//! logged. When persistent entities exist, every entity of the incoming
//! scene gets a fresh id above all ids used so far (internal references are
//! remapped): a persistent script still holding the id of an entity of the
//! old scene then sees it as destroyed instead of silently pointing at an
//! unrelated entity of the new scene.
//!
//! GPU uploads of an asynchronous load are budgeted: decoded assets wait in
//! an [`AssetUploadQueue`] that a host with a renderer drains a few
//! megabytes per frame (`SceneRenderer::upload_pending`); the switch happens
//! once the queue is empty. Hosts without one never attach to the queue, and
//! the switch happens as soon as the worker finishes.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::SystemTime;

use ember_audio::DecodedClip;
use ember_core::assets::{AssetSource, normalize_path};
use ember_core::import_settings::TextureUse;
use ember_core::prefab::PrefabCache;
use ember_core::scene::{SceneFile, SceneSettings};
use ember_core::{
    AudioSource, EntityId, GlobalTransform, Lod, Material, MeshRenderer, MeshSource, OutsideRefs,
    ParticleEmitter, Persistent, Transform, World, world::Uid,
};
use ember_renderer::TextureOptions;
use ember_renderer::gltf_import::GltfScene;
use ember_renderer::image_data::RgbaF32Image;

use crate::state::GameState;
use crate::texture_cache::TexturePixels;

/// Most additive scenes loaded at the same time.
pub const MAX_ADDITIVE_SCENES: usize = 256;

/// Default GPU upload budget per frame for asynchronous loads, in bytes.
pub const DEFAULT_UPLOAD_BUDGET: u64 = 16 << 20;

/// A decoded asset waiting for its GPU upload.
#[derive(Debug)]
pub enum DecodedAsset {
    /// A texture, decoded (or read compressed) for the way it is sampled.
    Texture {
        /// Asset path.
        path: String,
        /// How it is sampled; with the path, the cache key of the texture.
        usage: TextureUse,
        /// Upload options from the texture's import settings (the color space the texture
        /// is actually sampled in may differ from what `usage` suggests).
        options: TextureOptions,
        /// Pixels fitted to the import settings' size, or the compressed texture.
        pixels: TexturePixels,
    },
    /// A parsed glTF model.
    Model {
        /// Asset path.
        path: String,
        /// The parsed document (processed meshes and decoded textures).
        scene: Box<GltfScene>,
        /// Files the model was built from (watched for hot reload).
        files: Vec<String>,
    },
    /// The scene's environment HDRI, decoded (the renderer still filters it
    /// for image-based lighting when the scene becomes visible, but the
    /// expensive file decode happens on the loader thread).
    Environment {
        /// Asset path.
        path: String,
        /// Linear RGBA32F equirectangular image.
        image: Box<RgbaF32Image>,
    },
}

impl DecodedAsset {
    /// Approximate upload size in bytes (used for budgeting and progress).
    pub fn size_bytes(&self) -> u64 {
        match self {
            DecodedAsset::Texture { pixels, .. } => pixels.byte_size(),
            DecodedAsset::Environment { image, .. } => image.pixels.len() as u64 * 4,
            DecodedAsset::Model { scene, .. } => {
                let textures: usize = scene
                    .textures
                    .iter()
                    .map(|t| {
                        t.compressed
                            .as_ref()
                            .map_or(t.image.pixels.len(), |c| c.byte_size())
                    })
                    .sum();
                let meshes: usize = scene
                    .meshes
                    .iter()
                    .flatten()
                    .map(|p| p.mesh.vertices.len() * 48 + p.mesh.indices.len() * 4)
                    .sum();
                (textures + meshes) as u64
            }
        }
    }

    /// Asset path.
    pub fn path(&self) -> &str {
        match self {
            DecodedAsset::Texture { path, .. }
            | DecodedAsset::Model { path, .. }
            | DecodedAsset::Environment { path, .. } => path,
        }
    }
}

/// Decoded assets of an asynchronous scene load waiting to be uploaded to
/// the GPU by the host's renderer.
#[derive(Debug, Default)]
pub struct AssetUploadQueue {
    pending: VecDeque<DecodedAsset>,
    consumer: bool,
    total: u64,
    done: u64,
}

impl AssetUploadQueue {
    /// Declares that a renderer drains this queue every frame. Without a
    /// consumer, decoded assets are dropped and the renderer loads them
    /// lazily as before.
    pub fn attach_consumer(&mut self) {
        self.consumer = true;
    }

    /// Has a renderer attached?
    pub fn has_consumer(&self) -> bool {
        self.consumer
    }

    /// Queues a decoded asset (asynchronous loads queue theirs
    /// automatically; tools can preload more).
    pub fn push(&mut self, asset: DecodedAsset) {
        self.total += asset.size_bytes();
        self.pending.push_back(asset);
    }

    /// Takes the next asset to upload.
    pub fn pop(&mut self) -> Option<DecodedAsset> {
        let a = self.pending.pop_front()?;
        self.done += a.size_bytes();
        Some(a)
    }

    /// Nothing left to upload?
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Number of assets waiting.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Fraction of the queued bytes uploaded so far (1 when empty).
    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            1.0
        } else {
            (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32
        }
    }

    fn fill(&mut self, assets: Vec<DecodedAsset>) {
        self.pending.clear();
        self.total = assets.iter().map(DecodedAsset::size_bytes).sum();
        self.done = 0;
        self.pending.extend(assets);
    }

    fn clear(&mut self) {
        self.pending.clear();
        self.total = 0;
        self.done = 0;
    }
}

/// A scene ready to replace the running one.
#[derive(Debug)]
pub struct PreparedScene {
    /// Scene asset path (empty for scenes built in memory).
    pub path: String,
    /// Display name.
    pub name: String,
    /// Scene settings.
    pub settings: SceneSettings,
    /// The world with prefab instances expanded.
    pub world: World,
    /// Problems found while loading (unknown fields, broken prefabs).
    pub warnings: Vec<String>,
    /// Decoded textures and models (asynchronous loads only).
    pub decoded: Vec<DecodedAsset>,
    /// Decoded sound clips (asynchronous loads only).
    pub clips: Vec<(String, DecodedClip)>,
}

/// Builds the world of a scene document, expanding linked prefab instances
/// with `prefabs`. Fails only if the document itself is invalid; broken
/// prefab instances are reported as warnings and left unexpanded.
pub fn build_scene(
    scene: &SceneFile,
    path: &str,
    prefabs: &mut PrefabCache,
) -> Result<PreparedScene, String> {
    let mut world = scene.to_world().map_err(|e| scene_error(path, e))?;
    let mut warnings = Vec::new();
    for (root, e) in prefabs.materialize_instances(&mut world) {
        warnings.push(format!("prefab instance {root}: {e}"));
    }
    warnings.extend(prefabs.take_warnings());
    Ok(PreparedScene {
        path: path.to_string(),
        name: scene.name.clone(),
        settings: scene.settings.clone(),
        world,
        warnings,
        decoded: Vec::new(),
        clips: Vec::new(),
    })
}

fn scene_error(path: &str, e: impl std::fmt::Display) -> String {
    if path.is_empty() {
        e.to_string()
    } else {
        format!("{path}: {e}")
    }
}

/// Reads, parses and builds the scene at `path` (phase 1 of a switch).
/// With `decode: Some(stream_min_seconds)`, the scene's textures, models
/// and sounds are decoded too (worker threads); sounds at least that long
/// are only validated, to be streamed (see `AudioConfig::stream_min_seconds`).
/// `progress` receives values in `0..=1`.
pub fn prepare_scene(
    assets: &Arc<dyn AssetSource>,
    path: &str,
    decode: Option<f64>,
    progress: &dyn Fn(f32),
) -> Result<PreparedScene, String> {
    prepare_scene_cancellable(assets, path, decode, progress, &|| false)
}

/// [`prepare_scene`] that gives up (with an error) as soon as `cancelled`
/// returns `true`, checked between steps and between decoded assets, so a
/// cancelled asynchronous load stops its worker promptly.
pub fn prepare_scene_cancellable(
    assets: &Arc<dyn AssetSource>,
    path: &str,
    decode: Option<f64>,
    progress: &dyn Fn(f32),
    cancelled: &dyn Fn() -> bool,
) -> Result<PreparedScene, String> {
    let path = normalize_path(path).map_err(|e| e.to_string())?;
    let stop = || -> Result<(), String> {
        if cancelled() {
            Err(format!("{path}: loading was cancelled"))
        } else {
            Ok(())
        }
    };
    let text = ember_core::scene::read_scene_text(assets.as_ref(), &path)
        .map_err(|e| scene_error(&path, e))?;
    progress(0.1);
    stop()?;
    let (scene, mut warnings) =
        SceneFile::from_ron_with_warnings(&text).map_err(|e| scene_error(&path, e))?;
    progress(0.2);
    stop()?;
    let mut prefabs = PrefabCache::new(assets.clone());
    let mut prepared = build_scene(&scene, &path, &mut prefabs)?;
    warnings.append(&mut prepared.warnings);
    prepared.warnings = warnings
        .into_iter()
        .map(|w| format!("{path}: {w}"))
        .collect();
    progress(0.35);
    stop()?;
    if let Some(stream_min_seconds) = decode {
        let (decoded, clips, errors) = decode_assets(
            assets.as_ref(),
            &prepared,
            stream_min_seconds,
            &|f| progress(0.35 + 0.65 * f),
            cancelled,
        );
        stop()?;
        prepared.decoded = decoded;
        prepared.clips = clips;
        prepared.warnings.extend(errors);
    }
    progress(1.0);
    Ok(prepared)
}

/// The assets a world references, deduplicated and sorted: textures with
/// their color space, models and sound clips.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SceneAssets {
    /// `(path, use)` of every texture a drawn material, particle emitter or decal samples.
    pub textures: BTreeSet<(String, TextureUse)>,
    /// glTF/GLB models.
    pub models: BTreeSet<String>,
    /// Audio clips.
    pub clips: BTreeSet<String>,
    /// Material asset files drawn meshes use (`material_asset` and glTF
    /// material slots). Their textures are found by reading them
    /// ([`material_asset_textures`]).
    pub materials: BTreeSet<String>,
    /// Textures drawn inline materials assign to their custom shaders (any use: which
    /// one a shader declares is found by reading it, see [`shader_texture_assets`]).
    pub shader_textures: BTreeSet<String>,
}

/// Adds the textures a material samples, with their use, to `out`.
pub fn add_material_textures(m: &Material, out: &mut BTreeSet<(String, TextureUse)>) {
    for (p, usage) in [
        (&m.base_color_texture, TextureUse::Color),
        (&m.metallic_roughness_texture, TextureUse::Data),
        (&m.normal_texture, TextureUse::Normal),
        (&m.occlusion_texture, TextureUse::Data),
        (&m.emissive_texture, TextureUse::Color),
    ] {
        if let Some(p) = p.as_deref().filter(|p| !p.is_empty()) {
            out.insert((p.to_string(), usage));
        }
    }
}

/// The textures of material asset files (bounded reads; files that do not load
/// are skipped here, the renderer reports them when it draws).
pub fn material_asset_textures(
    assets: &dyn AssetSource,
    materials: &BTreeSet<String>,
) -> BTreeSet<(String, TextureUse)> {
    let mut out = BTreeSet::new();
    for path in materials {
        // With its parents applied: an instance uses the textures it inherits.
        if let Ok(loaded) = ember_core::material_instance::load_material(path, &mut |f| {
            assets.read(f).map_err(|e| e.to_string())
        }) {
            let m = loaded.material;
            add_material_textures(&m, &mut out);
            out.extend(crate::material_shaders::shader_texture_uses(assets, &m));
        }
    }
    out
}

/// The textures the drawn inline materials of `world` assign to their custom shaders,
/// with the use each shader declares (shaders are read from `assets`).
pub fn shader_texture_assets(
    assets: &dyn AssetSource,
    world: &World,
) -> BTreeSet<(String, TextureUse)> {
    let mut out = BTreeSet::new();
    for (_, mr) in world.ecs().query::<(&Uid, &MeshRenderer)>().iter() {
        let used = match &mr.mesh {
            MeshSource::Primitive(_) | MeshSource::Editable(_) | MeshSource::Generated(_) => true,
            MeshSource::Gltf { .. } => mr.material.override_asset,
        };
        if used {
            out.extend(crate::material_shaders::shader_texture_uses(
                assets,
                &mr.material,
            ));
        }
    }
    out
}

/// Collects the assets `world` uses (mirrors what the renderer and the
/// audio system load).
pub fn scene_assets(world: &World) -> SceneAssets {
    let mut out = SceneAssets::default();
    for (_, mr) in world.ecs().query::<(&Uid, &MeshRenderer)>().iter() {
        let material_used = match &mr.mesh {
            MeshSource::Primitive(_) | MeshSource::Editable(_) | MeshSource::Generated(_) => true,
            MeshSource::Gltf { path, .. } => {
                out.models.insert(path.clone());
                mr.material.override_asset
            }
        };
        if material_used {
            add_material_textures(&mr.material, &mut out.textures);
            out.shader_textures
                .extend(mr.material.shader_textures.values().cloned());
        }
        let assets = mr
            .material_asset
            .iter()
            .chain(mr.material_slots.iter().flatten());
        for p in assets.filter(|p| !p.is_empty()) {
            out.materials.insert(p.clone());
        }
    }
    for (_, a) in world.ecs().query::<(&Uid, &AudioSource)>().iter() {
        if !a.path.is_empty() {
            out.clips.insert(a.path.clone());
        }
    }
    // Coarser LOD meshes and particle textures are drawn too.
    for (_, lod) in world.ecs().query::<(&Uid, &Lod)>().iter() {
        for level in lod.levels.iter().take(lod.level_count()) {
            if let MeshSource::Gltf { path, .. } = &level.mesh {
                out.models.insert(path.clone());
            }
        }
    }
    for (_, e) in world.ecs().query::<(&Uid, &ParticleEmitter)>().iter() {
        // Built-in textures are generated by the renderer, not loaded.
        if let Some(t) = &e.texture
            && ember_core::particles::BuiltinParticleTexture::from_path(t).is_none()
        {
            out.textures.insert((t.clone(), TextureUse::Color));
        }
    }
    for (_, d) in world.ecs().query::<(&Uid, &ember_core::Decal)>().iter() {
        let d = d.sanitized();
        for (t, usage) in [
            (d.texture, TextureUse::Color),
            (d.normal_texture, TextureUse::Normal),
            (d.surface_texture, TextureUse::Data),
            (d.emission_texture, TextureUse::Color),
        ] {
            if let Some(t) = t {
                out.textures.insert((t, usage));
            }
        }
        // A decal's material asset: its textures are read like a mesh's.
        if let Some(m) = d.material {
            out.materials.insert(m);
        }
    }
    out
}

type Decoded = (Vec<DecodedAsset>, Vec<(String, DecodedClip)>, Vec<String>);

fn decode_assets(
    assets: &dyn AssetSource,
    scene: &PreparedScene,
    stream_min_seconds: f64,
    progress: &dyn Fn(f32),
    cancelled: &dyn Fn() -> bool,
) -> Decoded {
    let mut used = scene_assets(&scene.world);
    // Textures of material assets and custom shaders are decoded ahead too, like inline
    // ones.
    used.textures
        .extend(material_asset_textures(assets, &used.materials));
    used.textures
        .extend(shader_texture_assets(assets, &scene.world));
    let hdri = scene.settings.environment.hdri.clone();
    let total = (used.textures.len() + used.models.len() + used.clips.len() + 1) as f32;
    let mut step = 0.0;
    let mut tick = || {
        step += 1.0;
        progress(step / total);
        cancelled()
    };
    let mut decoded = Vec::new();
    let mut clips = Vec::new();
    let mut errors = Vec::new();
    if let Some(path) = hdri {
        match assets
            .read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| ember_renderer::image_data::decode_hdr(&b).map_err(|e| e.to_string()))
        {
            Ok(image) => decoded.push(DecodedAsset::Environment {
                path,
                image: Box::new(image),
            }),
            Err(e) => errors.push(format!("{path}: {e}")),
        }
    }
    if tick() {
        return (decoded, clips, errors);
    }
    for (path, usage) in used.textures {
        let (options, problem) = crate::asset_import::texture_options(assets, &path, usage);
        errors.extend(problem);
        match crate::texture_cache::load_texture(assets, &path, &options) {
            Ok(pixels) => decoded.push(DecodedAsset::Texture {
                path,
                usage,
                options,
                pixels,
            }),
            Err(e) => errors.push(format!("{path}: {e}")),
        }
        if tick() {
            return (decoded, clips, errors);
        }
    }
    for path in used.models {
        match crate::asset_import::parse_model(
            assets,
            &path,
            crate::asset_import::ModelDetail::Full,
        ) {
            Ok(parsed) => {
                errors.extend(parsed.warnings);
                decoded.push(DecodedAsset::Model {
                    path,
                    scene: Box::new(parsed.scene),
                    files: parsed.files,
                });
            }
            Err(e) => errors.push(e),
        }
        if tick() {
            return (decoded, clips, errors);
        }
    }
    for path in used.clips {
        match assets.read(&path).map_err(|e| e.to_string()).and_then(|b| {
            ember_audio::decode_clip(&path, b, stream_min_seconds).map_err(|e| e.to_string())
        }) {
            Ok(clip) => clips.push((path, clip)),
            Err(e) => errors.push(format!("{path}: {e}")),
        }
        if tick() {
            return (decoded, clips, errors);
        }
    }
    (decoded, clips, errors)
}

/// Entities carrying [`Persistent`] and all their descendants, ascending.
pub fn persistent_entities(world: &World) -> BTreeSet<EntityId> {
    let mut out = BTreeSet::new();
    let marked: Vec<EntityId> = world
        .ecs()
        .query::<(&Uid, &Persistent)>()
        .iter()
        .map(|(u, _)| u.0)
        .collect();
    for id in marked {
        out.insert(id);
        out.extend(world.descendants(id));
    }
    out
}

/// Rebuilds `world` with every entity renumbered from `first` upwards in
/// ascending order, remapping every reference. References to entities not
/// in the world are cleared.
pub(crate) fn renumber(world: &World, first: u64) -> Result<World, String> {
    let ids = world.entities();
    if first
        .checked_add(ids.len() as u64)
        .is_none_or(|end| end > EntityId::MAX.0 + 1)
    {
        return Err("entity ids exhausted".into());
    }
    let map: HashMap<EntityId, EntityId> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (*id, EntityId(first + i as u64)))
        .collect();
    let mut out = World::new();
    let mut records = Vec::with_capacity(ids.len());
    for id in &ids {
        let mut r = world.record(*id).map_err(|e| e.to_string())?;
        r.id = map[id];
        r.remap_entity_refs(&mut |e| map.get(&e).copied());
        records.push(r);
    }
    for r in &records {
        out.spawn_with_id(r.id).map_err(|e| e.to_string())?;
    }
    for r in &records {
        out.apply_record(r.id, r).map_err(|e| e.to_string())?;
    }
    out.reserve_ids_through(EntityId(first.saturating_sub(1)));
    out.update_global_transforms();
    Ok(out)
}

/// Copies the persistent entities of `from` into `into` with their ids
/// (`into` must not use those ids). A persistent entity whose parent stays
/// behind becomes a root at its current world pose. References to entities
/// that do not survive are cleared.
pub(crate) fn carry_over(
    from: &World,
    into: &mut World,
    persistent: &BTreeSet<EntityId>,
) -> Result<(), String> {
    let mut records = Vec::with_capacity(persistent.len());
    for &id in persistent {
        let mut r = from.record(id).map_err(|e| e.to_string())?;
        let parent_survives = r.parent.is_some_and(|p| persistent.contains(&p.0));
        if r.parent.is_some() && !parent_survives {
            r.parent = None;
            let g: GlobalTransform = from.compute_global_transform(id);
            r.transform = Some(Transform::from_affine(&g.0));
        }
        r.remap_entity_refs(&mut |e| persistent.contains(&e).then_some(e));
        records.push(r);
    }
    for r in &records {
        into.spawn_with_id(r.id).map_err(|e| e.to_string())?;
    }
    for r in &records {
        into.apply_record(r.id, r).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// An additive scene loaded into the running world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdditiveScene {
    /// Scene asset path.
    pub path: String,
    /// The roots of the scene's entities in the running world.
    pub roots: Vec<EntityId>,
}

/// A running asynchronous scene load.
#[derive(Debug)]
pub(crate) struct SceneJob {
    pub(crate) path: String,
    progress: Arc<AtomicU32>,
    rx: mpsc::Receiver<Result<PreparedScene, String>>,
    pub(crate) ready: Option<PreparedScene>,
    /// The worker's result, received by [`SceneJob::wait`] but not yet
    /// processed by the poll.
    received: Option<Result<PreparedScene, String>>,
    reported: f32,
    /// Set when the job is dropped (cancelled or replaced): the worker
    /// stops at its next checkpoint instead of decoding the whole scene.
    cancelled: Arc<AtomicBool>,
}

impl Drop for SceneJob {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl SceneJob {
    fn start(
        assets: Arc<dyn AssetSource>,
        path: String,
        stream_min_seconds: f64,
    ) -> Result<Self, String> {
        let progress = Arc::new(AtomicU32::new(0f32.to_bits()));
        let (tx, rx) = mpsc::channel();
        let p = progress.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let job_path = path.clone();
        std::thread::Builder::new()
            .name(format!("scene-load {path}"))
            .spawn(move || {
                let report = |f: f32| {
                    // Non-negative floats order like their bit patterns, so
                    // `fetch_max` keeps the progress monotonic.
                    let f = if f.is_finite() {
                        f.clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    p.fetch_max(f.to_bits(), Ordering::Relaxed);
                };
                // Decoding and model processing run on the import pool, so a game's
                // frames (physics, draw lists on rayon's global pool) do not wait for them.
                let result = crate::asset_import::on_import_pool(|| {
                    prepare_scene_cancellable(
                        &assets,
                        &job_path,
                        Some(stream_min_seconds),
                        &report,
                        &|| stop.load(Ordering::Relaxed),
                    )
                });
                // The receiver is gone if the load was cancelled.
                let _ = tx.send(result);
            })
            .map_err(|e| format!("cannot start the loader thread: {e}"))?;
        Ok(Self {
            path,
            progress,
            rx,
            ready: None,
            received: None,
            reported: 0.0,
            cancelled,
        })
    }

    /// Blocks until the worker finished (the result is kept for the next
    /// poll).
    pub(crate) fn wait(&mut self) {
        if self.ready.is_some() || self.received.is_some() {
            return;
        }
        self.received = Some(
            self.rx
                .recv()
                .unwrap_or_else(|_| Err(format!("{}: the loader thread stopped", self.path))),
        );
    }

    /// Takes the worker's result if it is available.
    fn try_take(&mut self) -> Option<Result<PreparedScene, String>> {
        if let Some(r) = self.received.take() {
            return Some(r);
        }
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err(format!("{}: the loader thread stopped", self.path)))
            }
        }
    }
}

/// Scene bookkeeping owned by [`GameState`].
#[derive(Debug, Default)]
pub struct SceneState {
    /// Path of the running main scene (empty if built in memory).
    pub(crate) current: String,
    pub(crate) additive: BTreeMap<u32, AdditiveScene>,
    next_handle: u32,
    pub(crate) job: Option<SceneJob>,
    /// In-memory contents used instead of the file when the game loads one
    /// of these scenes (see `Simulation::set_scene_override`), by path.
    pub(crate) overrides: BTreeMap<String, SceneFile>,
}

impl SceneState {
    /// Additive scenes currently loaded, by handle.
    pub fn additive(&self) -> &BTreeMap<u32, AdditiveScene> {
        &self.additive
    }

    /// Path of the running main scene.
    pub fn current(&self) -> &str {
        &self.current
    }

    /// Path of the scene being loaded asynchronously.
    pub fn loading(&self) -> Option<&str> {
        self.job.as_ref().map(|j| j.path.as_str())
    }

    /// The in-memory contents that replace the scene file at `path`, if any.
    pub(crate) fn override_for(&self, path: &str) -> Option<&SceneFile> {
        let path = normalize_path(path).ok()?;
        self.overrides.get(&path)
    }
}

/// Modification times of loaded assets, to notice changed files.
#[derive(Debug, Default)]
pub struct AssetWatch {
    files: BTreeMap<String, Option<SystemTime>>,
}

impl AssetWatch {
    /// Starts watching `path` (no-op if already watched).
    pub fn watch(&mut self, assets: &dyn AssetSource, path: &str) {
        if !self.files.contains_key(path) {
            self.files.insert(path.to_string(), assets.modified(path));
        }
    }

    /// Stops watching `path`.
    pub fn forget(&mut self, path: &str) {
        self.files.remove(path);
    }

    /// Watched paths whose modification time changed since the last call
    /// (sorted); their new times are remembered.
    pub fn changed(&mut self, assets: &dyn AssetSource) -> Vec<String> {
        let mut out = Vec::new();
        for (path, known) in self.files.iter_mut() {
            let now = assets.modified(path);
            if now != *known {
                *known = now;
                out.push(path.clone());
            }
        }
        out
    }
}

impl GameState {
    /// Path of the running main scene (empty for scenes built in memory).
    pub fn scene_path(&self) -> &str {
        &self.scenes.current
    }

    /// Scene bookkeeping (additive scenes, asynchronous load).
    pub fn scenes(&self) -> &SceneState {
        &self.scenes
    }

    /// Loads the scene at `path` into the running world next to what is
    /// already there (its settings are ignored). Entities get fresh ids;
    /// references inside the scene are remapped. Returns a handle for
    /// [`GameState::unload_scene`].
    pub fn load_additive(&mut self, path: &str) -> Result<u32, String> {
        if self.scenes.additive.len() >= MAX_ADDITIVE_SCENES {
            return Err(format!(
                "too many additive scenes (at most {MAX_ADDITIVE_SCENES})"
            ));
        }
        let path = normalize_path(path).map_err(|e| e.to_string())?;
        let text = ember_core::scene::read_scene_text(self.assets.as_ref(), &path)
            .map_err(|e| scene_error(&path, e))?;
        let (scene, mut warnings) =
            SceneFile::from_ron_with_warnings(&text).map_err(|e| scene_error(&path, e))?;
        // The scene is expanded in its own id space first (exactly as when
        // it is the main scene), then copied with fresh ids: every member
        // of every instance is part of the copy, so instance entity maps,
        // children added under members, references into instances and
        // entity references inside overrides are all remapped together.
        let mut prepared = build_scene(&scene, &path, &mut self.prefabs)?;
        warnings.append(&mut prepared.warnings);
        for w in warnings {
            self.log.warn("engine", format!("{path}: {w}"));
        }
        let source = prepared.world;
        let records: Vec<_> = source
            .entities()
            .into_iter()
            .filter_map(|id| source.record(id).ok())
            .collect();
        let ids = self
            .world
            .instantiate_records(&records, OutsideRefs::Clear)
            .map_err(|e| scene_error(&path, e))?;
        let set: BTreeSet<EntityId> = ids.iter().copied().collect();
        let roots: Vec<EntityId> = ids
            .iter()
            .copied()
            .filter(|id| self.world.parent(*id).is_none_or(|p| !set.contains(&p)))
            .collect();
        self.world.update_global_transforms();
        self.scenes.next_handle = self.scenes.next_handle.wrapping_add(1).max(1);
        while self.scenes.additive.contains_key(&self.scenes.next_handle) {
            self.scenes.next_handle = self.scenes.next_handle.wrapping_add(1).max(1);
        }
        let handle = self.scenes.next_handle;
        self.scenes
            .additive
            .insert(handle, AdditiveScene { path, roots });
        Ok(handle)
    }

    /// Unloads an additive scene: its entities still alive are destroyed at
    /// the end of the frame (`on_destroy` runs).
    pub fn unload_scene(&mut self, handle: u32) -> Result<(), String> {
        let scene = self
            .scenes
            .additive
            .remove(&handle)
            .ok_or_else(|| format!("no additive scene with handle {handle}"))?;
        for r in scene.roots {
            self.destroy(r);
        }
        Ok(())
    }

    /// Starts loading the scene at `path` on a worker thread; the running
    /// scene is replaced when it is ready (see the module docs). A load
    /// already in flight for another scene is cancelled and replaced (the
    /// latest request wins); requesting the scene that is already loading
    /// keeps that load.
    pub fn load_scene_async(&mut self, path: &str) -> Result<(), String> {
        let path = normalize_path(path).map_err(|e| e.to_string())?;
        if self.scenes.overrides.contains_key(&path) {
            // Already in memory: nothing to read or decode, switch at the
            // end of the frame like `scene.load`.
            self.cancel_scene_load();
            self.requested_scene = Some(path);
            return Ok(());
        }
        if self.scenes.job.as_ref().is_some_and(|j| j.path == path) {
            return Ok(());
        }
        if !self.assets.exists(&path) {
            return Err(format!("scene `{path}` does not exist"));
        }
        let job = SceneJob::start(self.assets.clone(), path, self.audio.stream_min_seconds())?;
        self.cancel_scene_load();
        self.scenes.job = Some(job);
        Ok(())
    }

    /// Cancels the asynchronous scene load in flight, if any: the running
    /// scene stays, the worker stops at its next checkpoint and its result
    /// is discarded. Returns `true` if a load was cancelled.
    pub fn cancel_scene_load_request(&mut self) -> bool {
        let had = self.scenes.job.is_some();
        self.cancel_scene_load();
        had
    }

    /// Is an asynchronous scene load in flight?
    pub fn is_loading_scene(&self) -> bool {
        self.scenes.job.is_some()
    }

    /// Progress of the asynchronous scene load in `0..=1` (never
    /// decreases; 1 when no load is in flight). Decoding takes the first
    /// 90 % and GPU uploads the rest when a renderer drains the upload
    /// queue.
    pub fn scene_load_progress(&mut self) -> f32 {
        let consumer = self.asset_uploads.has_consumer();
        let upload = self.asset_uploads.progress();
        let Some(job) = &mut self.scenes.job else {
            return 1.0;
        };
        let cpu = f32::from_bits(job.progress.load(Ordering::Relaxed));
        let p = match (&job.ready, consumer) {
            (None, true) => cpu * 0.9,
            (None, false) => cpu,
            (Some(_), true) => 0.9 + 0.1 * upload,
            (Some(_), false) => 1.0,
        };
        // While the switch is still pending, never report completion.
        let p = p.min(0.999);
        job.reported = job.reported.max(p);
        job.reported
    }

    /// Cancels the asynchronous load (the worker's result is discarded).
    pub(crate) fn cancel_scene_load(&mut self) {
        self.scenes.job = None;
        self.asset_uploads.clear();
    }

    /// Advances the asynchronous load: collects the worker's result and
    /// queues its decoded assets. Returns the prepared scene once it may
    /// replace the running one.
    pub(crate) fn poll_scene_job(&mut self) -> Option<Result<PreparedScene, String>> {
        let job = self.scenes.job.as_mut()?;
        if job.ready.is_none() {
            match job.try_take()? {
                Ok(mut prepared) => {
                    let decoded = std::mem::take(&mut prepared.decoded);
                    if self.asset_uploads.has_consumer() {
                        self.asset_uploads.fill(decoded);
                    }
                    job.ready = Some(prepared);
                }
                Err(e) => {
                    self.scenes.job = None;
                    return Some(Err(e));
                }
            }
        }
        if self.asset_uploads.has_consumer() && !self.asset_uploads.is_empty() {
            return None;
        }
        let mut job = self.scenes.job.take()?;
        job.ready.take().map(Ok)
    }

    /// Blocks until the worker of the asynchronous load finished (the
    /// switch still happens at the end of the next frame).
    pub fn wait_for_scene_load(&mut self) {
        if let Some(job) = &mut self.scenes.job {
            job.wait();
        }
    }

    /// Records that `path` was loaded so that changes to it are noticed by
    /// hot reload.
    pub(crate) fn watch_asset(&mut self, path: &str) {
        let assets = self.assets.clone();
        self.asset_watch.watch(assets.as_ref(), path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Material assets and glTF slots are collected, and their textures decoded ahead
    /// like inline ones.
    #[test]
    fn material_asset_textures_are_collected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.material.ron"),
            "(base_color_texture: \"t/a.png\", normal_texture: \"t/n.png\")",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("b.material.ron"),
            "(emissive_texture: \"t/glow.png\")",
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.material.ron"), "(((").unwrap();
        let mut world = World::new();
        let a = world.spawn_named("A");
        world
            .insert(
                a,
                MeshRenderer {
                    material_asset: Some("a.material.ron".into()),
                    ..MeshRenderer::default()
                },
            )
            .unwrap();
        let b = world.spawn_named("B");
        world
            .insert(
                b,
                MeshRenderer {
                    mesh: MeshSource::Gltf {
                        path: "m.glb".into(),
                        node: 0,
                    },
                    material_slots: vec![
                        None,
                        Some("b.material.ron".into()),
                        Some("broken.material.ron".into()),
                    ],
                    ..MeshRenderer::default()
                },
            )
            .unwrap();
        let used = scene_assets(&world);
        assert_eq!(
            used.materials.iter().cloned().collect::<Vec<_>>(),
            vec!["a.material.ron", "b.material.ron", "broken.material.ron"]
        );
        let assets = ember_core::assets::FsAssetSource::new(dir.path());
        let textures = material_asset_textures(&assets, &used.materials);
        assert_eq!(
            textures.into_iter().collect::<Vec<_>>(),
            vec![
                ("t/a.png".to_string(), TextureUse::Color),
                ("t/glow.png".to_string(), TextureUse::Color),
                ("t/n.png".to_string(), TextureUse::Normal),
            ]
        );
    }
}
