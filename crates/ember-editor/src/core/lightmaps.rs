//! Editor side of baked lightmaps: the bake of the scene's lightmapped meshes, its status,
//! and the file it writes.
//!
//! Unlike an irradiance bake, which renders probe captures a few per frame on the host's
//! renderer, a lightmap bake is a path tracer on worker threads
//! ([`ember_runtime::render::LightmapBake`]). It needs the GPU only to start: the sky is
//! read back from the renderer's environment so the bake lights with what the scene view
//! shows. So [`EditorCore::bake_lightmaps`] queues a bake here, the host's frame loop
//! ([`crate::lighting_bake::drive`]) starts it on its renderer the next frame and hands
//! the running job back to the editor, and from then on [`EditorCore::poll_lightmap_bake`]
//! follows it every frame without the GPU.
//!
//! **Where a bake goes.** The file is the scene's own, next to it
//! (`scenes/level.lightmap`, [`lighting::default_lightmap_path`]; with a lighting scenario
//! active, `scenes/level.<scenario>.lightmap`), never the path the
//! scene's settings carry: a scene saved under another name keeps pointing at the file of
//! the scene it came from, and baking it must not overwrite that scene's lightmaps. The
//! write and the setting that points at it are one undo step that records the file's
//! previous contents, as for irradiance bakes.
//!
//! **When a bake stops.** A bake reads the edit-mode world: it is refused while playing
//! and cancelled when play starts (the bake would compete with the game for every core).
//! Loading another scene cancels it (its entity ids would be another world's). Edits made
//! while it runs are not in it: the objects moved or changed since are reported stale by
//! [`EditorCore::lightmaps_report`], and draw with the light of the volumes and sky until
//! the next bake.

use std::cell::RefCell;
use std::time::{Duration, Instant, SystemTime};

use ember_runtime::core::EntityId;
use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::lighting::{self, LIGHTMAP_EXTENSION, LightmapSettings};
use ember_runtime::render::{LightmapBake, lightmapped_entities, stale_lightmapped_in};
use ember_runtime::renderer::lightmap::LightmapData;
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid};
use crate::history::{Change, FileChange, Snapshot};

/// Where the lightmap bake stands.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LightmapBakeState {
    /// Nothing baked in this session.
    #[default]
    Idle,
    /// Waiting for a renderer to start the bake (the next frame).
    Queued,
    /// Tracing.
    Running {
        /// Meshes (draws) being baked.
        meshes: usize,
        /// Texel rows traced.
        done: u64,
        /// Texel rows in all (0 until the atlas is packed).
        total: u64,
    },
    /// The last bake finished and was saved.
    Finished {
        /// The `.lightmap` file written.
        path: String,
        /// Meshes baked.
        meshes: usize,
        /// Atlas pages.
        pages: usize,
        /// Seconds the bake took.
        seconds: f32,
    },
    /// The last bake failed.
    Failed {
        /// Why.
        message: String,
    },
    /// The last bake was cancelled.
    Cancelled,
}

impl LightmapBakeState {
    /// Whether a bake is queued or running.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Running { .. })
    }

    /// Fraction done of a queued or running bake (`None` otherwise).
    #[must_use]
    pub fn fraction(&self) -> Option<f32> {
        match self {
            Self::Queued => Some(0.0),
            Self::Running { done, total, .. } => Some(if *total == 0 {
                0.0
            } else {
                (*done as f64 / *total as f64).min(1.0) as f32
            }),
            _ => None,
        }
    }
}

/// The editor's lightmap bake (see the module docs).
#[derive(Debug, Default)]
pub struct LightmapBaker {
    state: LightmapBakeState,
    /// The running bake (dropping it cancels it).
    job: Option<LightmapBake>,
    /// The world the bake belongs to (see [`ember_runtime::core::World::generation`]).
    world_generation: u64,
    /// When the bake started.
    started: Option<Instant>,
    /// The last [`EditorCore::lightmaps_summary`] and what it was made from.
    summary: RefCell<Option<(SummaryKey, LightmapsReport)>>,
}

/// What a lightmaps report depends on: the history revision and world (edits, undo,
/// another scene), the settings, and the file's size and modification time.
type SummaryKey = (
    u64,
    u64,
    LightmapSettings,
    Option<(u64, Option<SystemTime>)>,
);

