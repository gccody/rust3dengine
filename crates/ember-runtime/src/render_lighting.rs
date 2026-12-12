//! Scene-side glue of the indirect, area and volumetric lighting features: maps area lights,
//! volumetric fog and screen-space reflections onto the renderer, loads baked irradiance
//! volumes, and drives irradiance bakes.
//!
//! **Irradiance volumes.** A volume entity names its baked probes by project path (an
//! `.irradiance` file). [`LightingCache`] uploads each file once and shares it between
//! entities, reloads it when the file changes on disk (a re-bake overwrites it; the shared
//! asset polling notices) and frees volumes the shown world no longer references when the
//! world changes. Toggling an entity's activation does not reload anything.
//!
//! **Dynamic volumes.** A volume whose `update` is not `Static` gets an upload of its own
//! (relighting changes its probes; a static upload is shared between entities): its baked
//! file, or black probes when it has none. [`LightingCache::relight`] then hands the
//! renderer a few probes per frame to light again
//! (`ember_renderer::Renderer::relight_irradiance_volumes`, which also blends the new
//! light in once a relight ends): `Realtime` volumes always, `OnLightChange` volumes from
//! when the lights that reach their box or the sky changed until a relight that started
//! after the last change ends (an unbaked one also once when first seen). A relight first
//! needs every probe's surfaces captured (a minute of the capture budget on a large level);
//! a baked volume loads them instead from the `.surfaces` file its bake saved next to the
//! `.irradiance` file, when that file belongs to the same bake (it records the volume
//! file's fingerprint) and the box, grid and capture size still match. Changes are found by comparing what
//! the frame extracted (each light's position, colour, intensity, range, shadows) with
//! what the last passes started from, so a script dimming a lamp counts like an edit in the
//! editor. The scene's probe budget is shared in turn between the volumes that want it,
//! starting from a rotating one in ascending entity order, so runs are deterministic.
//!
//! **Bakes.** A bake renders the scene from every probe (six small frames each) over
//! several bounces. [`IrradianceBaker`] spreads that over frames: each call captures a
//! bounded number of probes from the world as it is now, and the result comes back without
//! waiting on the GPU (see `ember_renderer::Renderer::step_irradiance_bake`). Hosts (the
//! editor's viewport, its headless loop) call it once per frame while a bake runs, so a
//! bake never stalls the editor.
//!
//! **Cost when unused.** Volumes and area lights are found with component queries, which
//! only visit entities that have the component; a scene without them pays nothing else.
//! The fog and reflection passes are skipped entirely while disabled.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime};

use ember_core::assets::{AssetSource, normalize_path};
use ember_core::glam::{Mat4, Vec3};
use ember_core::lighting::{
    self as core_lighting, AreaLight, AreaLightShape, DynamicGiSettings, GiUpdate,
    IrradianceVolume, LightingQuality, MAX_IRRADIANCE_FILE_BYTES,
    MAX_IRRADIANCE_SURFACES_FILE_BYTES,
};
use ember_core::scene::{EnvironmentSettings, SkyGradient};
use ember_core::{EntityId, GlobalTransform, World, world::Uid};
use ember_renderer::{
    AreaLightDesc, BakeProgress, DirectionalLightDesc, FrameDesc, GpuContext,
    IrradianceBakeSettings, IrradianceRelightRequest, IrradianceSurfaceData, IrradianceVolumeData,
    IrradianceVolumeDesc, IrradianceVolumeHandle, PointLightDesc, Renderer, SpotLightDesc,
};

/// The renderer's quality preset for a scene's.
#[must_use]
pub fn quality(q: LightingQuality) -> ember_renderer::LightingQuality {
    match q {
        LightingQuality::Low => ember_renderer::LightingQuality::Low,
        LightingQuality::Medium => ember_renderer::LightingQuality::Medium,
        LightingQuality::High => ember_renderer::LightingQuality::High,
    }
}

/// The renderer's volumetric fog for a scene's.
#[must_use]
pub fn volumetric_fog(
    f: &core_lighting::VolumetricFogSettings,
) -> ember_renderer::VolumetricFogSettings {
    let f = f.sanitized();
    ember_renderer::VolumetricFogSettings {
        enabled: f.enabled,
        density: f.density,
        height_falloff: f.height_falloff,
        base_height: f.base_height,
        albedo: f.albedo,
        anisotropy: f.anisotropy,
        distance: f.distance,
        sun_intensity: f.sun_intensity,
        local_light_intensity: f.local_light_intensity,
        ambient_intensity: f.ambient_intensity,
        quality: quality(f.quality),
        temporal: f.temporal,
    }
}

/// The renderer's screen-space reflections for a scene's.
#[must_use]
pub fn screen_space_reflections(
    s: &core_lighting::ScreenSpaceReflectionSettings,
) -> ember_renderer::ScreenSpaceReflectionSettings {
    let s = s.sanitized();
    ember_renderer::ScreenSpaceReflectionSettings {
        enabled: s.enabled,
        quality: quality(s.quality),
        intensity: s.intensity,
        max_roughness: s.max_roughness,
        max_distance: s.max_distance,
        thickness: s.thickness,
    }
}

/// The renderer's screen-space global illumination for a scene's.
#[must_use]
pub fn screen_space_gi(
    s: &core_lighting::ScreenSpaceGiSettings,
) -> ember_renderer::ScreenSpaceGiSettings {
    let s = s.sanitized();
    ember_renderer::ScreenSpaceGiSettings {
        enabled: s.enabled,
        quality: quality(s.quality),
        intensity: s.intensity,
        max_distance: s.max_distance,
        thickness: s.thickness,
        temporal: s.temporal,
        denoise: s.denoise,
    }
}

