//! Scene-side glue of the stylised and lens rendering features: maps stylised materials and
//! camera depth of field onto the renderer, keeps reflection probe captures in sync with
//! their entities, and resolves post-process volumes into the view's color grading.
//!
//! Reflection probes are captured by the renderer from the extracted frame (the same draws
//! and lights the view renders, so the view camera's culling and level-of-detail choices
//! apply to the capture too). A capture stays on the GPU but still costs six small frames
//! of rendering plus the filtering, so [`ProbeCache`] decides when one is due: when a probe
//! first appears (scene load), when it moves or its resolution changes, when a different
//! world is shown, and when a bake is requested explicitly (after editing the surroundings:
//! *Bake Reflection Probes* in the editor, `render.bake_probes` over RPC). Live views
//! ([`CaptureMode::Live`]) capture at most [`MAX_CAPTURES_PER_FRAME`] probe per frame and
//! recapture a moving probe at most every [`RECAPTURE_INTERVAL`], so a scene with many
//! probes or a probe dragged in the editor spreads its captures over frames instead of
//! hitching. Offscreen renders (screenshots, [`CaptureMode::Immediate`]) capture everything
//! that is due before drawing, so they never show a stale probe. Probes are meant to stay
//! where they are at run time; captures do not follow other scene changes on their own,
//! which would re-render the scene six times whenever anything moves.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use ember_core::glam::{Mat4, Vec3};
use ember_core::lookdev::ColorGradingSettings;
use ember_core::render_features::{
    self, DepthOfField, DofQuality, PostProcessVolume, ReflectionProbe, StylizedShading,
};
use ember_core::{EntityId, GlobalTransform, World, world::Uid};
use ember_renderer::{
    DepthOfFieldSettings, FrameDesc, GpuContext, ProbeHandle, ReflectionProbeDesc, Renderer,
};

/// Shortest interval between two captures of a probe that keeps moving.
pub const RECAPTURE_INTERVAL: Duration = Duration::from_millis(300);
/// Most probe captures per live frame (the rest follow on the next frames).
pub const MAX_CAPTURES_PER_FRAME: usize = 1;

/// How [`ProbeCache::update`] schedules captures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    /// A live view: at most [`MAX_CAPTURES_PER_FRAME`] captures, moving probes throttled
    /// to one capture per [`RECAPTURE_INTERVAL`].
    Live,
    /// An offscreen render (screenshot): every due capture now, unthrottled.
    Immediate,
}
/// Movement below this distance does not trigger a recapture (world units).
const MOVE_EPSILON: f32 = 1e-3;

/// The renderer's stylised shading for a material's.
#[must_use]
pub fn stylized(s: &StylizedShading) -> ember_renderer::StylizedShading {
    let s = s.sanitized();
    ember_renderer::StylizedShading {
        toon_bands: s.toon_bands,
        band_smoothness: s.band_smoothness,
        toon_specular: s.toon_specular,
        rim_color: s.rim_color,
        rim_strength: s.rim_strength,
        rim_power: s.rim_power,
        outline_width: s.outline_width,
        outline_color: s.outline_color,
    }
}

/// The renderer's depth of field for a camera's (`None` when disabled).
#[must_use]
pub fn depth_of_field(d: &DepthOfField) -> Option<DepthOfFieldSettings> {
    d.enabled.then_some(DepthOfFieldSettings {
        enabled: true,
        focus_distance: d.focus_distance,
        f_stop: d.f_stop,
        max_blur: d.max_blur,
        quality: match d.quality {
            DofQuality::Low => ember_renderer::DofQuality::Low,
            DofQuality::Medium => ember_renderer::DofQuality::Medium,
            DofQuality::High => ember_renderer::DofQuality::High,
        },
    })
}

/// Active post-process volumes as `(priority, entity order key, volume, world matrix)`.
#[must_use]
pub fn gather_volumes(world: &World) -> Vec<(i32, u64, PostProcessVolume, Mat4)> {
    let mut volumes: Vec<_> = world
        .ecs()
        .query::<(&Uid, &PostProcessVolume, Option<&GlobalTransform>)>()
        .iter()
        .map(|(u, v, g)| {
            (
                v.priority,
                u.0.0,
                *v,
                g.map_or(Mat4::IDENTITY, GlobalTransform::matrix),
            )
        })
        .collect();
    // Most scenes have no volume: skip the activation scan for them.
    if volumes.is_empty() {
        return volumes;
    }
    let inactive = world.inactive_entities();
    volumes.retain(|(_, id, _, _)| !inactive.contains(&EntityId(*id)));
    volumes.sort_by_key(|(priority, id, _, _)| (*priority, *id));
    volumes
}