/// What the scene's lightmap file holds and which objects it no longer fits
/// (`lighting.lightmaps`, the Scene Settings section).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct LightmapsReport {
    /// The scene's lightmap settings.
    pub settings: LightmapSettings,
    /// The file the next bake writes.
    pub bake_path: String,
    /// Entities a bake covers, ascending.
    pub lightmapped: Vec<EntityId>,
    /// The file the scene loads, when it names one.
    pub path: Option<String>,
    /// Why the file cannot be used (missing, damaged).
    pub error: Option<String>,
    /// Atlas pages in the file.
    pub pages: usize,
    /// Width and height of a page in texels.
    pub page_size: u32,
    /// Meshes (draws) in the file.
    pub meshes: usize,
    /// Texels in the file.
    pub texels: u64,
    /// Size of the file in bytes.
    pub bytes: u64,
    /// Lightmapped entities the file has no up-to-date lightmap for (moved, mesh changed,
    /// newly lightmapped), ascending.
    pub stale: Vec<EntityId>,
}

impl EditorCore {
    /// Queues a bake of the scene's lightmaps (every active, visible, rigid mesh whose
    /// Mesh Renderer has Lightmapped on). Replaces a bake in progress. Returns how many
    /// entities it covers.
    pub fn bake_lightmaps(&mut self) -> EditorResult<usize> {
        if self.play.is_some() {
            return Err(invalid("stop play mode before baking lighting"));
        }
        let count = lightmapped_entities(&self.world).len();
        if count == 0 {
            return Err(invalid(
                "no mesh is lightmapped: turn on Lightmapped in the Mesh Renderer of static meshes",
            ));
        }
        self.lightmap_bake.job = None;
        self.lightmap_bake.world_generation = self.world.generation();
        self.lightmap_bake.started = None;
        self.lightmap_bake.state = LightmapBakeState::Queued;
        self.log.info(
            "lighting",
            format!(
                "baking lightmaps of {count} object{}",
                if count == 1 { "" } else { "s" }
            ),
        );
        Ok(count)
    }

    /// The lightmap bake status.
    pub fn lightmap_bake_state(&self) -> &LightmapBakeState {
        &self.lightmap_bake.state
    }

    /// Estimated time left of the running bake (`None` before it has measured enough).
    pub fn lightmap_bake_eta(&self) -> Option<Duration> {
        let LightmapBakeState::Running { done, total, .. } = self.lightmap_bake.state else {
            return None;
        };
        let started = self.lightmap_bake.started?;
        if done == 0 || total < done {
            return None;
        }
        let per_row = started.elapsed().as_secs_f64() / done as f64;
        Some(Duration::from_secs_f64(per_row * (total - done) as f64))
    }

    /// Cancels the queued or running bake. Returns `false` when nothing was baking.
    pub fn cancel_lightmap_bake(&mut self) -> bool {
        self.cancel_lightmap_bake_for("")
    }

    /// [`Self::cancel_lightmap_bake`], logging `reason` (when not empty).
    pub(crate) fn cancel_lightmap_bake_for(&mut self, reason: &str) -> bool {
        if !self.lightmap_bake.state.is_active() {
            return false;
        }
        // Dropping the job stops its threads at their next row.
        self.lightmap_bake.job = None;
        self.lightmap_bake.started = None;
        self.lightmap_bake.state = LightmapBakeState::Cancelled;
        if reason.is_empty() {
            self.log.info("lighting", "lightmap bake cancelled");
        } else {
            self.log
                .warn("lighting", format!("lightmap bake cancelled: {reason}"));
        }
        true
    }

    /// Whether the host should start the queued bake on its renderer this frame (and then
    /// hand it over with [`Self::begin_lightmap_bake`]). Cancels a bake play mode or a
    /// scene change made pointless.
    pub fn lightmap_bake_wanted(&mut self) -> bool {
        self.check_lightmap_bake();
        self.lightmap_bake.state == LightmapBakeState::Queued && self.lightmap_bake.job.is_none()
    }

    /// Takes over the bake the host started for [`Self::lightmap_bake_wanted`].
    pub fn begin_lightmap_bake(&mut self, job: LightmapBake) {
        if self.lightmap_bake.state != LightmapBakeState::Queued {
            // Cancelled in between: dropping the job stops it.
            return;
        }
        self.lightmap_bake.state = LightmapBakeState::Running {
            meshes: job.mesh_count(),
            done: 0,
            total: 0,
        };
        self.lightmap_bake.started = Some(Instant::now());
        self.lightmap_bake.job = Some(job);
    }

    /// Ends the queued or running bake with an error.
    pub fn fail_lightmap_bake(&mut self, message: String) {
        if !self.lightmap_bake.state.is_active() {
            return;
        }
        self.log
            .error("lighting", format!("baking lightmaps failed: {message}"));
        self.lightmap_bake.job = None;
        self.lightmap_bake.started = None;
        self.lightmap_bake.state = LightmapBakeState::Failed { message };
    }