/// The renderer's area light for an area light component on an entity with world matrix
/// `world` (`None` when the matrix is degenerate). The light lies in the entity's XY plane
/// and faces its −Z; the entity's scale scales its size.
#[must_use]
pub fn area_light_desc(light: &AreaLight, world: Mat4) -> Option<AreaLightDesc> {
    if !world.is_finite() {
        return None;
    }
    let l = light.sanitized();
    let x = world.x_axis.truncate();
    let y = world.y_axis.truncate();
    let (sx, sy) = (x.length(), y.length());
    if sx < 1e-6 || sy < 1e-6 {
        return None;
    }
    // right × up = −Z of the entity: the light faces where spot lights point.
    let right = -x / sx;
    let up = (y - y.dot(right) * right).normalize_or_zero();
    if up == Vec3::ZERO {
        return None;
    }
    Some(AreaLightDesc {
        position: world.w_axis.truncate(),
        right,
        up,
        width: (l.width * sx).min(core_lighting::MAX_LIGHT_SIZE),
        height: (l.height * sy).min(core_lighting::MAX_LIGHT_SIZE),
        shape: match l.shape {
            AreaLightShape::Rectangle => ember_renderer::AreaLightShape::Rectangle,
            AreaLightShape::Disc => ember_renderer::AreaLightShape::Disc,
        },
        color: crate::render::light_color(l.color, l.use_temperature, l.temperature),
        intensity: l.intensity,
        two_sided: l.two_sided,
        range: l.range,
        cast_shadows: l.cast_shadows,
    })
}

/// An active irradiance volume entity of the world.
#[derive(Clone, Debug, PartialEq)]
pub struct VolumeEntity {
    /// The entity.
    pub id: EntityId,
    /// Its component.
    pub volume: IrradianceVolume,
    /// Its world matrix.
    pub world: Mat4,
}

impl VolumeEntity {
    /// Unit box `[-1, 1]³` → world: the entity's matrix scaled by half the volume size.
    #[must_use]
    pub fn box_transform(&self) -> Mat4 {
        self.world * Mat4::from_scale(self.volume.size_clamped() * 0.5)
    }

    /// World half extents of the box.
    #[must_use]
    pub fn half_extents(&self) -> Vec3 {
        let t = self.box_transform();
        Vec3::new(
            t.x_axis.truncate().length(),
            t.y_axis.truncate().length(),
            t.z_axis.truncate().length(),
        )
    }

    /// What a bake of this volume captures.
    #[must_use]
    pub fn bake_settings(&self) -> IrradianceBakeSettings {
        IrradianceBakeSettings {
            transform: self.box_transform(),
            counts: self.volume.probe_counts_clamped(),
            bounces: self.volume.bounces_clamped(),
            resolution: self.volume.resolution_clamped(),
            // Dynamic volumes relight from them as soon as they load.
            surfaces: self.volume.update != GiUpdate::Static,
        }
    }
}

/// The irradiance volume entity `id` if it is alive, active and has a finite transform.
#[must_use]
pub fn volume_entity(world: &World, id: EntityId) -> Option<VolumeEntity> {
    let volume = (*world.get::<IrradianceVolume>(id)?).clone();
    if !world.is_active(id) {
        return None;
    }
    let matrix = world
        .get::<GlobalTransform>(id)
        .map_or(Mat4::IDENTITY, |g| g.matrix());
    matrix.is_finite().then_some(VolumeEntity {
        id,
        volume,
        world: matrix,
    })
}

/// Active irradiance volume entities in ascending id order.
#[must_use]
pub fn gather_volumes(world: &World) -> Vec<VolumeEntity> {
    let mut volumes: Vec<VolumeEntity> = world
        .ecs()
        .query::<(&Uid, &IrradianceVolume, Option<&GlobalTransform>)>()
        .iter()
        .map(|(u, v, g)| VolumeEntity {
            id: u.0,
            volume: v.clone(),
            world: g.map_or(Mat4::IDENTITY, GlobalTransform::matrix),
        })
        .filter(|v| v.world.is_finite())
        .collect();
    // Most scenes have no volume: skip the activation scan for them.
    if volumes.is_empty() {
        return volumes;
    }
    let inactive = world.inactive_entities();
    volumes.retain(|v| !inactive.contains(&v.id));
    volumes.sort_by_key(|v| v.id);
    volumes
}

/// Active area light entities in ascending id order.
#[must_use]
pub fn gather_area_lights(world: &World) -> Vec<(EntityId, AreaLight)> {
    let mut lights: Vec<(EntityId, AreaLight)> = world
        .ecs()
        .query::<(&Uid, &AreaLight)>()
        .iter()
        .map(|(u, l)| (u.0, *l))
        .collect();
    if lights.is_empty() {
        return lights;
    }
    let inactive = world.inactive_entities();
    lights.retain(|(id, _)| !inactive.contains(id));
    lights.sort_by_key(|(id, _)| *id);
    lights
}

/// Reads and validates an `.irradiance` file.
pub fn load_volume(assets: &dyn AssetSource, path: &str) -> Result<IrradianceVolumeData, String> {
    let path = normalize_path(path).map_err(|e| format!("{path}: {e}"))?;
    if !path.ends_with(core_lighting::IRRADIANCE_EXTENSION) {
        return Err(format!(
            "{path}: not an irradiance volume (expected a {} file)",
            core_lighting::IRRADIANCE_EXTENSION
        ));
    }
    if let Some(size) = assets.size(&path)
        && size > MAX_IRRADIANCE_FILE_BYTES
    {
        return Err(format!(
            "{path}: the file is {size} bytes (the limit is {MAX_IRRADIANCE_FILE_BYTES})"
        ));
    }
    let bytes = assets.read(&path).map_err(|e| format!("{path}: {e}"))?;
    IrradianceVolumeData::from_bytes(&bytes).map_err(|e| format!("{path}: {e}"))
}