/// The grading at `point`: `base` blended through the world's post-process volumes, or
/// `None` when no volume reaches the point.
#[must_use]
pub fn volume_grading(
    world: &World,
    base: &ColorGradingSettings,
    point: Vec3,
) -> Option<ColorGradingSettings> {
    let volumes = gather_volumes(world);
    if volumes.is_empty() {
        return None;
    }
    render_features::resolve_post_volumes(base, &volumes, point)
}

/// An active probe entity of the world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProbeEntity {
    /// The entity.
    pub id: EntityId,
    /// Its component.
    pub probe: ReflectionProbe,
    /// Its world matrix.
    pub world: Mat4,
}

impl ProbeEntity {
    /// Capture position (the entity's world position).
    #[must_use]
    pub fn position(&self) -> Vec3 {
        self.world.w_axis.truncate()
    }

    /// Unit box `[-1, 1]³` → world: the entity's matrix scaled by half the probe size.
    #[must_use]
    pub fn box_transform(&self) -> Mat4 {
        self.world * Mat4::from_scale(self.probe.size_clamped() * 0.5)
    }
}

/// Active reflection probe entities in ascending id order.
#[must_use]
pub fn gather_probes(world: &World) -> Vec<ProbeEntity> {
    let mut probes: Vec<ProbeEntity> = world
        .ecs()
        .query::<(&Uid, &ReflectionProbe, Option<&GlobalTransform>)>()
        .iter()
        .map(|(u, p, g)| ProbeEntity {
            id: u.0,
            probe: *p,
            world: g.map_or(Mat4::IDENTITY, GlobalTransform::matrix),
        })
        .filter(|p| p.world.is_finite())
        .collect();
    // Most scenes have no probe: skip the activation scan for them.
    if probes.is_empty() {
        return probes;
    }
    let inactive = world.inactive_entities();
    probes.retain(|p| !inactive.contains(&p.id));
    probes.sort_by_key(|p| p.id);
    probes
}

/// A captured (or failed) probe.
#[derive(Clone, Copy, Debug)]
struct CachedProbe {
    /// `None` when the capture failed (not retried until the probe changes or a bake).
    handle: Option<ProbeHandle>,
    position: Vec3,
    resolution: u32,
    captured: Instant,
}

/// What a probe needs this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeAction {
    /// Use the existing capture.
    Keep,
    /// Capture now.
    Capture,
    /// Changed, but captured too recently: keep the old capture for now.
    Wait,
}

/// Decides whether a cached probe at `(position, resolution)` captured at `captured`
/// must be recaptured for an entity now at `(new_position, new_resolution)`. With
/// `throttle`, a changed probe captured less than [`RECAPTURE_INTERVAL`] ago waits.
#[must_use]
pub fn probe_action(
    cached: Option<(Vec3, u32, Instant)>,
    new_position: Vec3,
    new_resolution: u32,
    now: Instant,
    bake: bool,
    throttle: bool,
) -> ProbeAction {
    let Some((position, resolution, captured)) = cached else {
        return ProbeAction::Capture;
    };
    if bake {
        return ProbeAction::Capture;
    }
    let changed = position.distance(new_position) > MOVE_EPSILON || resolution != new_resolution;
    if !changed {
        ProbeAction::Keep
    } else if !throttle || now.duration_since(captured) >= RECAPTURE_INTERVAL {
        ProbeAction::Capture
    } else {
        ProbeAction::Wait
    }
}

/// Reflection probe captures by entity, kept in sync with the world.
#[derive(Debug, Default)]
pub struct ProbeCache {
    probes: BTreeMap<EntityId, CachedProbe>,
    world_generation: Option<u64>,
    /// A bake was requested: the next update queues every probe for a recapture.
    bake_pending: bool,
    /// Probes of the current bake still to recapture (a bake of more than
    /// [`MAX_CAPTURES_PER_FRAME`] probes spreads over several frames).
    bake_queue: BTreeSet<EntityId>,
    /// This frame's probe volumes for the renderer.
    descs: Vec<ReflectionProbeDesc>,
    /// Probe captures that failed since the last [`Self::take_errors`].
    errors: Vec<String>,
    /// The host's bake request count last seen (see [`Self::sync_bake_generation`]).
    bake_generation: Option<u64>,
}

impl ProbeCache {
    /// Recaptures every probe on the next update.
    pub fn request_bake(&mut self) {
        self.bake_pending = true;
    }

