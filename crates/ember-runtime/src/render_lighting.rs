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
use std::time::{Duration, SystemTime};

use ember_core::assets::{AssetSource, normalize_path};
use ember_core::glam::{Mat4, Vec3};
use ember_core::lighting::{
    self as core_lighting, AreaLight, AreaLightShape, IrradianceVolume, LightingQuality,
    MAX_IRRADIANCE_FILE_BYTES,
};
use ember_core::{EntityId, GlobalTransform, World, world::Uid};
use ember_renderer::{
    AreaLightDesc, BakeProgress, GpuContext, IrradianceBakeSettings, IrradianceVolumeData,
    IrradianceVolumeDesc, IrradianceVolumeHandle, Renderer,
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

/// An uploaded (or failed) volume file.
#[derive(Debug)]
struct CachedVolume {
    /// `None` when loading failed (retried once the file changes).
    handle: Option<IrradianceVolumeHandle>,
    modified: Option<SystemTime>,
}

/// Baked irradiance volumes and area lights of the shown world (see the module docs).
#[derive(Debug, Default)]
pub struct LightingCache {
    volumes: BTreeMap<String, CachedVolume>,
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
        for entity in volumes {
            let Some(path) = entity.volume.data.as_deref().filter(|p| !p.is_empty()) else {
                continue;
            };
            let Some(handle) = self.volume(ctx, renderer, assets, path) else {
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
}