/// Reads and validates a `.surfaces` file (a bake's surface captures, see
/// [`core_lighting::irradiance_surfaces_path`]).
pub fn load_surfaces(
    assets: &dyn AssetSource,
    path: &str,
) -> Result<IrradianceSurfaceData, String> {
    let path = normalize_path(path).map_err(|e| format!("{path}: {e}"))?;
    if let Some(size) = assets.size(&path)
        && size > MAX_IRRADIANCE_SURFACES_FILE_BYTES
    {
        return Err(format!(
            "{path}: the file is {size} bytes (the limit is {MAX_IRRADIANCE_SURFACES_FILE_BYTES})"
        ));
    }
    let bytes = assets.read(&path).map_err(|e| format!("{path}: {e}"))?;
    IrradianceSurfaceData::from_bytes(&bytes).map_err(|e| format!("{path}: {e}"))
}

/// An uploaded (or failed) volume file.
#[derive(Debug)]
struct CachedVolume {
    /// `None` when loading failed (retried once the file changes).
    handle: Option<IrradianceVolumeHandle>,
    modified: Option<SystemTime>,
}

/// Where a dynamic volume's probes came from.
#[derive(Clone, Debug, PartialEq)]
enum DynamicSource {
    /// Its volume file (normalized path) and the file's modification time when read.
    File(String, Option<SystemTime>),
    /// Nothing: an unbaked volume, uploaded black with these probe counts.
    Unbaked([u32; 3]),
}

/// What a dynamic volume is lit by, as far as relights care: the sky and ambient light,
/// and every light that can reach its box (see the module docs).
#[derive(Clone, Debug, PartialEq)]
pub struct LightKey {
    sky: SkyKey,
    suns: Vec<DirectionalLightDesc>,
    points: Vec<PointLightDesc>,
    spots: Vec<SpotLightDesc>,
    areas: Vec<AreaLightDesc>,
}

/// The environment settings that light a scene without lights.
#[derive(Clone, Debug, PartialEq)]
pub struct SkyKey {
    hdri: Option<String>,
    gradient: Option<SkyGradient>,
    physical: Option<ember_core::atmosphere::PhysicalSky>,
    scalars: [f32; 6],
    colors: [Vec3; 4],
    show_skybox: bool,
}

impl SkyKey {
    /// The sky and ambient part of `env`.
    #[must_use]
    pub fn new(env: &EnvironmentSettings) -> Self {
        Self {
            hdri: env.hdri.clone(),
            gradient: env.sky_gradient,
            physical: env.physical_sky,
            scalars: [
                env.ibl_intensity,
                env.sky_intensity,
                env.hdri_rotation,
                env.flat_ambient_intensity,
                env.ibl_max_radiance.unwrap_or(-1.0),
                env.exposure_ev,
            ],
            colors: [
                env.sky_tint,
                env.ibl_tint,
                env.flat_ambient_color,
                env.clear_color,
            ],
            show_skybox: env.show_skybox,
        }
    }
}

impl LightKey {
    /// The lights of `frame` that can reach the world box `bounds` (min, max), and `sky`.
    #[must_use]
    pub fn new(frame: &FrameDesc<'_>, bounds: (Vec3, Vec3), sky: &SkyKey) -> Self {
        let reaches = |center: Vec3, range: f32| {
            let nearest = center.clamp(bounds.0, bounds.1);
            !range.is_finite() || nearest.distance_squared(center) <= range * range
        };
        Self {
            sky: sky.clone(),
            suns: frame
                .sun
                .iter()
                .chain(frame.directional_lights)
                .copied()
                .collect(),
            points: frame
                .point_lights
                .iter()
                .filter(|l| reaches(l.position, l.range))
                .copied()
                .collect(),
            spots: frame
                .spot_lights
                .iter()
                .filter(|l| reaches(l.position, l.range))
                .copied()
                .collect(),
            areas: frame
                .area_lights
                .iter()
                .filter(|l| reaches(l.position, l.range))
                .copied()
                .collect(),
        }
    }
}

/// World-space bounds of the unit box under `transform`.
fn box_bounds(transform: Mat4) -> (Vec3, Vec3) {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let corner = Vec3::new(
            if i & 1 == 0 { -1.0 } else { 1.0 },
            if i & 2 == 0 { -1.0 } else { 1.0 },
            if i & 4 == 0 { -1.0 } else { 1.0 },
        );
        let p = transform.transform_point3(corner);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    (lo, hi)
}

/// A dynamic volume entity's own upload and relight state (see the module docs).
#[derive(Debug)]
struct DynamicVolume {
    /// `None` when loading or uploading failed (retried once the source changes).
    handle: Option<IrradianceVolumeHandle>,
    source: DynamicSource,
    /// Box transform, mode, capture size and bounces while the entity is shown this frame.
    shown: Option<(Mat4, GiUpdate, u32, u32)>,
    /// A relight is due (`OnLightChange`: the lights changed since the last one began).
    due: bool,
    /// The next relight request starts over (the lights changed during a relight).
    restart: bool,
    /// What the last relight started from (`None` until first seen).
    lights: Option<LightKey>,
    /// Every probe's surfaces are captured: relights can run (the renderer's last step
    /// said so, or saved surfaces were loaded; captures start when the volume is first
    /// shown).
    warm: bool,
    /// A relight error was reported (once per upload).
    failed: bool,
    /// The volume file's [`IrradianceVolumeData::fingerprint`] (baked volumes).
    fingerprint: Option<u64>,
    /// The saved surfaces were looked for (once per upload, when first shown), and the
    /// modification time of their file then (`None`: none, or not tracked).
    surfaces_checked: Option<Option<SystemTime>>,
}

impl DynamicVolume {
    /// Whether it lights probes from a bake (skipping the ones inside geometry).
    fn baked(&self) -> bool {
        matches!(self.source, DynamicSource::File(..))
    }