    /// Requests a bake when the host's bake count `generation` changed since the last
    /// call (the first call only records it).
    pub fn sync_bake_generation(&mut self, generation: u64) {
        if self.bake_generation.is_some_and(|g| g != generation) {
            self.bake_pending = true;
        }
        self.bake_generation = Some(generation);
    }

    /// Whether a bake is requested or still in progress.
    #[must_use]
    pub fn bake_pending(&self) -> bool {
        self.bake_pending || !self.bake_queue.is_empty()
    }

    /// Where the current capture of probe `id` was taken (`None` before its first
    /// capture or after a failed one).
    #[must_use]
    pub fn capture_position(&self, id: EntityId) -> Option<Vec3> {
        self.probes
            .get(&id)
            .filter(|p| p.handle.is_some())
            .map(|p| p.position)
    }

    /// Number of probes with a capture.
    #[must_use]
    pub fn captured_count(&self) -> usize {
        self.probes.values().filter(|p| p.handle.is_some()).count()
    }

    /// This frame's probe volumes.
    #[must_use]
    pub fn descs(&self) -> &[ReflectionProbeDesc] {
        &self.descs
    }

    /// Capture errors since the last call.
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    /// Frees every capture.
    pub fn clear(&mut self, renderer: &mut Renderer) {
        for p in std::mem::take(&mut self.probes).into_values() {
            if let Some(h) = p.handle {
                renderer.destroy_reflection_probe(h);
            }
        }
        self.descs.clear();
        self.bake_queue.clear();
    }

