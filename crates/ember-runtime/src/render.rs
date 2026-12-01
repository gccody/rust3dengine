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
//! Skinned glTF meshes ([`Skin`] component) get their joint palette built
//! here from the joint entities' world transforms and the asset's inverse
//! bind matrices; morphed meshes pass their [`MorphWeights`] (or the asset's
//! defaults). The renderer deforms them on the GPU.
//!
//! **Cache lifetime.** Every cached asset remembers the modification time of
//! the files it was built from. [`SceneRenderer::reload_changed_assets`]
//! (run automatically about twice a second while rendering) drops entries
//! whose files changed, so edited textures and models reload in the editor
//! and the player, and loads that failed are retried once the file is fixed
//! instead of being cached forever. When a different world is rendered (a
//! new scene, entering or leaving play mode; see [`World::generation`]),
//! assets the new world does not reference are freed, so GPU memory does
//! not grow across scene changes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ember_core::assets::{AssetSource, resolve_relative};
use ember_core::glam::{Mat4, Vec2, Vec3, Vec4};
use ember_core::physics::render_transform;
use ember_core::scene::{EnvironmentSettings, SceneSettings, Tonemapping};
use ember_core::{
    Animator, Camera, DirectionalLight, EntityId, GlobalTransform, InterpolatedPose, Material,
    MeshRenderer, MeshSource, MorphWeights, Name, Parent, PointLight, Primitive, Skin, Transform,
    World, world::Uid,
};
use ember_renderer::{
    Aabb, CameraDesc, DebugLine as RDebugLine, Deform, DirectionalLightDesc, DrawItem,
    EnvironmentOptions, FrameDesc, GpuContext, ImportedModel, MaterialParams, MeshData, MeshHandle,
    PointLightDesc, RenderError, RenderSettings, Renderer, TextureHandle, Tonemapper,
};

use crate::hud::{HudRenderer, UiCommand};
use crate::scene_manager::{AssetUploadQueue, DecodedAsset, scene_assets};
use crate::simulation::active_camera;
use crate::state::DebugLine;

/// How often rendering checks cached assets for changed files.
pub const ASSET_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Most reloaded paths kept for [`SceneRenderer::take_reloaded`].
const MAX_RELOADED_REPORTS: usize = 64;

/// Modification times of the files a cached asset was built from.
type FileTimes = Vec<(String, Option<SystemTime>)>;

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
struct CachedModel {
    model: Option<Arc<ImportedModel>>,
    files: FileTimes,
}

/// A cached texture (`None` when loading failed).
struct CachedTexture {
    texture: Option<TextureHandle>,
    files: FileTimes,
}