    /// Once per upload, when first shown: fills the renderer's surface cache from the
    /// `.surfaces` file next to the volume file, if there is one of the same bake that
    /// fits the volume as it is (else its probes are captured as usual). Returns an error
    /// to report for a file that cannot be read.
    fn restore_surfaces(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        assets: &dyn AssetSource,
    ) -> Option<String> {
        if self.surfaces_checked.is_some() {
            return None;
        }
        let (
            DynamicSource::File(path, _),
            Some(handle),
            Some((transform, update, resolution, bounces)),
        ) = (&self.source, self.handle, self.shown)
        else {
            return None;
        };
        let file = core_lighting::irradiance_surfaces_path(path);
        self.surfaces_checked = Some(assets.modified(&file));
        if !assets.exists(&file) {
            return None;
        }
        let data = match load_surfaces(assets, &file) {
            Ok(d) => d,
            Err(e) => return Some(e),
        };
        if Some(data.irradiance_hash) != self.fingerprint {
            log::info!("{file}: from another bake than {path}; its probes are captured again");
            return None;
        }
        let request = IrradianceRelightRequest {
            volume: handle,
            transform,
            probes: 0,
            captures: 0,
            refresh: update == GiUpdate::Realtime,
            resolution,
            bounces,
            restart: false,
            skip_buried: true,
        };
        match renderer.upload_irradiance_surfaces(ctx, &request, &data) {
            Ok(true) => {
                self.warm = true;
                None
            }
            Ok(false) => {
                log::info!(
                    "{file}: does not fit the volume as it is now (moved, or another capture size); its probes are captured again"
                );
                None
            }
            Err(e) => Some(format!("{file}: {e}")),
        }
    }
}

/// Baked irradiance volumes and area lights of the shown world (see the module docs).
#[derive(Debug, Default)]
pub struct LightingCache {
    volumes: BTreeMap<String, CachedVolume>,
    /// Dynamic volume entities' own uploads.
    dynamic: BTreeMap<EntityId, DynamicVolume>,
    /// Rotates which dynamic volume is served first (gets the rounding of the budget).
    rotation: usize,
    /// When [`Self::relight`] last ran (its blend step).
    last_relight: Option<Instant>,
    descs: Vec<IrradianceVolumeDesc>,
    area_lights: Vec<AreaLightDesc>,
    errors: Vec<String>,
    /// `data` paths that are not valid project paths, as written (reported once, and
    /// again only after no volume used them for a frame).
    bad_paths: BTreeSet<String>,
}

impl LightingCache {
    /// This frame's irradiance volumes.
    #[must_use]
    pub fn volume_descs(&self) -> &[IrradianceVolumeDesc] {
        &self.descs
    }

    /// This frame's area lights.
    #[must_use]
    pub fn area_lights(&self) -> &[AreaLightDesc] {
        &self.area_lights
    }

    /// Number of volume files uploaded.
    #[must_use]
    pub fn loaded_volume_count(&self) -> usize {
        self.volumes.values().filter(|v| v.handle.is_some()).count()
    }

    /// Number of dynamic volume entities with an upload of their own.
    #[must_use]
    pub fn dynamic_volume_count(&self) -> usize {
        self.dynamic.values().filter(|v| v.handle.is_some()).count()
    }

    /// The upload of dynamic volume entity `id` (for tools and tests).
    #[must_use]
    pub fn dynamic_volume(&self, id: EntityId) -> Option<IrradianceVolumeHandle> {
        self.dynamic.get(&id).and_then(|v| v.handle)
    }

    /// Whether `OnLightChange` volume entity `id` has a relight due or under way (its
    /// lights changed since the last one began).
    #[must_use]
    pub fn relight_due(&self, id: EntityId) -> bool {
        self.dynamic.get(&id).is_some_and(|v| v.due)
    }

    /// Whether dynamic volume entity `id` captured the surfaces of every probe, so its
    /// relights run (see [`DynamicGiSettings::captures_per_frame`]).
    #[must_use]
    pub fn relight_warm(&self, id: EntityId) -> bool {
        self.dynamic.get(&id).is_some_and(|v| v.warm)
    }

    /// Whether a shown dynamic volume is still working towards its light: capturing its
    /// probes' surfaces, running a relight that is due, or blending the result in. A host
    /// that draws only when something happens keeps drawing meanwhile (see
    /// [`crate::render::SceneRenderer::settling`]), since relights advance one frame at a
    /// time.
    #[must_use]
    pub fn relighting(&self, renderer: &Renderer) -> bool {
        self.dynamic.values().any(|v| {
            let Some(handle) = v.handle else {
                return false;
            };
            v.shown.is_some()
                && !v.failed
                && (!v.warm || v.due || renderer.irradiance_volume_settling(handle))
        })
    }

    /// Load errors since the last call (each failed file is reported once).
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    /// Frees every uploaded volume.
    pub fn clear(&mut self, renderer: &mut Renderer) {
        for v in std::mem::take(&mut self.volumes).into_values() {
            if let Some(h) = v.handle {
                renderer.destroy_irradiance_volume(h);
            }
        }
        for v in std::mem::take(&mut self.dynamic).into_values() {
            if let Some(h) = v.handle {
                renderer.destroy_irradiance_volume(h);
            }
        }
        self.descs.clear();
    }