    /// Captures what is due (see the module docs) using `frame` (the extracted view; its
    /// camera only provides the far plane) and fills this frame's probe volumes. `mode`
    /// budgets and throttles live views; screenshots capture everything due.
    pub fn update(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        world: &World,
        frame: &FrameDesc<'_>,
        mode: CaptureMode,
    ) {
        if self.world_generation != Some(world.generation()) {
            self.world_generation = Some(world.generation());
            self.clear(renderer);
        }
        let entities = gather_probes(world);
        // Forget probes whose entity is gone or inactive.
        let stale: Vec<EntityId> = self
            .probes
            .keys()
            .filter(|id| entities.binary_search_by_key(*id, |p| p.id).is_err())
            .copied()
            .collect();
        for id in stale {
            if let Some(h) = self.probes.remove(&id).and_then(|p| p.handle) {
                renderer.destroy_reflection_probe(h);
            }
        }
        let now = Instant::now();
        if std::mem::take(&mut self.bake_pending) {
            self.bake_queue = entities.iter().map(|e| e.id).collect();
        } else {
            self.bake_queue
                .retain(|id| entities.binary_search_by_key(id, |p| p.id).is_ok());
        }
        let budget = match mode {
            CaptureMode::Live => MAX_CAPTURES_PER_FRAME,
            CaptureMode::Immediate => usize::MAX,
        };
        let mut captures = 0;
        for entity in &entities {
            let position = entity.position();
            let resolution = entity.probe.resolution_clamped();
            let cached = self.probes.get(&entity.id).copied();
            let action = probe_action(
                cached.map(|c| (c.position, c.resolution, c.captured)),
                position,
                resolution,
                now,
                self.bake_queue.contains(&entity.id),
                mode == CaptureMode::Live,
            );
            if action != ProbeAction::Capture || captures >= budget {
                // Over the per-frame budget: first captures and the bake queue continue on
                // the next frames.
                continue;
            }
            captures += 1;
            self.bake_queue.remove(&entity.id);
            let handle = match renderer.capture_reflection_probe(ctx, frame, position, resolution) {
                Ok(h) => Some(h),
                Err(e) => {
                    self.errors
                        .push(format!("reflection probe {}: {e}", entity.id));
                    None
                }
            };
            if let Some(old) = cached.and_then(|c| c.handle) {
                renderer.destroy_reflection_probe(old);
            }
            self.probes.insert(
                entity.id,
                CachedProbe {
                    handle,
                    position,
                    resolution,
                    captured: now,
                },
            );
        }
        self.descs.clear();
        for entity in &entities {
            let Some(cached) = self.probes.get(&entity.id) else {
                continue;
            };
            let Some(handle) = cached.handle else {
                continue;
            };
            let p = &entity.probe;
            self.descs.push(ReflectionProbeDesc {
                probe: handle,
                transform: entity.box_transform(),
                capture_position: cached.position,
                box_projection: p.box_projection,
                blend_distance: p.blend_distance,
                intensity: p.intensity,
                priority: p.priority,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use ember_core::Transform;
    use ember_core::glam::Quat;

    use super::*;

    #[test]
    fn stylized_and_dof_mapping() {
        let s = stylized(&StylizedShading {
            toon_bands: 99,
            outline_width: f32::NAN,
            rim_strength: 2.0,
            ..StylizedShading::default()
        });
        assert_eq!(s.toon_bands, render_features::MAX_TOON_BANDS);
        assert_eq!(s.outline_width, 0.0);
        assert_eq!(s.rim_strength, 2.0);
        assert!(depth_of_field(&DepthOfField::default()).is_none());
        let d = depth_of_field(&DepthOfField {
            enabled: true,
            focus_distance: 3.0,
            quality: DofQuality::High,
            ..DepthOfField::default()
        })
        .unwrap();
        assert!(d.enabled);
        assert_eq!(d.focus_distance, 3.0);
        assert_eq!(d.quality, ember_renderer::DofQuality::High);
    }

    #[test]
    fn bake_generations_request_bakes_on_change_only() {
        let mut cache = ProbeCache::default();
        cache.sync_bake_generation(5);
        assert!(!cache.bake_pending(), "the first sighting only records");
        cache.sync_bake_generation(5);
        assert!(!cache.bake_pending());
        cache.sync_bake_generation(6);
        assert!(cache.bake_pending());
    }

    #[test]
    fn probe_actions() {
        let t0 = Instant::now();
        let later = t0 + RECAPTURE_INTERVAL;
        let soon = t0 + RECAPTURE_INTERVAL / 3;
        let cached = Some((Vec3::ZERO, 128, t0));
        assert_eq!(
            probe_action(None, Vec3::ZERO, 128, t0, false, true),
            ProbeAction::Capture
        );
        assert_eq!(
            probe_action(cached, Vec3::ZERO, 128, later, false, true),
            ProbeAction::Keep
        );
        assert_eq!(
            probe_action(cached, Vec3::ZERO, 128, soon, true, true),
            ProbeAction::Capture,
            "a bake always recaptures"
        );
        assert_eq!(
            probe_action(cached, Vec3::X, 128, soon, false, true),
            ProbeAction::Wait
        );
        assert_eq!(
            probe_action(cached, Vec3::X, 128, soon, false, false),
            ProbeAction::Capture,
            "screenshots are not throttled"
        );
        assert_eq!(
            probe_action(cached, Vec3::X, 128, later, false, true),
            ProbeAction::Capture
        );
        assert_eq!(
            probe_action(cached, Vec3::ZERO, 64, later, false, true),
            ProbeAction::Capture
        );
        assert_eq!(
            probe_action(cached, Vec3::splat(1e-4), 128, later, false, false),
            ProbeAction::Keep
        );
    }

    #[test]
    fn probes_and_volumes_are_gathered_in_id_order_and_honour_activation() {
        let mut world = World::new();
        let (a, b, c) = (world.spawn(), world.spawn(), world.spawn());
        world
            .insert(
                b,
                Transform {
                    translation: Vec3::new(1.0, 2.0, 3.0),
                    rotation: Quat::IDENTITY,
                    scale: Vec3::splat(2.0),
                },
            )
            .unwrap();
        for id in [a, b, c] {
            world.insert(id, ReflectionProbe::default()).unwrap();
            world
                .insert(
                    id,
                    PostProcessVolume {
                        global: true,
                        weight: 0.5,
                        grading: ColorGradingSettings {
                            saturation: 0.0,
                            ..ColorGradingSettings::default()
                        },
                        overrides: render_features::GradingOverrides {
                            saturation: true,
                            ..Default::default()
                        },
                        ..PostProcessVolume::default()
                    },
                )
                .unwrap();
        }
        world.set_active(c, false).unwrap();
        world.update_global_transforms();
        let probes = gather_probes(&world);
        assert_eq!(probes.iter().map(|p| p.id).collect::<Vec<_>>(), vec![a, b]);
        assert_eq!(probes[1].position(), Vec3::new(1.0, 2.0, 3.0));
        // Default size 10 at scale 2: half extents 10 in world space.
        let corner = probes[1].box_transform().transform_point3(Vec3::ONE);
        assert_eq!(corner, Vec3::new(11.0, 12.0, 13.0));
        assert_eq!(gather_volumes(&world).len(), 2);
        // Two global half-weight volumes: saturation 1 → 0.5 → 0.25.
        let g = volume_grading(&world, &ColorGradingSettings::default(), Vec3::ZERO).unwrap();
        assert!((g.saturation - 0.25).abs() < 1e-6, "{}", g.saturation);
        assert!(
            volume_grading(&World::new(), &ColorGradingSettings::default(), Vec3::ZERO).is_none()
        );
    }
}