/// Converts scene environment settings into renderer settings.
pub fn render_settings(env: &EnvironmentSettings) -> RenderSettings {
    let mut s = RenderSettings {
        exposure: env.exposure,
        tonemapper: match env.tonemapping {
            Tonemapping::Aces => Tonemapper::Aces,
            Tonemapping::AgX => Tonemapper::AgX,
            Tonemapping::None => Tonemapper::None,
        },
        ibl_intensity: env.ibl_intensity,
        show_skybox: env.show_skybox,
        clear_color: env.clear_color,
        ..RenderSettings::default()
    };
    s.bloom.enabled = env.bloom.enabled;
    s.bloom.threshold = env.bloom.threshold;
    s.bloom.intensity = env.bloom.intensity;
    s.ssao.enabled = env.ssao.enabled;
    s.ssao.radius = env.ssao.radius;
    s.ssao.intensity = env.ssao.intensity;
    s.shadows.enabled = env.shadows.enabled;
    s.shadows.cascades = env.shadows.cascades.clamp(1, 4);
    s.shadows.resolution = env.shadows.resolution;
    s.shadows.max_distance = env.shadows.max_distance;
    s.shadows.pcf_radius = env.shadows.pcf_radius;
    s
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
    let g = global.to_transform();
    let view = Mat4::from_rotation_translation(g.rotation, g.translation).inverse();
    Some(CameraDesc {
        view,
        position: g.translation,
        fov_y_radians: cam.fov_y_degrees.clamp(1.0, 179.0).to_radians(),
        near: cam.near.max(1e-4),
        far: cam.far.max(cam.near.max(1e-4) + 1e-3),
    })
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
/// top-left corner and `size` is the view size (same units). Independent of
/// the renderer's depth convention: every perspective pixel ray passes
/// through the eye.
pub fn screen_ray(camera: &CameraDesc, pos: Vec2, size: Vec2) -> (Vec3, Vec3) {
    let ndc = Vec2::new(
        pos.x / size.x.max(1.0) * 2.0 - 1.0,
        1.0 - pos.y / size.y.max(1.0) * 2.0,
    );
    let aspect = size.x.max(1.0) / size.y.max(1.0);
    let inv = (camera.projection(aspect) * camera.view).inverse();
    let through = inv.project_point3(ndc.extend(0.5));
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
/// cone, radius-0.5/height-2 capsule).
pub fn primitive_mesh(p: Primitive) -> MeshData {
    match p {
        Primitive::Cube => MeshData::cube(1.0),
        Primitive::Sphere => MeshData::uv_sphere(0.5, 48, 24),
        Primitive::Plane => MeshData::plane(Vec2::ONE, 1),
        Primitive::Cylinder => MeshData::cylinder(0.5, 1.0, 40),
        Primitive::Capsule => MeshData::capsule(0.5, 2.0, 32, 12),
        Primitive::Cone => MeshData::cone(0.5, 1.0, 40),
    }
}

/// Renders worlds through a [`Renderer`] with asset caching.
pub struct SceneRenderer {
    /// The underlying renderer.
    pub renderer: Renderer,
    primitives: HashMap<Primitive, MeshHandle>,
    models: HashMap<String, CachedModel>,
    textures: HashMap<(String, bool), CachedTexture>,
    environment: Option<(Option<String>, bool)>,
    environment_files: FileTimes,
    /// An environment HDRI decoded ahead of time by an asynchronous scene
    /// load, used (once) when that scene's environment is set up.
    predecoded_environment: Option<(String, Box<ember_renderer::image_data::RgbaF32Image>)>,
    world_generation: Option<u64>,
    last_poll: Option<Instant>,
    reloaded: Vec<String>,
    errors: Vec<String>,
    draws: Vec<DrawItem>,
    point_lights: Vec<PointLightDesc>,
    lines: Vec<RDebugLine>,
    joint_matrices: Vec<Mat4>,
    morph_weights: Vec<f32>,
    hud: HudRenderer,
}

impl std::fmt::Debug for SceneRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SceneRenderer")
            .field("models", &self.models.len())
            .field("textures", &self.textures.len())
            .field("environment", &self.environment)
            .finish_non_exhaustive()
    }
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
            models: HashMap::new(),
            textures: HashMap::new(),
            environment: None,
            environment_files: Vec::new(),
            predecoded_environment: None,
            world_generation: None,
            last_poll: None,
            reloaded: Vec::new(),
            errors: Vec::new(),
            draws: Vec::new(),
            point_lights: Vec::new(),
            lines: Vec::new(),
            joint_matrices: Vec::new(),
            morph_weights: Vec::new(),
            hud: HudRenderer::new(),
        })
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
        let textures: Vec<(String, bool)> = self.textures.keys().cloned().collect();
        for key in textures {
            self.drop_texture(&key);
        }
        self.environment = None;
    }

    fn drop_model(&mut self, path: &str) {
        if let Some(model) = self.models.remove(path).and_then(|c| c.model) {
            for m in &model.meshes {
                self.renderer.destroy_mesh(*m);
            }
            for t in &model.textures {
                self.renderer.destroy_texture(*t);
            }
        }
    }

    fn drop_texture(&mut self, key: &(String, bool)) {
        if let Some(t) = self.textures.remove(key).and_then(|c| c.texture) {
            self.renderer.destroy_texture(t);
        }
    }

    /// Number of cached models and textures (failed loads included).
    pub fn cached_asset_count(&self) -> (usize, usize) {
        (self.models.len(), self.textures.len())
    }

    /// Is the model or texture at `path` cached (loaded or failed)?
    pub fn is_cached(&self, path: &str) -> bool {
        self.models.contains_key(path) || self.textures.keys().any(|(p, _)| p == path)
    }

    /// Paths reloaded by automatic change polling since the last call.
    pub fn take_reloaded(&mut self) -> Vec<String> {
        std::mem::take(&mut self.reloaded)
    }

    /// Drops every cached model, texture and environment whose files
    /// changed since they were loaded (including failed loads, which are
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
            self.drop_model(&path);
            changed.push(path);
        }
        let textures: Vec<(String, bool)> = self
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
        changed.sort();
        changed.dedup();
        changed
    }

    /// Frees cached models and textures `world` does not reference. Called
    /// automatically when a different world is rendered.
    pub fn evict_unused(&mut self, world: &World) {
        let used = scene_assets(world);
        let models: Vec<String> = self
            .models
            .keys()
            .filter(|p| !used.models.contains(*p))
            .cloned()
            .collect();
        for path in models {
            self.drop_model(&path);
        }
        let textures: Vec<(String, bool)> = self
            .textures
            .keys()
            .filter(|k| !used.textures.contains(*k))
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
                DecodedAsset::Texture { path, srgb, image } => {
                    let key = (path.clone(), srgb);
                    if self.textures.contains_key(&key) {
                        continue;
                    }
                    let texture = match self.renderer.create_texture_rgba8(
                        ctx,
                        image.width,
                        image.height,
                        &image.pixels,
                        srgb,
                    ) {
                        Ok(t) => Some(t),
                        Err(e) => {
                            self.errors.push(format!("{path}: {e}"));
                            None
                        }
                    };
                    let files = file_times(assets, [path]);
                    self.textures.insert(key, CachedTexture { texture, files });
                }
                DecodedAsset::Environment { path, image } => {
                    self.predecoded_environment = Some((path, image));
                }
                DecodedAsset::Model { path, scene } => {
                    if self.models.contains_key(&path) {
                        continue;
                    }
                    let model = match self.renderer.import_parsed_gltf(ctx, &scene) {
                        Ok(m) => Some(Arc::new(m)),
                        Err(e) => {
                            self.errors.push(format!("{path}: {e}"));
                            None
                        }
                    };
                    let files = file_times(assets, [path.clone()]);
                    self.models.insert(path, CachedModel { model, files });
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
        // External buffers and images are watched for changes as well.
        let read: RefCell<Vec<String>> = RefCell::new(vec![path.to_string()]);
        let result = assets
            .read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                let loader = |uri: &str| -> Option<Vec<u8>> {
                    let p = resolve_relative(path, uri).ok()?;
                    read.borrow_mut().push(p.clone());
                    assets.read(&p).ok()
                };
                self.renderer
                    .import_gltf(ctx, &bytes, &loader)
                    .map_err(|e| e.to_string())
            });
        let entry = match result {
            Ok(m) => {
                self.errors
                    .extend(m.warnings.iter().map(|w| format!("{path}: {w}")));
                Some(Arc::new(m))
            }
            Err(e) => {
                self.errors.push(format!("{path}: {e}"));
                None
            }
        };
        let files = file_times(assets, read.into_inner());
        self.models.insert(
            path.to_string(),
            CachedModel {
                model: entry.clone(),
                files,
            },
        );
        entry
    }

    fn texture(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        path: &str,
        srgb: bool,
    ) -> Option<TextureHandle> {
        let key = (path.to_string(), srgb);
        if let Some(t) = self.textures.get(&key) {
            return t.texture;
        }
        let files = file_times(assets, [path.to_string()]);
        let result = assets.read(path).map_err(|e| e.to_string()).and_then(|b| {
            self.renderer
                .create_texture_from_bytes(ctx, &b, srgb)
                .map_err(|e| e.to_string())
        });
        let entry = match result {
            Ok(t) => Some(t),
            Err(e) => {
                self.errors.push(format!("{path}: {e}"));
                None
            }
        };
        self.textures.insert(
            key,
            CachedTexture {
                texture: entry,
                files,
            },
        );
        entry
    }

    fn sync_environment(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        env: &EnvironmentSettings,
        has_sun: bool,
    ) {
        // With a directional light in the scene the HDRI's own sun is clamped
        // out of the lighting so it is not counted twice.
        let key = (env.hdri.clone(), has_sun);
        if self.environment.as_ref() == Some(&key) {
            return;
        }
        self.environment_files = file_times(assets, env.hdri.clone());
        let options = EnvironmentOptions {
            max_radiance: if has_sun { 20.0 } else { f32::INFINITY },
        };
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
        let mut tex = |p: &Option<String>, srgb: bool| {
            p.as_ref().and_then(|p| self.texture(ctx, assets, p, srgb))
        };
        MaterialParams {
            base_color: m.base_color,
            metallic: m.metallic.clamp(0.0, 1.0),
            roughness: m.roughness.clamp(0.0, 1.0),
            emissive: m.emissive,
            emissive_strength: m.emissive_strength,
            base_color_texture: tex(&m.base_color_texture, true),
            metallic_roughness_texture: tex(&m.metallic_roughness_texture, false),
            normal_texture: tex(&m.normal_texture, false),
            occlusion_texture: tex(&m.occlusion_texture, false),
            emissive_texture: tex(&m.emissive_texture, true),
            double_sided: m.double_sided,
            alpha_mode: alpha_mode(m.alpha_mode),
            ..MaterialParams::default()
        }
    }

    /// Extracts the draws, lights and lines of `world` into internal buffers.
    fn extract(
        &mut self,
        ctx: &GpuContext,
        world: &World,
        settings: &SceneSettings,
        assets: &dyn AssetSource,
        extra_lines: &[DebugLine],
    ) -> Option<DirectionalLightDesc> {
        self.maintain(world, assets);
        let scene = SceneContents::gather(world);
        self.sync_environment(ctx, assets, &settings.environment, !scene.suns.is_empty());
        self.draws.clear();
        self.point_lights.clear();
        self.lines.clear();
        self.joint_matrices.clear();
        self.morph_weights.clear();

        let mut renderables = scene.meshes;
        let interpolated = has_interpolation(world);
        if interpolated {
            for (id, _, transform) in &mut renderables {
                *transform = render_transform(world, *id).matrix();
            }
        }
        for (id, mr, transform) in renderables {
            match &mr.mesh {
                MeshSource::Primitive(p) => {
                    let mesh = self.primitive(ctx, *p);
                    let material = self.material(ctx, assets, &mr.material);
                    self.draws.push(DrawItem {
                        mesh,
                        material,
                        transform,
                        cast_shadows: mr.cast_shadows,
                        deform: None,
                    });
                }
                MeshSource::Gltf { path, node } => {
                    let Some(model) = self.model(ctx, assets, path) else {
                        continue;
                    };
                    let Some(n) = model.nodes.get(*node) else {
                        continue;
                    };
                    let override_material = mr
                        .material
                        .override_asset
                        .then(|| self.material(ctx, assets, &mr.material));
                    let deform = self.deformation(world, id, &model, *node, transform);
                    for (mesh, asset_material) in &n.primitives {
                        let material = match &override_material {
                            Some(m) => *m,
                            None => {
                                let mut m = *asset_material;
                                m.base_color *= mr.material.base_color;
                                m.emissive += mr.material.emissive * mr.material.emissive_strength;
                                // A non-opaque entity mode overrides the asset's (fading).
                                if mr.material.alpha_mode != ember_core::AlphaMode::Opaque {
                                    m.alpha_mode = alpha_mode(mr.material.alpha_mode);
                                }
                                m
                            }
                        };
                        self.draws.push(DrawItem {
                            mesh: *mesh,
                            material,
                            transform,
                            cast_shadows: mr.cast_shadows,
                            deform,
                        });
                    }
                }
            }
        }

        let suns = scene.suns;
        let drawn = |id: EntityId| {
            if interpolated {
                render_transform(world, id)
            } else {
                world.global_transform(id)
            }
        };
        let sun = suns.first().map(|(id, l)| {
            let rot = drawn(*id).to_transform().rotation;
            DirectionalLightDesc {
                direction: rot * Vec3::NEG_Z,
                color: l.color,
                intensity: l.intensity,
                cast_shadows: l.cast_shadows,
            }
        });

        for (id, l) in scene.point_lights {
            self.point_lights.push(PointLightDesc {
                position: drawn(id).translation(),
                color: l.color,
                intensity: l.intensity,
                range: l.range,
            });
        }
        self.lines.extend(extra_lines.iter().map(|l| RDebugLine {
            a: l.a,
            b: l.b,
            color: l.color,
            depth_test: true,
        }));
        sun
    }

    /// The skinning palette and morph weights of a glTF mesh entity, appended to the frame
    /// buffers. `None` for rigid meshes.
    fn deformation(
        &mut self,
        world: &World,
        id: EntityId,
        model: &ImportedModel,
        node: usize,
        mesh_world: Mat4,
    ) -> Option<Deform> {
        let n = model.nodes.get(node)?;
        let mut deform = Deform {
            joint_offset: self.joint_matrices.len() as u32,
            weight_offset: self.morph_weights.len() as u32,
            ..Deform::default()
        };
        let skin = n.skin.and_then(|s| model.skins.get(s));
        if let (Some(skin), Some(joints)) = (skin, world.get::<Skin>(id)) {
            let joint_world: Vec<Option<Mat4>> = (0..skin.joints.len())
                .map(|i| {
                    joints
                        .joints
                        .get(i)
                        .filter(|e| e.is_valid() && world.contains(**e))
                        .map(|e| world.global_transform(*e).matrix())
                })
                .collect();
            let before = self.joint_matrices.len();
            ember_animation::joint_palette(
                &mesh_world,
                &joint_world,
                &skin.inverse_bind_matrices,
                &mut self.joint_matrices,
            );
            deform.joint_count = (self.joint_matrices.len() - before) as u32;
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
        }
        (deform.joint_count > 0 || deform.weight_count > 0).then_some(deform)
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
        let sun = self.extract(ctx, world, settings, assets, lines);
        self.lines.extend_from_slice(overlay);
        let render_settings = render_settings(&settings.environment);
        let frame = FrameDesc {
            camera,
            sun,
            point_lights: &self.point_lights,
            draws: &self.draws,
            debug_lines: &self.lines,
            settings: &render_settings,
            joint_matrices: &self.joint_matrices,
            morph_weights: &self.morph_weights,
        };
        self.renderer.render(ctx, &frame, target, width, height);
        let format = self.renderer.output_format();
        self.hud.render(ctx, target, format, (width, height), ui);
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
        let sun = self.extract(ctx, world, settings, assets, lines);
        let render_settings = render_settings(&settings.environment);
        let frame = FrameDesc {
            camera,
            sun,
            point_lights: &self.point_lights,
            draws: &self.draws,
            debug_lines: &self.lines,
            settings: &render_settings,
            joint_matrices: &self.joint_matrices,
            morph_weights: &self.morph_weights,
        };
        let hud = &mut self.hud;
        self.renderer.render_to_rgba_with_overlay(
            ctx,
            &frame,
            width,
            height,
            &mut |ctx, encoder, view, format| {
                hud.encode(ctx, encoder, view, format, (width, height), ui);
            },
        )
    }

    /// Local-space bounds of an entity's mesh, if it has one loaded.
    pub fn local_bounds(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        world: &World,
        id: EntityId,
    ) -> Option<Aabb> {
        let mr = world.get::<MeshRenderer>(id)?.clone();
        match &mr.mesh {
            MeshSource::Primitive(p) => {
                let h = self.primitive(ctx, *p);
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
    /// Active directional lights (the first one is the sun).
    pub suns: Vec<(EntityId, DirectionalLight)>,
    /// Active point lights.
    pub point_lights: Vec<(EntityId, PointLight)>,
}

impl SceneContents {
    /// Gathers the drawable contents of `world` (using the cached global
    /// transforms).
    pub fn gather(world: &World) -> Self {
        let inactive = world.inactive_entities();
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
        Self {
            meshes,
            suns,
            point_lights,
        }
    }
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
            })
            .collect(),
        animations: model.animations.iter().map(|a| a.name.clone()).collect(),
    }
}