    /// Drops volumes whose file changed since it was read (they reload on next use).
    /// Returns their paths.
    pub fn reload_changed(
        &mut self,
        renderer: &mut Renderer,
        assets: &dyn AssetSource,
    ) -> Vec<String> {
        let changed: Vec<String> = self
            .volumes
            .iter()
            .filter(|(p, v)| assets.modified(p) != v.modified)
            .map(|(p, _)| p.clone())
            .collect();
        for path in &changed {
            if let Some(h) = self.volumes.remove(path).and_then(|v| v.handle) {
                renderer.destroy_irradiance_volume(h);
            }
        }
        let mut changed = changed;
        // Dynamic uploads of a changed file start over from it.
        let stale: Vec<EntityId> = self
            .dynamic
            .iter()
            .filter(|(_, v)| match &v.source {
                DynamicSource::File(path, modified) => {
                    assets.modified(path) != *modified
                        || v.surfaces_checked.is_some_and(|m| {
                            assets.modified(&core_lighting::irradiance_surfaces_path(path)) != m
                        })
                }
                DynamicSource::Unbaked(_) => false,
            })
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            if let Some(v) = self.dynamic.remove(&id) {
                if let DynamicSource::File(path, _) = &v.source {
                    changed.push(path.clone());
                }
                if let Some(h) = v.handle {
                    renderer.destroy_irradiance_volume(h);
                }
            }
        }
        changed.sort();
        changed.dedup();
        changed
    }

    /// Fills this frame's area lights and irradiance volumes from `world`, loading
    /// volume files on first use. `drawn` gives an entity's world matrix as drawn this
    /// frame.
    pub fn update(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        world: &World,
        assets: &dyn AssetSource,
        drawn: &dyn Fn(EntityId) -> Mat4,
    ) {
        self.area_lights.clear();
        for (id, light) in gather_area_lights(world) {
            if let Some(desc) = area_light_desc(&light, drawn(id)) {
                self.area_lights.push(desc);
            }
        }
        self.descs.clear();
        let volumes = gather_volumes(world);
        self.evict_unused(renderer, world);
        for v in self.dynamic.values_mut() {
            v.shown = None;
        }
        for entity in volumes {
            let handle = if entity.volume.update == GiUpdate::Static {
                let Some(path) = entity.volume.data.as_deref().filter(|p| !p.is_empty()) else {
                    continue;
                };
                self.volume(ctx, renderer, assets, path)
            } else {
                self.dynamic_upload(ctx, renderer, assets, &entity)
            };
            let Some(handle) = handle else {
                continue;
            };
            let entity = VolumeEntity {
                world: drawn(entity.id),
                ..entity
            };
            let transform = entity.box_transform();
            if !transform.is_finite() {
                continue;
            }
            let counts = renderer_counts(renderer, handle).unwrap_or([1, 1, 1]);
            if let Some(dynamic) = self.dynamic.get_mut(&entity.id) {
                dynamic.shown = Some((
                    transform,
                    entity.volume.update,
                    entity.volume.resolution_clamped(),
                    entity.volume.bounces_clamped(),
                ));
                if let Some(e) = dynamic.restore_surfaces(ctx, renderer, assets) {
                    self.errors
                        .push(format!("dynamic irradiance volume {}: {e}", entity.id));
                }
            }
            self.descs.push(IrradianceVolumeDesc {
                volume: handle,
                transform,
                blend_distance: entity.volume.blend_distance_clamped(),
                intensity: entity.volume.intensity_clamped(),
                priority: entity.volume.priority,
                normal_bias: entity.volume.normal_bias_for(entity.half_extents(), counts),
            });
        }
    }

    /// Frees the volumes no entity of `world` references any more (active or not, so
    /// switching a volume off and on does not upload it again), as soon as the last
    /// reference goes: a re-bake, an edited `data` path or a deleted volume does not
    /// keep the old probes on the GPU. Checked every frame; scenes have few volumes.
    fn evict_unused(&mut self, renderer: &mut Renderer, world: &World) {
        // Dynamic uploads belong to their entity while it stays dynamic (active or not).
        let gone: Vec<EntityId> = self
            .dynamic
            .keys()
            .filter(|id| {
                world
                    .get::<IrradianceVolume>(**id)
                    .is_none_or(|v| v.update == GiUpdate::Static)
            })
            .copied()
            .collect();
        for id in gone {
            if let Some(h) = self.dynamic.remove(&id).and_then(|v| v.handle) {
                renderer.destroy_irradiance_volume(h);
            }
        }
        if self.volumes.is_empty() && self.bad_paths.is_empty() {
            return;
        }
        let mut used = BTreeSet::new();
        let mut raw = BTreeSet::new();
        for v in world.ecs().query::<&IrradianceVolume>().iter() {
            if let Some(p) = v.data.as_deref() {
                if let Ok(key) = normalize_path(p) {
                    used.insert(key);
                } else {
                    raw.insert(p.to_owned());
                }
            }
        }
        self.bad_paths.retain(|p| raw.contains(p));
        let unused: Vec<String> = self
            .volumes
            .keys()
            .filter(|p| !used.contains(*p))
            .cloned()
            .collect();
        for path in unused {
            if let Some(h) = self.volumes.remove(&path).and_then(|v| v.handle) {
                renderer.destroy_irradiance_volume(h);
            }
        }
    }

    /// Number of volume files the cache holds (uploaded or failed).
    #[must_use]
    pub fn cached_volume_count(&self) -> usize {
        self.volumes.len()
    }

    /// The uploaded volume of file `path`, loading it on first use.
    fn volume(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        assets: &dyn AssetSource,
        path: &str,
    ) -> Option<IrradianceVolumeHandle> {
        let key = match normalize_path(path) {
            Ok(k) => k,
            Err(e) => {
                // Reported once: `take_errors` empties the list every frame.
                if self.bad_paths.insert(path.to_owned()) {
                    self.errors.push(format!("irradiance volume {path}: {e}"));
                }
                return None;
            }
        };
        if let Some(v) = self.volumes.get(&key) {
            return v.handle;
        }
        let modified = assets.modified(&key);
        let handle = match load_volume(assets, &key).and_then(|data| {
            renderer
                .create_irradiance_volume(ctx, &data)
                .map_err(|e| format!("{key}: {e}"))
        }) {
            Ok(h) => Some(h),
            Err(e) => {
                self.errors.push(format!("irradiance volume {e}"));
                None
            }
        };
        self.volumes.insert(key, CachedVolume { handle, modified });
        handle
    }
}