    /// Follows the running bake: records its progress, and saves its result when it ends.
    /// Called every frame by the host ([`crate::lighting_bake::drive`]).
    pub fn poll_lightmap_bake(&mut self) {
        self.check_lightmap_bake();
        let Some(job) = self.lightmap_bake.job.as_mut() else {
            return;
        };
        let (done, total) = job.progress();
        let meshes = job.mesh_count();
        match job.poll() {
            None => {
                self.lightmap_bake.state = LightmapBakeState::Running {
                    meshes,
                    done,
                    total,
                };
            }
            Some(Ok(data)) => {
                self.lightmap_bake.job = None;
                // Errors are recorded in the bake status and the log.
                let _ = self.complete_lightmap_bake(&data);
            }
            Some(Err(message)) => self.fail_lightmap_bake(message),
        }
    }

    /// Cancels the bake when play mode started or another scene was loaded.
    fn check_lightmap_bake(&mut self) {
        if !self.lightmap_bake.state.is_active() {
            return;
        }
        if self.play.is_some() {
            self.cancel_lightmap_bake_for("play mode started");
        } else if self.lightmap_bake.world_generation != self.world.generation() {
            self.cancel_lightmap_bake_for("another scene was loaded");
        }
    }

    /// Saves a finished bake to the scene's lightmap file and points the scene at it (one
    /// undo step that restores the file's previous contents; see the module docs).
    /// Returns the file written.
    pub fn complete_lightmap_bake(&mut self, data: &LightmapData) -> EditorResult<String> {
        if !self.lightmap_bake.state.is_active() {
            return Err(invalid("no lightmap bake is running"));
        }
        let seconds = self
            .lightmap_bake
            .started
            .map_or(0.0, |t| t.elapsed().as_secs_f32());
        self.lightmap_bake.job = None;
        self.lightmap_bake.started = None;
        let result = if self.play.is_some() {
            Err(invalid("play mode started while baking"))
        } else {
            self.save_lightmaps(data)
        };
        match &result {
            Ok(path) => {
                self.log.info(
                    "lighting",
                    format!(
                        "baked lightmaps: {} objects, {} page(s) of {}², saved to {path} ({seconds:.1} s)",
                        data.meshes.len(),
                        data.pages.len(),
                        data.page_size
                    ),
                );
                self.lightmap_bake.state = LightmapBakeState::Finished {
                    path: path.clone(),
                    meshes: data.meshes.len(),
                    pages: data.pages.len(),
                    seconds,
                };
            }
            Err(e) => {
                self.log
                    .error("lighting", format!("saving lightmaps failed: {e}"));
                self.lightmap_bake.state = LightmapBakeState::Failed {
                    message: e.to_string(),
                };
            }
        }
        result
    }

    /// The scene's own lightmap file (see the module docs).
    fn lightmap_bake_path(&self) -> EditorResult<String> {
        let path = normalize_path(&lighting::scenario_lightmap_path(
            Some(&self.scene_path),
            self.settings.lighting_scenarios.active_name(),
        ))
        .map_err(|e| invalid(e.to_string()))?;
        debug_assert!(path.ends_with(LIGHTMAP_EXTENSION));
        Ok(path)
    }

    fn save_lightmaps(&mut self, data: &LightmapData) -> EditorResult<String> {
        let path = self.lightmap_bake_path()?;
        self.end_edit();
        let before = Snapshot::capture(&self.world, &self.settings);
        let previous = self.assets.read(&path).ok();
        let bytes = data.to_bytes();
        self.write_asset_bytes(&path, &bytes)?;
        self.settings.environment.lightmaps.data = Some(path.clone());
        let after = Snapshot::capture(&self.world, &self.settings);
        let file = FileChange {
            path: path.clone(),
            before: previous,
            after: Some(bytes),
        };
        if let Some(change) = Change::diff_with_files("Bake lightmaps", &before, &after, vec![file])
        {
            self.history.push(change);
            self.sync_dirty();
        }
        Ok(path)
    }