/// Parses a glTF/GLB asset on the CPU (no GPU needed, textures are not
/// decoded) and returns its node structure and animation names.
pub fn load_model_nodes(assets: &dyn AssetSource, path: &str) -> Result<ModelLayout, String> {
    let bytes = assets.read(path).map_err(|e| e.to_string())?;
    let loader = |uri: &str| -> Option<Vec<u8>> {
        let p = resolve_relative(path, uri).ok()?;
        assets.read(&p).ok()
    };
    let scene = ember_renderer::gltf_import::parse_gltf_with_options(
        &bytes,
        &loader,
        ember_renderer::gltf_import::ParseOptions {
            decode_textures: false,
        },
    )
    .map_err(|e| format!("{path}: {e}"))?;
    Ok(ModelLayout {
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
            })
            .collect(),
        animations: scene.animations.iter().map(|a| a.name.clone()).collect(),
    })
}

/// Spawns entities mirroring a glTF model's node hierarchy. Every node with
/// geometry gets a [`MeshRenderer`] referencing `path`; skinned meshes get a
/// [`Skin`] bound to the joint entities, and an animated model's root gets an
/// [`Animator`] for its clips (nothing plays until a script, the animator's
/// `autoplay` or an RPC client starts a clip). Returns the new root entity
/// (all model roots are parented under it).
pub fn instantiate_model(
    world: &mut World,
    layout: &ModelLayout,
    path: &str,
    name: &str,
) -> EntityId {
    let nodes = &layout.nodes;
    let root = world.spawn_named(name);
    let mut ids = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        let id = world.spawn();
        let _ = world.insert(id, Name(node.name.clone()));
        let _ = world.insert(id, node.transform);
        if node.has_mesh {
            let _ = world.insert(
                id,
                MeshRenderer {
                    mesh: MeshSource::Gltf {
                        path: path.to_string(),
                        node: i,
                    },
                    ..MeshRenderer::default()
                },
            );
        }
        ids.push(id);
    }
    for (i, node) in nodes.iter().enumerate() {
        let parent = node
            .parent
            .filter(|p| *p != i)
            .and_then(|p| ids.get(p).copied())
            .unwrap_or(root);
        let _ = world.insert(ids[i], Parent(parent));
    }
    for (i, node) in nodes.iter().enumerate() {
        if let (true, Some(joints)) = (node.has_mesh, &node.skin) {
            let joints = joints
                .iter()
                .map(|&j| ids.get(j).copied().unwrap_or(EntityId::INVALID))
                .collect();
            let _ = world.insert(ids[i], Skin { joints });
        }
    }
    if !layout.animations.is_empty() {
        let _ = world.insert(root, Animator::new(path, ids));
    }
    world.update_global_transforms();
    root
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

#[cfg(test)]
mod tests {
    use super::*;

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
            exposure: 2.0,
            ..EnvironmentSettings::default()
        };
        env.shadows.cascades = 9;
        env.bloom.enabled = false;
        let s = render_settings(&env);
        assert_eq!(s.tonemapper, Tonemapper::AgX);
        assert_eq!(s.exposure, 2.0);
        assert_eq!(s.shadows.cascades, 4);
        assert!(!s.bloom.enabled);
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
        };
        let nodes = ModelLayout {
            nodes: vec![node("root", None, false), node("child", Some(0), true)],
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