impl LightingCache {
    /// The own upload of dynamic volume entity `entity`, made (or made again, when its
    /// file or, unbaked, its probe counts changed) on demand.
    fn dynamic_upload(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        assets: &dyn AssetSource,
        entity: &VolumeEntity,
    ) -> Option<IrradianceVolumeHandle> {
        let wanted = match entity.volume.data.as_deref().filter(|p| !p.is_empty()) {
            Some(path) => match normalize_path(path) {
                Ok(key) => DynamicSource::File(key, None),
                Err(e) => {
                    if self.bad_paths.insert(path.to_owned()) {
                        self.errors.push(format!("irradiance volume {path}: {e}"));
                    }
                    return None;
                }
            },
            None => DynamicSource::Unbaked(entity.volume.probe_counts_clamped()),
        };
        if let Some(v) = self.dynamic.get(&entity.id) {
            let same = match (&v.source, &wanted) {
                (DynamicSource::File(a, _), DynamicSource::File(b, _)) => a == b,
                (a, b) => a == b,
            };
            if same {
                return v.handle;
            }
            if let Some(h) = v.handle {
                renderer.destroy_irradiance_volume(h);
            }
        }
        let (source, data) = match wanted {
            DynamicSource::File(key, _) => {
                let modified = assets.modified(&key);
                (
                    DynamicSource::File(key.clone(), modified),
                    load_volume(assets, &key),
                )
            }
            DynamicSource::Unbaked(counts) => (
                DynamicSource::Unbaked(counts),
                IrradianceVolumeData::new(counts).map_err(|e| e.to_string()),
            ),
        };
        let baked = matches!(source, DynamicSource::File(..));
        let mut fingerprint = None;
        let handle = match data.and_then(|d| {
            if baked {
                fingerprint = Some(d.fingerprint());
            }
            renderer
                .create_irradiance_volume(ctx, &d)
                .map_err(|e| e.to_string())
        }) {
            Ok(h) => Some(h),
            Err(e) => {
                self.errors
                    .push(format!("dynamic irradiance volume {}: {e}", entity.id));
                None
            }
        };
        self.dynamic.insert(
            entity.id,
            DynamicVolume {
                handle,
                source,
                shown: None,
                due: false,
                restart: false,
                lights: None,
                warm: false,
                failed: false,
                fingerprint,
                surfaces_checked: None,
            },
        );
        handle
    }

    /// Lights probes of this frame's dynamic volumes again within `settings`' budget and
    /// blends earlier results in (see the module docs). `frame` is what the probes see (the
    /// extracted scene and its lights), `sky` the scene's sky and ambient light. Does
    /// nothing while no dynamic volume exists.
    pub fn relight(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        frame: &FrameDesc<'_>,
        settings: &DynamicGiSettings,
        sky: &SkyKey,
    ) {
        if self.dynamic.is_empty() {
            self.last_relight = None;
            return;
        }
        let now = Instant::now();
        let dt = self
            .last_relight
            .map_or(0.0, |t| now.duration_since(t).as_secs_f32().min(0.25));
        self.last_relight = Some(now);
        // Who wants probes or surface captures this frame.
        let mut wanting: Vec<EntityId> = Vec::new();
        let mut capturing: Vec<EntityId> = Vec::new();
        for (id, v) in &mut self.dynamic {
            let (Some(_), Some((transform, update, _, _))) = (v.handle, v.shown) else {
                continue;
            };
            match update {
                GiUpdate::Static => continue,
                // Never restarted: lights changing every frame would starve it.
                GiUpdate::Realtime => v.due = true,
                GiUpdate::OnLightChange => {
                    let key = LightKey::new(frame, box_bounds(transform), sky);
                    if v.lights.as_ref() != Some(&key) {
                        // A bake is current when first seen; black probes are not.
                        let first = v.lights.is_none();
                        if !first || !v.baked() {
                            v.restart = v.due;
                            v.due = true;
                        }
                        v.lights = Some(key);
                    }
                }
            }
            // Surfaces are captured ahead of the first relight (an `OnLightChange` volume
            // is warm when its lights change), and refreshed all the time in `Realtime`.
            if !v.warm || update == GiUpdate::Realtime {
                capturing.push(*id);
            }
            if v.due {
                wanting.push(*id);
            }
        }
        let start = self.rotation;
        if !wanting.is_empty() || !capturing.is_empty() {
            self.rotation = self.rotation.wrapping_add(1);
        }
        let probes = share_budget(&wanting, settings.probes_per_frame_clamped(), start);
        let captures = share_budget(&capturing, settings.captures_per_frame_clamped(), start);
        let mut requests = Vec::new();
        let mut owners = Vec::new();
        for (id, v) in &self.dynamic {
            let probes = probes.get(id).copied().unwrap_or(0);
            let captures = captures.get(id).copied().unwrap_or(0);
            if probes == 0 && captures == 0 {
                continue;
            }
            let (Some(handle), Some((transform, update, resolution, bounces))) =
                (v.handle, v.shown)
            else {
                continue;
            };
            // The renderer caps it at the end of a pass (`step.probes`).
            requests.push(IrradianceRelightRequest {
                volume: handle,
                transform,
                probes,
                captures,
                refresh: update == GiUpdate::Realtime,
                resolution,
                bounces,
                restart: v.restart,
                skip_buried: v.baked(),
            });
            owners.push(*id);
        }
        let settling = self.dynamic.values().any(|v| {
            v.handle
                .is_some_and(|h| renderer.irradiance_volume_settling(h))
        });
        if requests.is_empty() && !settling {
            return;
        }
        let results = renderer.relight_irradiance_volumes(
            ctx,
            frame,
            &requests,
            dt,
            settings.blend_time_clamped(),
        );
        for (id, result) in owners.into_iter().zip(results) {
            let Some(v) = self.dynamic.get_mut(&id) else {
                continue;
            };
            match result {
                Ok(step) => {
                    v.restart = false;
                    v.warm = step.captured >= step.pass;
                    if step.finished && v.shown.is_some_and(|s| s.1 == GiUpdate::OnLightChange) {
                        v.due = false;
                    }
                }
                Err(e) => {
                    v.due = false;
                    v.restart = false;
                    if !v.failed {
                        v.failed = true;
                        self.errors
                            .push(format!("dynamic irradiance volume {id}: {e}"));
                    }
                }
            }
        }
    }
}