    /// What the scene's lightmap file holds, and which lightmapped objects it no longer
    /// fits (reads and checks the file: call it on demand, not every frame).
    pub fn lightmaps_report(&self) -> LightmapsReport {
        let settings = self.settings.environment.lightmaps.clone();
        let mut report = LightmapsReport {
            bake_path: self.lightmap_bake_path().unwrap_or_default(),
            lightmapped: lightmapped_entities(&self.world),
            path: settings.data.clone().filter(|p| !p.is_empty()),
            settings,
            ..LightmapsReport::default()
        };
        let Some(path) = report.path.clone() else {
            report.stale = report.lightmapped.clone();
            return report;
        };
        let data = normalize_path(&path)
            .map_err(|e| e.to_string())
            .and_then(|p| self.assets.read(&p).map_err(|e| e.to_string()))
            .and_then(|bytes| {
                report.bytes = bytes.len() as u64;
                LightmapData::from_bytes(&bytes).map_err(|e| e.to_string())
            });
        match data {
            Ok(data) => {
                report.pages = data.pages.len();
                report.page_size = data.page_size;
                report.meshes = data.meshes.len();
                report.texels = data.texel_count();
                report.stale = stale_lightmapped_in(&self.world, &data);
            }
            Err(e) => {
                report.error = Some(e);
                report.stale = report.lightmapped.clone();
            }
        }
        report
    }

    /// [`Self::lightmaps_report`], made again only when the scene, its settings or the file
    /// changed (what the Scene Settings section shows every frame).
    pub fn lightmaps_summary(&self) -> LightmapsReport {
        let settings = self.settings.environment.lightmaps.clone();
        let file = settings
            .data
            .as_deref()
            .and_then(|p| normalize_path(p).ok())
            .and_then(|p| std::fs::metadata(self.project_dir.join(p)).ok())
            .map(|m| (m.len(), m.modified().ok()));
        let key = (
            self.history.revision(),
            self.world.generation(),
            settings,
            file,
        );
        let mut cache = self.lightmap_bake.summary.borrow_mut();
        if let Some((k, report)) = cache.as_ref()
            && *k == key
        {
            return report.clone();
        }
        let report = self.lightmaps_report();
        *cache = Some((key, report.clone()));
        report
    }

    /// Replaces the scene's lightmap bake settings (sanitized; the file it loads is kept
    /// unless `settings.data` changes it; one undo step).
    pub fn set_lightmap_settings(&mut self, settings: LightmapSettings) -> EditorResult<()> {
        if let Some(path) = settings.data.as_deref().filter(|p| !p.is_empty()) {
            let normalized = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
            if !normalized.ends_with(LIGHTMAP_EXTENSION) {
                return Err(invalid(format!(
                    "`data` must be a {LIGHTMAP_EXTENSION} file"
                )));
            }
        }
        self.edit("Lightmap settings", move |_, s| {
            s.environment.lightmaps = settings.sanitized();
            Ok(())
        })
    }

    /// Stops the scene from loading lightmaps (the file stays; one undo step). Returns
    /// whether the scene had one.
    pub fn clear_lightmaps(&mut self) -> EditorResult<bool> {
        if self.settings.environment.lightmaps.data.is_none() {
            return Ok(false);
        }
        self.edit("Clear lightmaps", |_, s| {
            s.environment.lightmaps.data = None;
            Ok(())
        })?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use ember_runtime::core::components::MeshLightmap;
    use ember_runtime::core::{Material, MeshRenderer, Primitive, Transform};
    use ember_runtime::renderer::lightmap::LightmapData;

    use super::*;

    fn core_with_floor() -> (tempfile::TempDir, EditorCore, EntityId) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.scene_path = "scenes/level.scene.ron".into();
        let floor = core.world.spawn_named("Floor");
        core.world
            .insert(
                floor,
                MeshRenderer {
                    lightmap: MeshLightmap {
                        enabled: true,
                        scale: 1.0,
                    },
                    ..MeshRenderer::primitive(Primitive::Plane, Material::default())
                },
            )
            .unwrap();
        core.world.insert(floor, Transform::default()).unwrap();
        core.world.update_global_transforms();
        (dir, core, floor)
    }

    fn empty_bake() -> LightmapData {
        LightmapData {
            page_size: 64,
            pages: Vec::new(),
            meshes: Vec::new(),
        }
    }

    #[test]
    fn bakes_need_lightmapped_meshes_and_the_edit_mode() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let e = core.bake_lightmaps().unwrap_err();
        assert!(e.to_string().contains("Lightmapped"), "{e}");
        assert!(!core.lightmap_bake_wanted());

        let (_dir, mut core, _) = core_with_floor();
        assert_eq!(core.bake_lightmaps().unwrap(), 1);
        assert_eq!(core.lightmap_bake_state(), &LightmapBakeState::Queued);
        assert_eq!(core.lightmap_bake_state().fraction(), Some(0.0));
        assert!(core.lightmap_bake_wanted());
        assert!(core.cancel_lightmap_bake());
        assert_eq!(core.lightmap_bake_state(), &LightmapBakeState::Cancelled);
        assert!(!core.cancel_lightmap_bake(), "nothing left to cancel");
        assert!(!core.lightmap_bake_wanted());

