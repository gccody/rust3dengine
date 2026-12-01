//! [`EditorCore`]: the editor's state and operations, shared by the GUI, the
//! headless mode and the JSON-RPC server. Nothing in here depends on a
//! window, so every editor feature is testable and scriptable.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource, normalize_path};
use ember_runtime::core::project::{ProjectManifest, create_project};
use ember_runtime::core::scene::{Prefab, SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, Name, Transform, World};
use ember_runtime::export::{ExportOptions, ExportReport, export_game};
use ember_runtime::{EngineLog, ScriptDiagnostic, ScriptRuntime, Simulation};

use crate::camera::EditorCamera;
use crate::history::{Change, History, Snapshot};

/// Errors from editor operations (reported to users and RPC clients).
#[derive(Debug, thiserror::Error)]
pub enum EditorError {
    /// Bad input from the caller.
    #[error("{0}")]
    Invalid(String),
    /// Filesystem failure.
    #[error("{0}")]
    Io(String),
    /// Operation not allowed in the current mode.
    #[error("{0}")]
    State(String),
    /// Script compilation failed.
    #[error("script has {} error(s)", .0.len())]
    Script(Vec<ScriptDiagnostic>),
}

/// Result alias for editor operations.
pub type EditorResult<T> = Result<T, EditorError>;

fn invalid(msg: impl Into<String>) -> EditorError {
    EditorError::Invalid(msg.into())
}

/// Play-mode state.
#[derive(Debug)]
pub struct PlayState {
    /// The running game.
    pub sim: Simulation,
    /// Paused games do not advance in real time (but can be stepped).
    pub paused: bool,
}

/// The editor model.
pub struct EditorCore {
    /// Project root directory.
    pub project_dir: PathBuf,
    /// Project manifest.
    pub manifest: ProjectManifest,
    /// Project asset source.
    pub assets: Arc<FsAssetSource>,
    /// Path of the open scene (project-relative).
    pub scene_path: String,
    /// Scene display name.
    pub scene_name: String,
    /// The edited world.
    pub world: World,
    /// The edited scene settings.
    pub settings: SceneSettings,
    /// Selected entity.
    pub selection: Option<EntityId>,
    /// Undo/redo history.
    pub history: History,
    /// Unsaved changes?
    pub dirty: bool,
    /// Running game, if in play mode.
    pub play: Option<PlayState>,
    /// Editor log (play-mode logs are merged in).
    pub log: EngineLog,
    /// Viewport camera (also used for `camera: "editor"` screenshots).
    pub editor_camera: EditorCamera,
    checker: ScriptRuntime,
    /// Exports per script path, keyed by a hash of the source text.
    export_cache:
        std::cell::RefCell<std::collections::HashMap<String, (u64, Vec<spark::ExportInfo>)>>,
    pending: Option<(String, Snapshot)>,
    play_log_seq: u64,
    audio_enabled: bool,
}

impl std::fmt::Debug for EditorCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditorCore")
            .field("project_dir", &self.project_dir)
            .field("scene_path", &self.scene_path)
            .field("entities", &self.world.len())
            .field("playing", &self.play.is_some())
            .finish_non_exhaustive()
    }
}