/// Splits `budget` evenly between `ids`, the rounding going to the first served (`start`
/// rotates who that is, so every volume gets it in turn). Volumes left without a share
/// are missing from the result.
fn share_budget(ids: &[EntityId], budget: u32, start: usize) -> BTreeMap<EntityId, u32> {
    let mut shares = BTreeMap::new();
    let n = ids.len() as u32;
    let mut left = budget;
    for k in 0..n {
        let share = left.div_ceil(n - k);
        if share == 0 {
            break;
        }
        left -= share;
        shares.insert(ids[(start + k as usize) % ids.len()], share);
    }
    shares
}

/// Probe counts of an uploaded volume.
fn renderer_counts(renderer: &Renderer, handle: IrradianceVolumeHandle) -> Option<[u32; 3]> {
    renderer.irradiance_volume_counts(handle)
}

/// Drives an irradiance bake of one volume entity over frames (see the module docs).
#[derive(Debug, Default)]
pub struct IrradianceBaker {
    /// The entity being baked.
    entity: Option<EntityId>,
    /// Smoothed CPU time of one cube face capture (see [`Self::faces_within`]).
    face_cost: Option<Duration>,
}

/// Most cube face captures one step takes, however cheap they are (256 probes).
pub const MAX_FACES_PER_STEP: u32 = 256 * 6;

impl IrradianceBaker {
    /// How many cube face captures (six per probe) fit in `budget`, judged by the cost of
    /// the captures so far (one before anything was measured; always at least one, so a
    /// bake progresses even when a single face costs more than the budget). Steps end
    /// between faces, so a scene whose probes cost several budgets (six renders each) still
    /// keeps each frame's step near the budget.
    #[must_use]
    pub fn faces_within(&self, budget: Duration) -> u32 {
        match self.face_cost {
            None => 1,
            Some(cost) if cost.is_zero() => MAX_FACES_PER_STEP,
            Some(cost) => {
                let n = budget.as_secs_f64() / cost.as_secs_f64();
                (n.floor() as u32).clamp(1, MAX_FACES_PER_STEP)
            }
        }
    }

    /// Records that `faces` cube face captures took `elapsed`.
    pub fn record_step(&mut self, faces: u32, elapsed: Duration) {
        if faces == 0 {
            return;
        }
        let cost = elapsed / faces;
        self.face_cost = Some(match self.face_cost {
            // Smoothed, so one slow frame does not halve the next steps.
            Some(old) => (old * 3 + cost) / 4,
            None => cost,
        });
    }

    /// The volume entity being baked.
    #[must_use]
    pub fn entity(&self) -> Option<EntityId> {
        self.entity
    }

    /// Starts baking volume entity `id` of `world` (replacing a running bake).
    pub fn start(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        world: &World,
        settings: &ember_renderer::RenderSettings,
        id: EntityId,
    ) -> Result<BakeProgress, String> {
        let entity = volume_entity(world, id)
            .ok_or_else(|| format!("entity {id} is not an active irradiance volume"))?;
        let progress = renderer
            .start_irradiance_bake(ctx, &entity.bake_settings(), settings)
            .map_err(|e| e.to_string())?;
        self.entity = Some(id);
        Ok(progress)
    }

    /// Abandons the running bake. Returns the entity it was baking.
    pub fn cancel(&mut self, renderer: &mut Renderer) -> Option<EntityId> {
        renderer.cancel_irradiance_bake();
        self.entity.take()
    }