        core.fail_lightmap_bake("ignored: nothing runs".into());
        assert_eq!(core.lightmap_bake_state(), &LightmapBakeState::Cancelled);
        core.bake_lightmaps().unwrap();
        core.fail_lightmap_bake("no GPU".into());
        assert_eq!(
            core.lightmap_bake_state(),
            &LightmapBakeState::Failed {
                message: "no GPU".into()
            }
        );
    }

    #[test]
    fn a_new_scene_cancels_the_bake() {
        let (_dir, mut core, _) = core_with_floor();
        core.bake_lightmaps().unwrap();
        core.new_scene("scenes/other.scene.ron", "Other").unwrap();
        assert!(!core.lightmap_bake_wanted());
        assert_eq!(core.lightmap_bake_state(), &LightmapBakeState::Cancelled);
    }

    #[test]
    fn finished_bakes_save_next_to_the_scene_as_one_undo_step() {
        let (dir, mut core, floor) = core_with_floor();
        assert!(
            core.complete_lightmap_bake(&empty_bake()).is_err(),
            "no bake is running"
        );
        // Another scene's file the settings point at (a scene saved under a new name).
        core.settings.environment.lightmaps.data = Some("scenes/other.lightmap".into());
        core.bake_lightmaps().unwrap();
        let path = core.complete_lightmap_bake(&empty_bake()).unwrap();
        assert_eq!(path, "scenes/level.lightmap");
        assert!(dir.path().join(&path).is_file());
        assert!(!dir.path().join("scenes/other.lightmap").exists());
        assert_eq!(
            core.settings.environment.lightmaps.data.as_deref(),
            Some(path.as_str())
        );
        assert!(matches!(
            core.lightmap_bake_state(),
            LightmapBakeState::Finished {
                meshes: 0,
                pages: 0,
                ..
            }
        ));

        // The report reads the file: the floor is not in it, so it is stale.
        let report = core.lightmaps_report();
        assert_eq!(report.path.as_deref(), Some(path.as_str()));
        assert_eq!(report.error, None);
        assert_eq!(report.page_size, 64);
        assert_eq!(report.lightmapped, vec![floor]);
        assert_eq!(report.stale, vec![floor]);
        assert_eq!(report.bake_path, path);

        core.undo().unwrap();
        assert_eq!(
            core.settings.environment.lightmaps.data.as_deref(),
            Some("scenes/other.lightmap")
        );
        assert!(
            !dir.path().join(&path).exists(),
            "undo removes the file the bake created"
        );
        let report = core.lightmaps_report();
        assert!(report.error.is_some(), "the other file does not exist");
        assert_eq!(report.stale, vec![floor]);
    }

    #[test]
    fn play_mode_cancels_the_bake() {
        let (_dir, mut core, _) = core_with_floor();
        core.bake_lightmaps().unwrap();
        core.start_play().unwrap();
        assert_eq!(core.lightmap_bake_state(), &LightmapBakeState::Cancelled);
        assert!(core.bake_lightmaps().is_err(), "refused while playing");
        core.stop_play();
        core.bake_lightmaps().unwrap();
        core.start_play().unwrap();
        assert!(!core.lightmap_bake_wanted());
    }

    #[test]
    fn settings_and_clearing_are_undoable() {
        let (_dir, mut core, _) = core_with_floor();
        assert!(!core.clear_lightmaps().unwrap(), "nothing to clear");
        let wanted = LightmapSettings {
            data: Some("scenes/level.lightmap".into()),
            texels_per_meter: 1.0e9,
            page_size: 1000,
            ..LightmapSettings::default()
        };
        core.set_lightmap_settings(wanted.clone()).unwrap();
        let set = &core.settings.environment.lightmaps;
        assert_eq!(*set, wanted.sanitized());
        assert!(set.page_size.is_power_of_two());
        assert!(core.clear_lightmaps().unwrap());
        assert_eq!(core.settings.environment.lightmaps.data, None);
        core.undo().unwrap();
        assert_eq!(
            core.settings.environment.lightmaps.data.as_deref(),
            Some("scenes/level.lightmap")
        );
        for bad in ["../outside.lightmap", "scenes/level.png"] {
            let e = core
                .set_lightmap_settings(LightmapSettings {
                    data: Some(bad.into()),
                    ..LightmapSettings::default()
                })
                .unwrap_err();
            assert!(!e.to_string().is_empty());
        }
    }
}