impl EditorCore {
    /// Opens a project directory (creating a new project there if
    /// `create_if_missing` and it has no manifest).
    pub fn open(project_dir: &Path, create_if_missing: bool) -> EditorResult<Self> {
        let manifest = match ProjectManifest::load(project_dir) {
            Ok(m) => m,
            Err(_) if create_if_missing => {
                let name = project_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("New Game")
                    .to_string();
                create_project(project_dir, &name).map_err(|e| EditorError::Io(e.to_string()))?
            }
            Err(e) => return Err(EditorError::Io(e.to_string())),
        };
        let assets = Arc::new(FsAssetSource::new(project_dir));
        let checker = ScriptRuntime::new(manifest.simulation.script_instruction_budget)
            .map_err(EditorError::State)?;
        let mut core = Self {
            project_dir: project_dir.to_path_buf(),
            assets,
            scene_path: manifest.startup_scene.clone(),
            scene_name: String::new(),
            world: World::new(),
            settings: SceneSettings::default(),
            selection: None,
            history: History::new(256),
            dirty: false,
            play: None,
            log: EngineLog::default(),
            editor_camera: EditorCamera::default(),
            checker,
            export_cache: Default::default(),
            pending: None,
            play_log_seq: 0,
            audio_enabled: true,
            manifest,
        };
        let startup = core.manifest.startup_scene.clone();
        if core.assets.exists(&startup) {
            core.open_scene(&startup)?;
        } else {
            core.log.warn(
                "editor",
                format!("startup scene `{startup}` not found; created an empty scene"),
            );
            core.scene_name = "Main".into();
        }
        Ok(core)
    }

    /// Disables audio output for play mode (headless servers, tests).
    pub fn set_audio_enabled(&mut self, enabled: bool) {
        self.audio_enabled = enabled;
    }

    // ------------------------------------------------------------ scenes