    /// Forgets the bake once it finished or failed.
    pub fn finish(&mut self) -> Option<EntityId> {
        self.entity.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::Transform;
    use ember_core::glam::Quat;

    #[test]
    fn area_lights_face_the_entitys_negative_z_and_scale_with_it() {
        let light = AreaLight {
            width: 2.0,
            height: 1.0,
            ..AreaLight::default()
        };
        let d = area_light_desc(&light, Mat4::IDENTITY).unwrap();
        assert!((d.normal() - Vec3::NEG_Z).length() < 1e-6);
        assert_eq!((d.width, d.height), (2.0, 1.0));
        // Pointing down (rotated -90° about x) and scaled.
        let world = Mat4::from_scale_rotation_translation(
            Vec3::new(3.0, 2.0, 1.0),
            Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            Vec3::new(0.0, 4.0, 0.0),
        );
        let d = area_light_desc(&light, world).unwrap();
        assert!(
            (d.normal() - Vec3::NEG_Y).length() < 1e-5,
            "{:?}",
            d.normal()
        );
        assert!((d.width - 6.0).abs() < 1e-5 && (d.height - 2.0).abs() < 1e-5);
        assert_eq!(d.position, Vec3::new(0.0, 4.0, 0.0));
        assert!(area_light_desc(&light, Mat4::from_scale(Vec3::ZERO)).is_none());
        assert!(area_light_desc(&light, Mat4::from_scale(Vec3::NAN)).is_none());
        // Shadows are off unless asked for.
        assert!(!d.cast_shadows);
        let shadowed = AreaLight {
            cast_shadows: true,
            ..light
        };
        assert!(area_light_desc(&shadowed, world).unwrap().cast_shadows);
    }

    #[test]
    fn bake_steps_fit_their_time_budget() {
        let mut baker = IrradianceBaker::default();
        let frame = Duration::from_millis(8);
        assert_eq!(baker.faces_within(frame), 1, "nothing measured yet");
        baker.record_step(4, Duration::from_millis(8));
        assert_eq!(baker.faces_within(frame), 4);
        // A capture slower than the budget still advances one probe per step.
        baker.record_step(1, Duration::from_millis(400));
        assert_eq!(baker.faces_within(frame), 1);
        baker.record_step(0, Duration::from_secs(9));
        let mut cheap = IrradianceBaker::default();
        cheap.record_step(1, Duration::ZERO);
        assert_eq!(cheap.faces_within(frame), MAX_FACES_PER_STEP);
    }

    #[test]
    fn settings_map_with_clamping() {
        let fog = core_lighting::VolumetricFogSettings {
            enabled: true,
            density: f32::NAN,
            quality: LightingQuality::High,
            ..Default::default()
        };
        let r = volumetric_fog(&fog);
        assert!(r.enabled && r.density == 0.02);
        assert_eq!(r.quality, ember_renderer::LightingQuality::High);
        let ssr = core_lighting::ScreenSpaceReflectionSettings {
            enabled: true,
            max_roughness: 3.0,
            ..Default::default()
        };
        let r = screen_space_reflections(&ssr);
        assert!(r.enabled && r.max_roughness == 1.0);
        let gi = core_lighting::ScreenSpaceGiSettings {
            enabled: true,
            intensity: 7.0,
            quality: LightingQuality::Low,
            temporal: false,
            ..Default::default()
        };
        let r = screen_space_gi(&gi);
        assert!(r.enabled && r.intensity == 1.0 && !r.temporal && r.denoise);
        assert_eq!(r.quality, ember_renderer::LightingQuality::Low);
    }

    #[test]
    fn core_limits_match_the_renderer() {
        use ember_renderer::lighting as r;
        assert_eq!(core_lighting::MAX_PROBES_PER_AXIS, r::MAX_PROBES_PER_AXIS);
        assert_eq!(core_lighting::MAX_VOLUME_PROBES, r::MAX_VOLUME_PROBES);
        assert_eq!(
            core_lighting::BAKE_RESOLUTION_RANGE,
            r::BAKE_RESOLUTION_RANGE
        );
        assert_eq!(core_lighting::MAX_BAKE_BOUNCES, r::MAX_BAKE_BOUNCES);
        // The largest volume file fits the read limit.
        let largest = IrradianceVolumeData::new([64, 32, 32]).unwrap().to_bytes();
        assert!(largest.len() as u64 <= MAX_IRRADIANCE_FILE_BYTES);
        assert_eq!(
            MAX_IRRADIANCE_SURFACES_FILE_BYTES,
            r::MAX_SURFACE_FILE_BYTES
        );
    }

    #[test]
    fn gathering_skips_inactive_entities_and_sorts() {
        let mut world = World::new();
        let a = world.spawn_named("A");
        let b = world.spawn_named("B");
        let c = world.spawn_named("C");
        for id in [c, a, b] {
            world.insert(id, AreaLight::default()).unwrap();
            world.insert(id, IrradianceVolume::default()).unwrap();
        }
        world.insert(b, ember_core::Inactive {}).unwrap();
        world
            .insert(c, Transform::from_translation(Vec3::new(1.0, 2.0, 3.0)))
            .unwrap();
        world.update_global_transforms();
        let ids: Vec<EntityId> = gather_area_lights(&world).iter().map(|l| l.0).collect();
        assert_eq!(ids, vec![a, c]);
        let volumes = gather_volumes(&world);
        assert_eq!(volumes.iter().map(|v| v.id).collect::<Vec<_>>(), vec![a, c]);
        assert_eq!(volumes[1].world.w_axis.truncate(), Vec3::new(1.0, 2.0, 3.0));
        assert!(volume_entity(&world, b).is_none(), "inactive");
        let v = volume_entity(&world, c).unwrap();
        let s = v.bake_settings();
        assert_eq!(s.counts, [4, 2, 4]);
        assert_eq!(v.half_extents(), Vec3::new(5.0, 2.0, 5.0));
    }

    #[test]
    fn volume_files_are_validated() {
        let dir = tempfile::tempdir().unwrap();
        let assets = ember_core::assets::FsAssetSource::new(dir.path());
        let data = IrradianceVolumeData::uniform([2, 1, 2], Vec3::ONE).unwrap();
        std::fs::write(dir.path().join("a.irradiance"), data.to_bytes()).unwrap();
        std::fs::write(dir.path().join("b.irradiance"), b"junk").unwrap();
        std::fs::write(dir.path().join("c.png"), data.to_bytes()).unwrap();
        assert_eq!(load_volume(&assets, "a.irradiance").unwrap(), data);
        assert!(load_volume(&assets, "b.irradiance").is_err());
        assert!(
            load_volume(&assets, "c.png")
                .unwrap_err()
                .contains("not an irradiance")
        );
        assert!(load_volume(&assets, "../x.irradiance").is_err());
        assert!(load_volume(&assets, "missing.irradiance").is_err());
    }

    #[test]
    fn surface_files_are_validated() {
        let dir = tempfile::tempdir().unwrap();
        let assets = ember_core::assets::FsAssetSource::new(dir.path());
        let data = IrradianceSurfaceData {
            counts: [2, 1, 1],
            transform: Mat4::from_scale(Vec3::splat(2.0)),
            size: 4,
            irradiance_hash: 0x1234_5678_9abc_def0,
            probes: vec![1],
            words: (0..IrradianceSurfaceData::words_per_probe(4) as u32).collect(),
        };
        let bytes = data.to_bytes();
        std::fs::write(dir.path().join("a.surfaces"), &bytes).unwrap();
        std::fs::write(dir.path().join("b.surfaces"), &bytes[..bytes.len() - 4]).unwrap();
        assert_eq!(load_surfaces(&assets, "a.surfaces").unwrap(), data);
        assert!(load_surfaces(&assets, "b.surfaces").is_err());
        assert!(load_surfaces(&assets, "../a.surfaces").is_err());
        assert!(load_surfaces(&assets, "missing.surfaces").is_err());
    }
}