    /// Loads a scene, replacing the edited world (stops play mode).
    pub fn open_scene(&mut self, path: &str) -> EditorResult<()> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        let text = self
            .assets
            .read_string(&path)
            .map_err(|e| EditorError::Io(e.to_string()))?;
        let scene = SceneFile::from_ron(&text).map_err(|e| invalid(format!("{path}: {e}")))?;
        self.stop_play();
        self.world = scene.to_world().map_err(|e| invalid(e.to_string()))?;
        self.settings = scene.settings.clone();
        self.scene_name = scene.name.clone();
        self.scene_path = path.clone();
        self.selection = None;
        self.history.clear();
        self.dirty = false;
        self.log.info("editor", format!("opened scene {path}"));
        Ok(())
    }

    /// Replaces the edited world with an empty scene at `path` (not saved yet).
    pub fn new_scene(&mut self, path: &str, name: &str) -> EditorResult<()> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        self.stop_play();
        self.world = World::new();
        self.settings = SceneSettings::default();
        self.scene_name = name.to_string();
        self.scene_path = path;
        self.selection = None;
        self.history.clear();
        self.dirty = true;
        Ok(())
    }

    /// The edited scene as a document.
    pub fn scene_file(&self) -> SceneFile {
        SceneFile::from_world(&self.world, self.scene_name.clone(), self.settings.clone())
    }

    /// Saves the edited scene (to `path`, or the current scene path).
    pub fn save_scene(&mut self, path: Option<&str>) -> EditorResult<String> {
        let path = match path {
            Some(p) => normalize_path(p).map_err(|e| invalid(e.to_string()))?,
            None => self.scene_path.clone(),
        };
        let text = self
            .scene_file()
            .to_ron()
            .map_err(|e| invalid(e.to_string()))?;
        self.write_asset_text(&path, &text)?;
        self.scene_path = path.clone();
        self.dirty = false;
        self.log.info("editor", format!("saved scene {path}"));
        Ok(path)
    }

    // ------------------------------------------------------------ editing

    /// The world shown to users and queried by RPC: the running game in
    /// play mode, else the edited scene.
    pub fn active_world(&self) -> &World {
        match &self.play {
            Some(p) => &p.sim.state.world,
            None => &self.world,
        }
    }

    /// Mutable access to the active world. Play-mode edits are not undoable
    /// and are discarded when play stops.
    pub fn active_world_mut(&mut self) -> &mut World {
        match &mut self.play {
            Some(p) => &mut p.sim.state.world,
            None => &mut self.world,
        }
    }

    /// Applies an edit to the active world. In edit mode the change is
    /// recorded for undo and marks the scene dirty.
    pub fn edit<T>(
        &mut self,
        label: &str,
        f: impl FnOnce(&mut World, &mut SceneSettings) -> EditorResult<T>,
    ) -> EditorResult<T> {
        let recording = self.play.is_none();
        let (world, settings) = match &mut self.play {
            Some(play) => (&mut play.sim.state.world, &mut play.sim.state.settings),
            None => (&mut self.world, &mut self.settings),
        };
        let before = Snapshot::capture(world, settings);
        let result = f(world, settings);
        let after = Snapshot::capture(world, settings);
        let change = Change::diff(label, &before, &after);
        match (&result, change) {
            // A failed edit must not leave half-applied changes behind.
            (Err(_), Some(change)) => change.revert(world, settings),
            (Ok(_), Some(change)) if recording => {
                self.history.push(change);
                self.dirty = true;
            }
            _ => {}
        }
        world.update_global_transforms();
        if let Some(sel) = self.selection
            && !self.active_world().contains(sel)
        {
            self.selection = None;
        }
        result
    }

    /// Starts a long edit (e.g. a gizmo drag); [`EditorCore::end_edit`]
    /// records everything that changed in between as a single undo step.
    pub fn begin_edit(&mut self, label: &str) {
        if self.play.is_none() && self.pending.is_none() {
            self.pending = Some((
                label.to_string(),
                Snapshot::capture(&self.world, &self.settings),
            ));
        }
    }

    /// Finishes a long edit started with [`EditorCore::begin_edit`].
    pub fn end_edit(&mut self) {
        if let Some((label, before)) = self.pending.take() {
            let after = Snapshot::capture(&self.world, &self.settings);
            if let Some(change) = Change::diff(label, &before, &after) {
                self.history.push(change);
                self.dirty = true;
            }
        }
    }

    /// Is a long edit in progress?
    pub fn is_editing(&self) -> bool {
        self.pending.is_some()
    }

    /// Undoes the last edit.
    pub fn undo(&mut self) -> EditorResult<Option<String>> {
        if self.play.is_some() {
            return Err(EditorError::State(
                "undo is unavailable in play mode".into(),
            ));
        }
        self.end_edit();
        let label = self.history.undo(&mut self.world, &mut self.settings);
        if label.is_some() {
            self.dirty = true;
        }
        Ok(label)
    }

    /// Redoes the last undone edit.
    pub fn redo(&mut self) -> EditorResult<Option<String>> {
        if self.play.is_some() {
            return Err(EditorError::State(
                "redo is unavailable in play mode".into(),
            ));
        }
        let label = self.history.redo(&mut self.world, &mut self.settings);
        if label.is_some() {
            self.dirty = true;
        }
        Ok(label)
    }

    /// Creates an entity with a name, optional parent and transform.
    pub fn create_entity(
        &mut self,
        name: &str,
        parent: Option<EntityId>,
        transform: Option<Transform>,
    ) -> EditorResult<EntityId> {
        self.edit(&format!("Create {name}"), |w, _| {
            let id = w.spawn_named(name);
            if let Some(t) = transform {
                w.insert(id, t).map_err(|e| invalid(e.to_string()))?;
            }
            if let Some(p) = parent {
                w.set_parent(id, Some(p))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            Ok(id)
        })
    }

    /// Deletes an entity and its descendants. In play mode the game's
    /// lifecycle runs (`on_destroy`, sounds stopped) before despawning.
    pub fn delete_entity(&mut self, id: EntityId) -> EditorResult<Vec<EntityId>> {
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let removed = match &mut self.play {
            Some(play) => play.sim.destroy_now(id),
            None => {
                let name = self.world.name(id);
                self.edit(&format!("Delete {name}"), |w, _| {
                    w.despawn(id).map_err(|e| invalid(e.to_string()))
                })?
            }
        };
        if self.selection.is_some_and(|s| removed.contains(&s)) {
            self.selection = None;
        }
        Ok(removed)
    }

    /// Duplicates an entity subtree; returns the copy's id.
    pub fn duplicate_entity(&mut self, id: EntityId) -> EditorResult<EntityId> {
        let name = self.active_world().name(id);
        self.edit(&format!("Duplicate {name}"), |w, _| {
            let copy = w.duplicate(id).map_err(|e| invalid(e.to_string()))?;
            if !name.is_empty() {
                w.insert(copy, Name(format!("{name} (copy)")))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            Ok(copy)
        })
    }

    /// Re-parents an entity keeping its world transform.
    pub fn set_parent(&mut self, id: EntityId, parent: Option<EntityId>) -> EditorResult<()> {
        self.edit("Reparent", |w, _| {
            w.set_parent_keep_world(id, parent)
                .map_err(|e| invalid(e.to_string()))
        })
    }

    /// Saves an entity subtree as a prefab asset.
    pub fn create_prefab(&mut self, id: EntityId, path: &str) -> EditorResult<String> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        let prefab =
            Prefab::from_world(self.active_world(), id).map_err(|e| invalid(e.to_string()))?;
        let text = prefab.to_ron().map_err(|e| invalid(e.to_string()))?;
        self.write_asset_text(&path, &text)?;
        Ok(path)
    }

    /// Instantiates a prefab asset into the active world.
    pub fn instantiate_prefab(
        &mut self,
        path: &str,
        parent: Option<EntityId>,
        transform: Option<Transform>,
    ) -> EditorResult<EntityId> {
        let text = self
            .assets
            .read_string(path)
            .map_err(|e| EditorError::Io(e.to_string()))?;
        let prefab = Prefab::from_ron(&text).map_err(|e| invalid(format!("{path}: {e}")))?;
        self.edit(&format!("Instantiate {path}"), |w, _| {
            prefab
                .instantiate(w, parent, transform)
                .map_err(|e| invalid(e.to_string()))
        })
    }

    // ------------------------------------------------------------ assets & scripts

    /// Writes a text asset inside the project (creating directories).
    pub fn write_asset_text(&mut self, path: &str, text: &str) -> EditorResult<()> {
        self.write_asset_bytes(path, text.as_bytes())
    }

    /// Writes a binary asset inside the project (creating directories).
    pub fn write_asset_bytes(&mut self, path: &str, bytes: &[u8]) -> EditorResult<()> {
        let normalized = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        // Hidden files and directories (.git, .ember, ...) are tool state,
        // never game assets; refusing them keeps automated clients from
        // planting e.g. git hooks.
        if normalized.split('/').any(|seg| seg.starts_with('.')) {
            return Err(invalid(format!(
                "refusing to write hidden path `{normalized}`"
            )));
        }
        let full = self
            .assets
            .full_path(&normalized)
            .map_err(|e| invalid(e.to_string()))?;
        if let Some(dir) = full.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| EditorError::Io(format!("{}: {e}", dir.display())))?;
        }
        std::fs::write(&full, bytes)
            .map_err(|e| EditorError::Io(format!("{}: {e}", full.display())))
    }

    /// Compiles one script from source (without saving).
    pub fn check_script_source(&self, path: &str, source: &str) -> Vec<ScriptDiagnostic> {
        self.checker.compile(path, source).err().unwrap_or_default()
    }

    /// Compiles every script in the project.
    pub fn check_all_scripts(&self) -> Vec<ScriptDiagnostic> {
        self.checker.check_all(self.assets.as_ref())
    }

    /// Saves a script. It is compiled first; with errors nothing is written
    /// unless `force` is set. In play mode running instances hot-reload.
    pub fn write_script(
        &mut self,
        path: &str,
        source: &str,
        force: bool,
    ) -> EditorResult<Vec<ScriptDiagnostic>> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if !path.ends_with(".spk") {
            return Err(invalid("script paths must end with .spk"));
        }
        let diags = self.check_script_source(&path, source);
        if !diags.is_empty() && !force {
            return Err(EditorError::Script(diags));
        }
        self.write_asset_text(&path, source)?;
        if diags.is_empty()
            && let Some(play) = &mut self.play
        {
            let _ = play.sim.hot_reload(&path, source);
        }
        Ok(diags)
    }

    /// Exported fields of a script (name, type, default), compiled from disk.
    /// Returns an empty list if the script is missing or does not compile.
    pub fn script_exports(&self, path: &str) -> Vec<spark::ExportInfo> {
        let Ok(source) = self.assets.read_string(path) else {
            return Vec::new();
        };
        let hash = ember_runtime::core::pak::fnv1a64(source.as_bytes());
        if let Some((h, exports)) = self.export_cache.borrow().get(path)
            && *h == hash
        {
            return exports.clone();
        }
        let exports = self
            .checker
            .compile(path, &source)
            .map(|m| m.exports().to_vec())
            .unwrap_or_default();
        self.export_cache
            .borrow_mut()
            .insert(path.to_string(), (hash, exports.clone()));
        exports
    }

    // ------------------------------------------------------------ play mode

    /// Enters play mode with a copy of the edited scene.
    pub fn start_play(&mut self) -> EditorResult<()> {
        if self.play.is_some() {
            return Ok(());
        }
        self.end_edit();
        let audio = if self.audio_enabled {
            Audio::new()
        } else {
            Audio::silent()
        };
        let assets: Arc<dyn AssetSource> = self.assets.clone();
        let mut sim = Simulation::new(&self.scene_file(), assets, audio, &self.manifest.simulation)
            .map_err(EditorError::State)?;
        sim.configure_audio(&self.manifest.audio);
        sim.start();
        self.play_log_seq = 0;
        self.play = Some(PlayState { sim, paused: false });
        self.pump_play_log();
        self.log.info("editor", "play mode started");
        Ok(())
    }

    /// Leaves play mode, discarding the game state. Every sound stops,
    /// including persistent music.
    pub fn stop_play(&mut self) {
        if let Some(mut p) = self.play.take() {
            p.sim.state.audio.stop_all();
            self.log.info("editor", "play mode stopped");
        }
    }

    /// Is the game running?
    pub fn is_playing(&self) -> bool {
        self.play.is_some()
    }

    /// Current value of a running script's exported field (play mode).
    pub fn script_field(&self, id: EntityId, name: &str) -> EditorResult<spark::Value> {
        let play = self
            .play
            .as_ref()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        play.sim
            .state
            .script_export(id, name)
            .ok_or_else(|| invalid(format!("entity {id} has no running script field `{name}`")))
    }

    /// Sets a running script's exported field (play mode). The value must
    /// have the field's type.
    pub fn set_script_field(
        &mut self,
        id: EntityId,
        name: &str,
        value: spark::Value,
    ) -> EditorResult<()> {
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        play.sim
            .state
            .set_script_export(id, name, value)
            .map_err(EditorError::Invalid)
    }

    /// Pauses or resumes play mode. Game audio pauses with it (sounds on
    /// unpausable buses such as `ui` keep playing) and resumes in place.
    pub fn set_paused(&mut self, paused: bool) -> EditorResult<()> {
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        play.paused = paused;
        play.sim.set_paused(paused);
        Ok(())
    }

    /// Snapshot of the running game's audio (voices, buses, clips).
    pub fn audio_state(&self) -> EditorResult<ember_runtime::audio::AudioState> {
        let play = self
            .play
            .as_ref()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        Ok(play.sim.audio_state())
    }

    /// Changes a mixer bus of the running game: linear `volume` or
    /// `volume_db` (faded over `fade` seconds when given) and `muted`.
    pub fn set_audio_bus(
        &mut self,
        bus: &str,
        volume: Option<f32>,
        volume_db: Option<f32>,
        muted: Option<bool>,
        fade: Option<f32>,
    ) -> EditorResult<()> {
        use ember_runtime::audio::{bus as mixer, db_to_linear};
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        let audio = &mut play.sim.state.audio;
        if !audio.has_bus(bus) {
            return Err(invalid(format!(
                "unknown audio bus `{bus}` (buses: {})",
                audio.bus_names().join(", ")
            )));
        }
        let target = match (volume, volume_db) {
            (Some(_), Some(_)) => {
                return Err(invalid("pass either `volume` or `volume_db`, not both"));
            }
            (Some(v), None) => Some(v),
            (None, Some(db)) if db.is_finite() => {
                Some(db_to_linear(db.clamp(mixer::MIN_DB, mixer::MAX_DB)))
            }
            (None, Some(_)) => return Err(invalid("`volume_db` must be finite")),
            (None, None) => None,
        };
        let fade = fade.unwrap_or(0.0);
        if !(fade.is_finite() && fade >= 0.0) {
            return Err(invalid("`fade` must be a finite number >= 0"));
        }
        if let Some(v) = target {
            if !(v.is_finite() && v >= 0.0) {
                return Err(invalid("`volume` must be a finite number >= 0"));
            }
            audio
                .fade_bus(bus, v, fade)
                .map_err(|e| invalid(e.to_string()))?;
        }
        if let Some(m) = muted {
            audio
                .set_bus_muted(bus, m)
                .map_err(|e| invalid(e.to_string()))?;
        }
        Ok(())
    }

    /// Advances play mode by real time (no-op when paused or not playing).
    pub fn tick(&mut self, real_dt: f64) {
        if let Some(play) = &mut self.play {
            if play.paused {
                // Unpausable audio (the `ui` bus) keeps playing.
                play.sim.idle_audio(real_dt);
            } else {
                play.sim.frame(real_dt);
            }
        }
        self.pump_play_log();
    }

    /// Steps play mode by `frames` frames of `dt` seconds, even if paused.
    pub fn step(&mut self, frames: u32, dt: f64) -> EditorResult<()> {
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode (call play.start first)".into()))?;
        if !(dt.is_finite() && dt > 0.0 && dt <= 1.0) {
            return Err(invalid("dt must be in (0, 1]"));
        }
        play.sim.step_frames(frames, dt);
        self.pump_play_log();
        Ok(())
    }

    /// Copies new play-mode log entries into the editor log.
    fn pump_play_log(&mut self) {
        if let Some(play) = &self.play {
            for e in play.sim.state.log.since(self.play_log_seq) {
                self.play_log_seq = e.seq;
                self.log.push(e.level, e.source, e.message);
            }
        }
    }

    /// Hot-reloads scripts changed on disk while playing.
    pub fn reload_changed_scripts(&mut self) -> Vec<String> {
        let reloaded = match &mut self.play {
            Some(p) => p.sim.reload_changed_scripts(),
            None => Vec::new(),
        };
        self.pump_play_log();
        reloaded
    }

    // ------------------------------------------------------------ export

    /// Exports the project as a standalone game.
    pub fn export(&mut self, out_dir: &Path, player: &Path) -> EditorResult<ExportReport> {
        if self.dirty {
            self.save_scene(None)?;
        }
        let checker = &self.checker;
        let report = export_game(
            &ExportOptions {
                project_dir: self.project_dir.clone(),
                out_dir: out_dir.to_path_buf(),
                player_binary: player.to_path_buf(),
            },
            |src| {
                checker
                    .check_all(src)
                    .iter()
                    .map(|d| d.to_string())
                    .collect()
            },
        )
        .map_err(|e| EditorError::State(e.to_string()))?;
        self.log.info(
            "editor",
            format!(
                "exported {} ({} assets)",
                report.executable.display(),
                report.asset_count
            ),
        );
        Ok(report)
    }
}

#[cfg(test)]
mod tests;
