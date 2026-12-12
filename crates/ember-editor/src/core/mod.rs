//! [`EditorCore`]: the editor's state and operations, shared by the GUI, the
//! headless mode and the JSON-RPC server. Nothing in here depends on a
//! window, so every editor feature is testable and scriptable.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource, normalize_path};
use ember_runtime::core::glam::Vec2;
use ember_runtime::core::prefab::PrefabCache;
use ember_runtime::core::project::{PROJECT_FILE, ProjectManifest, create_project};
use ember_runtime::core::scene::{Prefab, SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, Name, OutsideRefs, Transform, World};
use ember_runtime::export::{ExportOptions, ExportReport, ExportTarget, export_game};
use ember_runtime::export_zip::{ZipReport, default_zip_path, zip_export};
use ember_runtime::log::is_compile_problem;
use ember_runtime::{EngineLog, LogLevel, ScriptDiagnostic, ScriptRuntime, Simulation};

use crate::camera::EditorCamera;
use crate::history::{Change, History, Snapshot};
use crate::selection::Selection;

pub mod arrange;
pub mod blockout;
pub mod brush;
pub mod character_debug;
mod character_model;
mod clipboard;
mod code_nav;
mod collider_fit;
pub mod collision_view;
pub mod connections;
pub mod debugger;
mod disk_sync;
mod effect_assets;
mod effects;
mod find_lint;
mod gameplay;
mod input_actions;
pub mod light_defaults;
pub mod local_view;
pub mod mesh_edit;
mod name_check;
pub mod paint;
pub mod retarget;
pub mod scatter;
mod script_attach;
pub mod script_list;
mod script_tests;
pub mod show_flags;
pub mod sky_presets;
pub use collider_fit::{FitShape, fit_shape};
pub use script_attach::{AttachOutcome, body_label, body_name};
pub use sky_presets::SkyPreset;
pub mod game_resolution;
pub mod gameplay_presets;
pub mod itch;
pub mod project_settings;
pub mod static_movers;
pub use gameplay_presets::GameplayPreset;
pub use project_settings::ProjectSettings;
mod music;
mod sound_log;
pub mod starter_gameplay;
pub mod steam;
pub use music::{looks_like_music, music_source};
pub use sound_log::{PlayingSound, SOUND_LOG_SOURCE};
pub mod folders;
mod level;
mod log_groups;
pub mod net_play;
pub(crate) mod organize;
pub mod piece_look;
pub mod placement;
pub mod playtest;
pub mod plugins;
pub mod profiling;
pub mod splines;
pub mod trigger_check;
mod trigger_geometry;
pub use character_model::{
    ANIMATION_SCRIPT, CHARACTER_MODEL_TAG, CharacterModel, ClipChoice, character_drop_target,
};
pub use disk_sync::DiskDiff;
mod prefab_health;
pub use prefab_health::PrefabProblem;
mod prefabs;
pub use prefabs::{is_numbered_copy, visible_overrides};
mod preview;
pub mod recovery;
mod replace;
mod script_files;
pub use script_files::ScriptFileNote;
pub mod data_assets;
mod search;
pub mod state_machines;
pub mod trash;
mod usages;
pub mod view_panes;
pub mod viewport;
pub mod watcher;
pub use viewport::PreviewEnvironment;

pub use debugger::{DebugAction, DebugSettings, DebugState, WatchResult, shift_breakpoints};

pub use code_nav::{
    MAX_RENAME_FILES, Reference, RenameFile, RenamePlan, SymbolHit, SymbolInfo, SymbolLocation,
    doc_comment, valid_new_name,
};
pub use gameplay::{MAX_TYPED_TEXT, PlaySaveMode, PlaySaves};
pub use level::{
    MAX_ARRAY_COPIES, MAX_ARRAY_ENTITIES, MAX_ARRAY_OFFSET, SurfaceHit, VertexSnap, orientation,
    top_level,
};
/// Play sessions whose start the console remembers for grouping.
pub const MAX_PLAY_SESSIONS: usize = 256;

pub use log_groups::{LogGroup, entity_prefix, group_entries, group_entries_by_session};
pub use organize::{selection_center, unique_instance_name};
pub use preview::{AUDIO_EXTENSIONS, MAX_PREVIEW_BYTES, PreviewState, is_audio_path};
pub use replace::{MAX_REPLACE_FILES, ReplaceFile, ReplaceReport, ReplacedFile};
pub use search::{
    MAX_FIND_RESULTS, MAX_QUERY_LEN, ScriptMatch, SearchOptions, find_matches, line_col,
    replace_all,
};
pub use usages::{AssetUsage, MAX_USAGES, UsageKind, find_references};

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
    /// Saving would overwrite a file that changed on disk since the editor
    /// opened or saved it (see [`EditorCore::save_scene_with`]).
    #[error("{0}")]
    Conflict(String),
}

/// Result alias for editor operations.
pub type EditorResult<T> = Result<T, EditorError>;

/// The normalized path of a script that runs in the editor (a plugin or a
/// module of `editor/` or `addons/`): compiled against the plugin API, not
/// the game's (see [`plugins`]).
fn editor_script(path: &str) -> Option<String> {
    normalize_path(path)
        .ok()
        .filter(|p| ember_runtime::export::is_editor_only(p))
}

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
    /// The clients of Play with N clients (see [`net_play`]), stepped and
    /// stopped with the game.
    pub clients: Vec<net_play::PlayClient>,
    /// The scripts' state machines and their recent transitions (see
    /// [`state_machines`]).
    pub machines: state_machines::MachineMonitor,
}

/// Cached exports of a script (see [`EditorCore::script_exports`]).
#[derive(Debug)]
struct CachedExports {
    hash: u64,
    /// Every other file the compile read (its imports, transitively), with
    /// the hash of what it held then, or `None` when it was missing or
    /// unreadable: a failed compile records them too, so creating or
    /// fixing an imported file recompiles the script.
    deps: Vec<(String, Option<u64>)>,
    exports: Vec<spark::ExportInfo>,
    /// Public variables, `pub fn`s and signals (`None` when it does not
    /// compile).
    interface: Option<spark::ScriptInterface>,
    /// Entity exports the script reads somewhere (computed on first ask).
    used_entities: Option<std::collections::BTreeSet<String>>,
    /// The struct types the script declares (schemas of data assets).
    structs: Vec<std::rc::Rc<spark::types::StructType>>,
    /// Its compile errors (empty when it compiles).
    errors: Vec<ScriptDiagnostic>,
}

/// An asset source that remembers every file read through it, so a
/// compile's inputs are known even when it fails (a missing import ends
/// the compile before the module lists its dependencies).
#[derive(Debug)]
struct RecordingSource<'a> {
    inner: &'a dyn AssetSource,
    reads: std::sync::Mutex<Vec<(String, Option<u64>)>>,
}

impl RecordingSource<'_> {
    fn note(&self, path: &str, bytes: Option<&[u8]>) {
        let hash = bytes.map(|b| spark::source_hash(&String::from_utf8_lossy(b)));
        if let Ok(mut reads) = self.reads.lock()
            && !reads.iter().any(|(p, _)| p == path)
        {
            reads.push((path.to_string(), hash));
        }
    }
}

impl AssetSource for RecordingSource<'_> {
    fn read(&self, path: &str) -> Result<Vec<u8>, ember_runtime::core::assets::AssetError> {
        let r = self.inner.read(path);
        self.note(path, r.as_ref().ok().map(Vec::as_slice));
        r
    }

    fn exists(&self, path: &str) -> bool {
        self.inner.exists(path)
    }

    fn list(&self) -> Vec<String> {
        self.inner.list()
    }
}

/// The undo history's steps by label (see [`EditorCore::history_steps`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct HistorySteps {
    /// Steps that are done, oldest first: the last is what Undo undoes.
    pub done: Vec<String>,
    /// Steps that can be redone, next first.
    pub undone: Vec<String>,
    /// The number of done steps at which the scene is the saved file
    /// (`None`: no state in the history is; see
    /// [`crate::history::History::saved_at`]).
    pub saved: Option<usize>,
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
    /// Selected entities (the last one is the primary/active entity).
    pub selection: Selection,
    /// The hierarchy folder new objects go into (Blender's active
    /// collection), with the document it belongs to (see
    /// [`EditorCore::active_folder`]).
    active_folder: Option<(String, EntityId)>,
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
    /// The scene view's local view, if one is on (see [`local_view`]).
    local_view: Option<local_view::LocalView>,
    /// The scene view's panes (quad layout); the active pane's camera is
    /// `editor_camera` (see [`view_panes`]).
    panes: view_panes::ViewPanes,
    /// Content hash of the open document's file when it was last opened or
    /// saved by the editor (external-change detection).
    scene_hash: Option<u64>,
    /// The document whose "Reload from disk" was undone: saving it
    /// overwrites the version the reload had taken (see
    /// [`EditorCore::save_overwrites_reload`]).
    reload_undone: Option<String>,
    /// The last hash taken of the open document's file, with the time and
    /// size it was taken at (see `disk_sync`), so polling hashes a file
    /// again only when it changed.
    disk_probe: std::cell::RefCell<Option<disk_sync::DiskProbe>>,
    /// See [`EditorCore::take_file_moves`].
    file_moves: Vec<(String, String)>,
    /// Autosave and crash recovery (see [`recovery`]).
    recovery: recovery::RecoveryState,
    /// See [`EditorCore::prefab_problems`].
    prefab_problems: BTreeMap<EntityId, PrefabProblem>,
    checker: ScriptRuntime,
    /// Exports per script path, keyed by a hash of the source text and the
    /// `(path, hash)` of every module it imports.
    export_cache: std::cell::RefCell<std::collections::HashMap<String, CachedExports>>,
    /// The last data asset field edit that a quick next edit of the same
    /// field joins (one undo step).
    last_data_edit: Option<data_assets::LastDataEdit>,
    /// Compile results found by [`EditorCore::script_exports`] since the
    /// console last heard (see [`EditorCore::pump_script_errors`]): a
    /// script's errors, or none once it compiles again.
    script_error_reports: std::cell::RefCell<BTreeMap<String, Vec<ScriptDiagnostic>>>,
    /// When the attached scripts were last checked for compile errors.
    last_script_scan: Option<std::time::Instant>,
    /// Which scripts are modules, by path (source hash, module?).
    module_cache: std::cell::RefCell<std::collections::HashMap<String, (u64, bool)>>,
    pending: Option<(String, Snapshot)>,
    play_log_seq: u64,
    audio_enabled: bool,
    play_saves: PlaySaves,
    /// The simulated Steam play mode talks to (kept for the session, see
    /// `core::steam`).
    steam_sim: Arc<std::sync::Mutex<ember_runtime::steam::SimulatedSteam>>,
    /// How Play starts clients of an online game (see [`net_play`]).
    play_clients: net_play::PlayClientSettings,
    /// The itch.io upload running or finished last (the export result page
    /// and the `export.itch_push` RPC share it; see `core::itch`).
    pub itch_push: Option<itch::PushJob>,
    /// Animation previews: cached clip libraries and the last preview's undo entry.
    animation_preview: animation::PreviewState,
    /// Animation graph previews by graph path (see `core::anim_preview`).
    anim_previews: BTreeMap<String, anim_preview::AnimPreview>,
    /// Counts preview uses (the least recently used preview closes first).
    anim_preview_clock: u64,
    /// The sequence shown in the viewport while the timeline scrubs (see `core::sequence`).
    sequence_preview: Option<SequencePreview>,
    /// The timeline's sounds while it previews (see `core::sequence_audio`).
    sequence_audio: sequence_audio::SequenceAudio,
    /// The cached navmesh of the edited scene.
    navigation: navigation::NavEditorState,
    /// Live particle preview of the edited scene.
    particle_preview: vfx::ParticlePreview,
    /// Fonts, images and text measurement for UI layout queries and previews.
    ui_resources: std::cell::RefCell<ember_runtime::ui::layout::UiResources>,
    /// Display scale factor of the game view (physical pixels per logical pixel), used
    /// for edit-mode UI previews and as the default of UI layout queries. The GUI sets it
    /// to the window's scale factor; headless and RPC use 1. (The running game reads its
    /// own `GameState::scale_factor`, which the host sets.)
    pub ui_dpi_scale: f32,
    /// The game view's size rule while playing (see [`game_resolution`]).
    pub game_resolution: game_resolution::GameResolution,
    /// The screen size and scale factor the game view gives the game, as
    /// the GUI last laid it out (`None` headless): what a game starting
    /// now sees in its `on_start`.
    pub game_screen: Option<(Vec2, f32)>,
    /// Prefab documents and expansions (linked instances).
    prefabs: PrefabCache,
    /// Effect assets read for linked particle emitters (see [`effect_assets`]).
    effects: effect_assets::EffectCache,
    /// Mesh painting caches (geometry, pictures being painted); see `paint`.
    paint: paint::PaintState,
    /// The animation retarget preview (see `core::retarget`).
    retarget: Option<retarget::RetargetPreview>,
    /// The prefab open for editing (the scene waits inside).
    prefab_mode: Option<prefabs::PrefabMode>,
    /// Opened for tools ([`EditorCore::open_for_tools`], the language
    /// server): no document is open, every scene is read from disk.
    tools_only: bool,
    /// Where the viewport camera was when each prefab was last closed (this
    /// session), so reopening one shows it as it was left.
    prefab_views: BTreeMap<String, EditorCamera>,
    /// The open scene file's leading comments (kept when saving).
    scene_header: String,
    /// Script debugger settings saved with the project (breakpoints...).
    debug: DebugSettings,
    /// Number of debugger pauses so far (see [`EditorCore::debug_pause_count`]).
    debug_pauses: u64,
    /// Log sequence numbers at which play sessions began (see
    /// [`EditorCore::play_session_starts`]).
    play_session_starts: Vec<u64>,
    /// The project's scripts as [`EditorCore::note_script_files`] last saw
    /// them (`None` until its first call).
    known_scripts: Option<std::collections::BTreeSet<String>>,
    /// The entity of the last debugger pause (live watches read its
    /// scripts when nothing is selected).
    last_paused_entity: Option<EntityId>,
    /// See [`EditorCore::breakpoint_generation`].
    breakpoint_generation: u64,
    /// Mesh geometry for vertex snapping and surface placement.
    level: level::LevelGeometry,
    /// The asset browser's sound preview player.
    sound_preview: preview::SoundPreview,
    /// Saved camera views and the grid height (see [`viewport`]).
    viewport: viewport::ViewportState,
    /// Parsed glTF materials for the inspector (see [`EditorCore::model_materials`]).
    model_materials: std::cell::RefCell<materials::ModelMaterialCache>,
    /// Reflection probe bake requests (see [`EditorCore::probe_bake_generation`]).
    probe_bakes: u64,
    /// The irradiance bake queue (see [`lighting`]).
    light_bake: lighting::LightBake,
    /// The lightmap bake (see [`lightmaps`]).
    lightmap_bake: lightmaps::LightmapBaker,
    /// Entity names and tags of the project's scenes, prefabs and scripts,
    /// for the script checks and the trigger checks (see [`find_lint`]).
    find_names: find_lint::NameIndex,
    /// The project folder's change notifications ([`EditorCore::watch_disk`]).
    disk_watcher: Option<watcher::ProjectWatcher>,
    /// The game's sounds already reported in the console.
    sound_watch: sound_log::SoundWatch,
    /// The user's editor preferences file, read and changed by the
    /// `prefs.*` RPC methods. `None` (the default) until the editor binary
    /// sets it, so tests and embedders never touch the user's settings.
    pub prefs_path: Option<PathBuf>,
    /// The latest profiler frames for the Profiler window and the
    /// `profiler.*` methods (see [`profiling`]).
    pub profiler: profiling::ProfilerSession,
    /// Editor plugins and tool scripts (see [`plugins`]).
    plugins: plugins::Plugins,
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
        Self::open_with(project_dir, create_if_missing, true)
    }

    /// Opens a project for tools that only read its scripts (the language
    /// server): nothing in the project is changed (no trash purge, no
    /// per-project editor state read) and no scene is loaded, so opening a
    /// script in another code editor is quick and has no side effects. A
    /// folder without a manifest opens with the default settings (loose
    /// scripts are still checked); a manifest that does not load is an
    /// error.
    pub fn open_for_tools(project_dir: &Path) -> EditorResult<Self> {
        Self::open_with(project_dir, false, false)
    }

    fn open_with(project_dir: &Path, create_if_missing: bool, full: bool) -> EditorResult<Self> {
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
            // A loose folder of scripts: checked with the default settings.
            Err(_) if !full && !project_dir.join(PROJECT_FILE).exists() => {
                ProjectManifest::default()
            }
            Err(e) => return Err(EditorError::Io(e.to_string())),
        };
        let assets = Arc::new(FsAssetSource::new(project_dir));
        let checker = ScriptRuntime::new(manifest.simulation.script_instruction_budget)
            .map_err(EditorError::State)?;
        let shared: Arc<dyn AssetSource> = assets.clone();
        let mut core = Self {
            project_dir: project_dir.to_path_buf(),
            assets,
            scene_path: manifest.startup_scene.clone(),
            scene_name: String::new(),
            world: World::new(),
            settings: SceneSettings::default(),
            selection: Selection::new(),
            active_folder: None,
            history: History::new(256),
            dirty: false,
            play: None,
            log: EngineLog::default(),
            editor_camera: EditorCamera::default(),
            local_view: None,
            panes: view_panes::ViewPanes::default(),
            checker,
            export_cache: Default::default(),
            last_data_edit: None,
            script_error_reports: Default::default(),
            last_script_scan: None,
            module_cache: Default::default(),
            pending: None,
            play_log_seq: 0,
            audio_enabled: true,
            play_saves: PlaySaves::default(),
            steam_sim: Default::default(),
            play_clients: Default::default(),
            itch_push: None,
            scene_hash: None,
            reload_undone: None,
            disk_probe: Default::default(),
            file_moves: Vec::new(),
            recovery: recovery::RecoveryState::default(),
            prefab_problems: BTreeMap::new(),
            animation_preview: animation::PreviewState::default(),
            anim_previews: BTreeMap::new(),
            anim_preview_clock: 0,
            sequence_preview: None,
            navigation: navigation::NavEditorState::default(),
            particle_preview: vfx::ParticlePreview::default(),
            ui_resources: Default::default(),
            ui_dpi_scale: 1.0,
            game_resolution: game_resolution::GameResolution::Free,
            game_screen: None,
            manifest,
            level: level::LevelGeometry::new(shared.clone()),
            prefabs: PrefabCache::new(shared),
            effects: effect_assets::EffectCache::default(),
            paint: paint::PaintState::default(),
            retarget: None,
            prefab_mode: None,
            tools_only: !full,
            prefab_views: Default::default(),
            scene_header: String::new(),
            debug: DebugSettings::default(),
            debug_pauses: 0,
            play_session_starts: Vec::new(),
            known_scripts: None,
            last_paused_entity: None,
            breakpoint_generation: 0,
            sound_preview: preview::SoundPreview::default(),
            sequence_audio: sequence_audio::SequenceAudio::default(),
            viewport: viewport::ViewportState::default(),
            model_materials: Default::default(),
            probe_bakes: 0,
            light_bake: lighting::LightBake::default(),
            lightmap_bake: lightmaps::LightmapBaker::default(),
            find_names: find_lint::NameIndex::default(),
            disk_watcher: None,
            sound_watch: sound_log::SoundWatch::default(),
            prefs_path: None,
            profiler: Default::default(),
            plugins: plugins::Plugins::default(),
        };
        if !full {
            core.scene_name = "Main".into();
            return Ok(core);
        }
        core.load_debug_settings();
        core.load_viewport_state();
        core.purge_trash();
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
        core.reload_changed_plugins();
        Ok(core)
    }

    /// Disables audio output for play mode (headless servers, tests).
    pub fn set_audio_enabled(&mut self, enabled: bool) {
        self.audio_enabled = enabled;
    }

    // ------------------------------------------------------------ scenes

    /// Leaves prefab edit mode before switching scenes; refuses if the
    /// prefab has unsaved changes.
    fn leave_prefab_mode(&mut self) -> EditorResult<()> {
        if let Some(path) = self.prefab_mode().map(str::to_string) {
            if self.dirty {
                return Err(EditorError::State(format!(
                    "the prefab `{path}` has unsaved changes; save or close it first"
                )));
            }
            self.close_prefab(false)?;
        }
        Ok(())
    }

    /// Loads a scene, replacing the edited world (stops play mode). Linked
    /// prefab instances are rebuilt from their prefabs; unknown fields,
    /// migrations and broken instances are reported in the log.
    pub fn open_scene(&mut self, path: &str) -> EditorResult<()> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        let text = ember_runtime::core::scene::read_scene_text(self.assets.as_ref(), &path)
            .map_err(|e| EditorError::Io(format!("{path}: {e}")))?;
        self.load_scene_text(&path, &text)?;
        self.remember_scene_on_disk();
        self.log.info("editor", format!("opened scene {path}"));
        Ok(())
    }

    /// Makes `text` the edited scene at `path` (normalized): a clean
    /// document with a fresh history. The caller records what the file on
    /// disk is (see [`EditorCore::remember_scene_on_disk`]).
    pub(crate) fn load_scene_text(&mut self, path: &str, text: &str) -> EditorResult<()> {
        let path = path.to_string();
        let (scene, warnings) =
            SceneFile::from_ron_with_warnings(text).map_err(|e| invalid(format!("{path}: {e}")))?;
        let mut world = scene.to_world().map_err(|e| invalid(e.to_string()))?;
        self.leave_prefab_mode()?;
        self.stop_play();
        // Prefab files changed since they were cached are read again.
        for changed in self.prefabs.changed_paths() {
            self.prefabs.invalidate(&changed);
        }
        for (root, e) in self.prefabs.materialize_instances(&mut world) {
            self.log
                .warn("editor", format!("{path}: prefab instance {root}: {e}"));
        }
        for w in warnings.into_iter().chain(self.prefabs.take_warnings()) {
            self.log.warn("editor", format!("{path}: {w}"));
        }
        // A hand-edited file may hold parameters no edit could produce
        // (NaN, an opening bigger than its wall).
        for w in blockout::repair_pieces(&mut world) {
            self.log.warn("editor", format!("{path}: {w}"));
        }
        self.world = world;
        self.reset_lod_previews();
        self.settings = scene.settings.clone();
        self.scene_name = scene.name.clone();
        self.scene_header = scene.header.clone();
        self.scene_path = path.clone();
        self.selection.clear();
        self.active_folder = None;
        self.history.clear();
        self.pending = None;
        self.dirty = false;
        self.refresh_effect_instances();
        self.refresh_prefab_problems();
        Ok(())
    }

    /// Replaces the edited world with an empty scene at `path` (not saved yet).
    pub fn new_scene(&mut self, path: &str, name: &str) -> EditorResult<()> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        self.leave_prefab_mode()?;
        self.stop_play();
        self.world = World::new();
        self.reset_lod_previews();
        self.settings = SceneSettings::default();
        self.scene_name = name.to_string();
        self.scene_header.clear();
        self.scene_path = path;
        self.selection.clear();
        self.active_folder = None;
        self.history.clear();
        // Never saved: dirty until it is, whatever is undone.
        self.history.mark_unsaved();
        self.pending = None;
        self.dirty = true;
        self.scene_hash = None;
        Ok(())
    }

    /// The edited scene with every entity and component (linked prefab
    /// instances fully expanded), as play mode and `scene.get` see it.
    pub fn scene_file(&self) -> SceneFile {
        SceneFile::from_world(&self.world, self.scene_name.clone(), self.settings.clone())
    }

    /// The edited scene as it is saved: compact, with linked prefab
    /// instances stored as their root and overrides.
    ///
    /// Instances whose prefab cannot be loaded right now are stored in full
    /// as placeholders (with a warning in the log), so edits made while a
    /// prefab is missing or broken are never lost.
    pub fn scene_document(&mut self) -> SceneFile {
        self.prefabs.sync_all(&mut self.world);
        let (records, warnings) = self.prefabs.document_records(&self.world, None);
        for w in warnings {
            self.log.warn("editor", format!("{}: {w}", self.scene_path));
        }
        let mut scene =
            SceneFile::from_records(self.scene_name.clone(), self.settings.clone(), records);
        scene.header = self.scene_header.clone();
        scene
    }

    /// Saves the edited scene (to `path`, or the current scene path). While
    /// a prefab is open for editing this saves the prefab instead. Refuses
    /// with [`EditorError::Conflict`] when the file changed on disk since it
    /// was opened or saved (see [`EditorCore::save_scene_with`]).
    pub fn save_scene(&mut self, path: Option<&str>) -> EditorResult<String> {
        self.save_scene_with(path, false)
    }

    /// [`EditorCore::save_scene`]; with `overwrite` a file that changed on
    /// disk meanwhile is replaced by the editor's version (the user chose
    /// to keep theirs), and so is an existing file at another `path` (Save
    /// As onto it). Without it such a save fails with
    /// [`EditorError::Conflict`] and writes nothing, so a change made by
    /// another program or person, or another scene, is never overwritten
    /// silently.
    pub fn save_scene_with(&mut self, path: Option<&str>, overwrite: bool) -> EditorResult<String> {
        if let Some(prefab) = self.prefab_mode().map(str::to_string) {
            if let Some(p) = path
                && normalize_path(p).ok().as_deref() != Some(prefab.as_str())
            {
                return Err(EditorError::State(format!(
                    "`{prefab}` is open for editing; close it before saving the scene elsewhere"
                )));
            }
            return self.save_prefab_with(overwrite);
        }
        self.end_edit();
        let path = match path {
            Some(p) => normalize_path(p).map_err(|e| invalid(e.to_string()))?,
            None => self.scene_path.clone(),
        };
        if !overwrite {
            if path == self.scene_path {
                self.check_unchanged_on_disk()?;
            } else if self.assets.exists(&path) {
                return Err(EditorError::Conflict(format!(
                    "`{path}` already exists; choose another name, or save again choosing to replace it"
                )));
            }
        }
        let text = self
            .scene_document()
            .to_ron()
            .map_err(|e| invalid(e.to_string()))?;
        self.write_asset_text(&path, &text)?;
        self.scene_path = path.clone();
        self.history.mark_saved();
        self.sync_dirty();
        self.remember_scene_on_disk();
        self.refresh_recovery();
        self.log.info("editor", format!("saved scene {path}"));
        self.notify_plugins_saved(&path);
        Ok(path)
    }

    /// The error for saving over a document that changed on disk.
    pub(crate) fn disk_conflict(&self) -> EditorError {
        EditorError::Conflict(format!(
            "`{}` changed on disk after the editor opened it; reload it from disk, or save again choosing to overwrite the version on disk",
            self.scene_path
        ))
    }

    /// Mirrors the history's dirty state into [`EditorCore::dirty`].
    pub(crate) fn sync_dirty(&mut self) {
        self.dirty = self.history.is_dirty();
    }

    /// Marks the document as changed outside the undo history: no undo
    /// makes it clean again, only saving does.
    pub fn mark_dirty(&mut self) {
        self.history.mark_unsaved();
        self.dirty = true;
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
        let mut result = f(world, settings);
        let mut after = Snapshot::capture(world, settings);
        if result.is_ok() {
            // Changed blockout parameters rebuild their parts in the same
            // step; a piece that cannot be rebuilt fails the edit.
            let (rebuilt, failed) = blockout::sync_pieces(world, &before, &after);
            if rebuilt > 0 {
                after = Snapshot::capture(world, settings);
            }
            if let Some((_, e)) = failed.into_iter().next() {
                result = Err(invalid(e));
            }
            // Hierarchy folders never move what they hold.
            match folders::settle(world) {
                Ok(true) => after = Snapshot::capture(world, settings),
                Ok(false) => {}
                Err(e) => result = Err(invalid(e)),
            }
        }
        if recording && result.is_ok() {
            // Linked prefab instances the edit touched record their new
            // overrides in the same undo step.
            prefabs::sync_touched(&mut self.prefabs, world, &before, &mut after);
            // Linked particle emitters record what now differs from their effect.
            effect_assets::sync_touched(
                &mut self.effects,
                &self.assets,
                world,
                &before,
                &mut after,
            );
        }
        let change = Change::diff(label, &before, &after);
        match (&result, change) {
            // A failed edit must not leave half-applied changes behind.
            (Err(_), Some(change)) => {
                change.revert(world, settings);
            }
            (Ok(_), Some(change)) if recording => {
                self.history.push(change);
                self.dirty = self.history.is_dirty();
            }
            _ => {}
        }
        world.update_global_transforms();
        self.log_prefab_warnings();
        self.prune_selection();
        result
    }

    /// Runs `f`, whose edits become a single undo step named `label` (an
    /// asset dropped on several selected objects, each its own edit). Edits
    /// that also wrote files keep their own steps (see
    /// [`History::merge_since`]); play mode records nothing anyway.
    pub fn grouped<T>(&mut self, label: &str, f: impl FnOnce(&mut Self) -> T) -> T {
        if self.play.is_some() {
            return f(self);
        }
        let mark = self.history.mark();
        let before = Snapshot::capture(&self.world, &self.settings);
        let out = f(self);
        let after = Snapshot::capture(&self.world, &self.settings);
        if let Some(change) = Change::diff(label, &before, &after) {
            self.history.merge_since(mark, change);
        }
        out
    }

    /// Runs `f` (which may make several edits) as one undo step, labelled
    /// like its first edit (see [`crate::history::History::squash_last`]).
    pub fn as_one_step<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let start = self.history.undo_len();
        let before = (self.play.is_none()).then(|| Snapshot::capture(&self.world, &self.settings));
        let out = f(self);
        let added = self.history.undo_len().saturating_sub(start);
        if let Some(before) = before
            && added > 1
            && self.play.is_none()
        {
            let after = Snapshot::capture(&self.world, &self.settings);
            self.history.squash_last(added, &before, &after);
            self.dirty = self.history.is_dirty();
        }
        out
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
            let mut after = Snapshot::capture(&self.world, &self.settings);
            let (rebuilt, failed) = blockout::sync_pieces(&mut self.world, &before, &after);
            for (id, e) in &failed {
                blockout::restore_piece(&mut self.world, *id, &before);
                self.log.warn("editor", e.clone());
            }
            match folders::settle(&mut self.world) {
                Ok(true) => after = Snapshot::capture(&self.world, &self.settings),
                Ok(false) => {}
                Err(e) => {
                    self.log.warn("editor", e);
                }
            }
            if rebuilt > 0 || !failed.is_empty() {
                after = Snapshot::capture(&self.world, &self.settings);
            }
            self.align_instance_scripts(&before, &mut after);
            prefabs::sync_touched(&mut self.prefabs, &mut self.world, &before, &mut after);
            effect_assets::sync_touched(
                &mut self.effects,
                &self.assets,
                &mut self.world,
                &before,
                &mut after,
            );
            let label = if label == crate::history::DESCRIBED_EDIT {
                crate::history::describe_edit(&before, &after).unwrap_or(label)
            } else {
                label
            };
            if let Some(change) = Change::diff(label, &before, &after) {
                self.history.push(change);
            }
            // Panels mark the scene dirty while a long edit runs; the
            // history decides once it ends (an edit that changed nothing,
            // or returned to the saved state, leaves it clean).
            self.sync_dirty();
            self.log_prefab_warnings();
        }
    }

    /// Abandons a long edit started with [`EditorCore::begin_edit`]: what
    /// changed since is reverted and no undo step is recorded.
    pub fn cancel_edit(&mut self) {
        if let Some((label, before)) = self.pending.take() {
            let after = Snapshot::capture(&self.world, &self.settings);
            if let Some(change) = Change::diff(label, &before, &after) {
                change.revert(&mut self.world, &mut self.settings);
            }
            self.world.update_global_transforms();
            self.prune_selection();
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
        let moved = self.history.undo_move();
        self.move_for_step(moved, "undo")?;
        let step = self.history.undo(&mut self.world, &mut self.settings);
        let label = self.finish_step(step);
        self.note_reload_step(label.as_deref(), true);
        Ok(label)
    }

    /// Moves the file or folder of an undo/redo of a rename *before* the
    /// step is applied: when the move cannot happen (something new at the
    /// destination, a file held open, another device), nothing changes and
    /// the step stays where it is, so the history never claims a move that
    /// did not happen.
    fn move_for_step(&mut self, moved: Option<(String, String)>, what: &str) -> EditorResult<()> {
        self.check_move(moved.clone(), what)?;
        let Some((from, to)) = moved else {
            return Ok(());
        };
        let (_, from_full) = self.step_full_path(&from)?;
        let (_, to_full) = self.step_full_path(&to)?;
        if std::fs::symlink_metadata(&from_full).is_err() {
            self.log.warn(
                "editor",
                format!("{from} no longer exists, so there was nothing to move to {to}"),
            );
            return Ok(());
        }
        to_full
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::rename(&from_full, &to_full))
            .map_err(|e| {
                EditorError::Io(format!(
                    "cannot {what}: moving `{from}` to `{to}` failed ({e}); nothing was changed"
                ))
            })?;
        find_lint::project_files_changed();
        script_files_changed();
        // A model's import settings go with it, as they are now.
        self.move_import_settings(&from, &to);
        Ok(())
    }

    /// Refuses an undo or redo whose file move cannot happen: something
    /// new exists at the destination (moving onto it would destroy it).
    fn check_move(&self, moved: Option<(String, String)>, what: &str) -> EditorResult<()> {
        let Some((from, to)) = moved else {
            return Ok(());
        };
        let (_, from_full) = self.step_full_path(&from)?;
        let (_, to_full) = self.step_full_path(&to)?;
        if std::fs::symlink_metadata(&from_full).is_ok()
            && std::fs::symlink_metadata(&to_full).is_ok()
        {
            if trash::is_trash_path(&from) {
                return Err(EditorError::State(format!(
                    "cannot {what}: the deleted `{to}` cannot come back because something new is at `{to}` now; rename or move it first, or copy what you need from `{from}` by hand"
                )));
            }
            return Err(EditorError::State(format!(
                "cannot {what}: `{from}` would move to `{to}`, but something else is there now; rename or move `{to}` first"
            )));
        }
        Ok(())
    }

    /// Completes an undo/redo step: makes the file writes it asks for (each
    /// only if the file still holds what the step left there, so newer
    /// contents are never replaced), performs its file move, and updates
    /// the dirty state from the history.
    fn finish_step(&mut self, step: Option<crate::history::Step>) -> Option<String> {
        let step = step?;
        self.note_prefabs_written(step.files.iter().map(|f| f.path.as_str()));
        let mut kept = Vec::new();
        for f in &step.files {
            let current = self.assets.read(&f.path).ok();
            if !f.applies_to(current.as_deref()) {
                kept.push(f.path.clone());
                continue;
            }
            let result = match &f.contents {
                Some(bytes) => write_project_file(&self.assets, &f.path, bytes)
                    .map(|()| self.script_restored(&f.path, current.as_deref(), bytes)),
                None => remove_project_file(&self.assets, &f.path),
            };
            if let Err(e) = result {
                self.log.error(
                    "editor",
                    format!("{}: could not restore {}: {e}", step.label, f.path),
                );
            }
            self.prefabs.invalidate(&f.path);
        }
        if !kept.is_empty() {
            self.log.warn(
                "editor",
                format!(
                    "{}: kept {} as it is now: it changed after this step, and undo/redo never replaces newer contents",
                    step.label,
                    kept.join(", ")
                ),
            );
        }
        if let Some((from, to)) = &step.moved {
            if step.trash {
                self.after_trash_move(from, to);
            } else {
                self.after_move(from, to);
            }
        }
        if let Some(doc) = step.doc.clone() {
            self.set_doc_state(doc);
        }
        // Instances restored as built from an older version of their prefab
        // (undoing a reload of a file changed on disk, or a step made before
        // it) show that version on top of the current one; their overrides
        // change, so the document no longer matches its file.
        if self.rebase_stale_instances() {
            self.history.mark_unsaved();
        }
        // The step rewrote the open scene's file: that is not an outside change.
        if step.files.iter().any(|f| f.path == self.scene_path) {
            self.remember_scene_on_disk();
        }
        self.sync_dirty();
        self.prune_selection();
        self.refresh_prefab_problems();
        Some(step.label)
    }

    /// After the file move of an undo/redo of a rename (made by
    /// [`EditorCore::move_for_step`]): rewrites the references to it in the
    /// project's scene, prefab and script files (on their current
    /// contents) and lets open documents follow.
    fn after_move(&mut self, from: &str, to: &str) {
        self.follow_move(from, to);
        self.prefabs.invalidate(from);
        self.prefabs.invalidate(to);
        let rewrites = self.rewrite_references_on_disk(from, to);
        self.note_prefabs_written(rewrites.iter().map(String::as_str));
        if !rewrites.is_empty() {
            self.log.info(
                "editor",
                format!("updated references to {to} in {}", rewrites.join(", ")),
            );
        }
    }

    /// A file or folder moved from `from` to `to` (a rename, or undoing
    /// one): the open scene, the prefab open for editing and the scene
    /// waiting behind it follow it, keeping their unsaved state. Front ends
    /// collect the move with [`EditorCore::take_file_moves`] (open script
    /// tabs follow it too).
    fn follow_move(&mut self, from: &str, to: &str) {
        if let Some(n) = remap_path(&self.scene_path, from, to) {
            self.scene_path = n;
        }
        if let Some(mode) = &mut self.prefab_mode {
            mode.follow_move(from, to);
        }
        // Bounded: a front end without open documents never collects them.
        if self.file_moves.len() >= 1024 {
            self.file_moves.remove(0);
        }
        self.file_moves.push((from.to_string(), to.to_string()));
    }

    /// File and folder moves made by renames and their undo/redo since the
    /// last call, as `(from, to)`, oldest first (front ends move their open
    /// documents along).
    pub fn take_file_moves(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.file_moves)
    }

    /// Redoes the last undone edit.
    pub fn redo(&mut self) -> EditorResult<Option<String>> {
        if self.play.is_some() {
            return Err(EditorError::State(
                "redo is unavailable in play mode".into(),
            ));
        }
        self.end_edit();
        let moved = self.history.redo_move();
        self.move_for_step(moved, "redo")?;
        let step = self.history.redo(&mut self.world, &mut self.settings);
        let label = self.finish_step(step);
        self.note_reload_step(label.as_deref(), false);
        Ok(label)
    }

    /// The undo history as the Undo History panel lists it: the steps that
    /// are done (oldest first) and those that can be redone (next first).
    pub fn history_steps(&self) -> HistorySteps {
        HistorySteps {
            done: self
                .history
                .undo_labels()
                .into_iter()
                .map(str::to_string)
                .collect(),
            undone: self
                .history
                .redo_labels()
                .into_iter()
                .map(str::to_string)
                .collect(),
            saved: self.history.saved_at(),
        }
    }

    /// Undoes or redoes until exactly `done` steps of the history are done
    /// (0: the state before the oldest remembered step), like clicking a
    /// step in Photoshop's or Unity's history list. Stops at the first step
    /// that cannot be undone or redone (its error is returned; the steps
    /// before it stay applied). Returns the labels of the steps undone or
    /// redone, in order.
    pub fn jump_history(&mut self, done: usize) -> EditorResult<Vec<String>> {
        let total = self.history.undo_len() + self.history.redo_len();
        if done > total {
            return Err(invalid(format!(
                "the history has {total} steps; cannot have {done} done"
            )));
        }
        let mut moved = Vec::new();
        while self.history.undo_len() > done {
            match self.undo()? {
                Some(label) => moved.push(label),
                None => break,
            }
        }
        while self.history.undo_len() < done {
            match self.redo()? {
                Some(label) => moved.push(label),
                None => break,
            }
        }
        Ok(moved)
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
        for r in &removed {
            self.selection.remove(*r);
        }
        Ok(removed)
    }

    /// Duplicates an entity subtree; returns the copy's id. The copy gets
    /// the next free numbered name (`Crate (2)`, `Crate (3)`, ...).
    pub fn duplicate_entity(&mut self, id: EntityId) -> EditorResult<EntityId> {
        self.duplicate_entities(&[id])?
            .pop()
            .ok_or_else(|| invalid("duplicate produced no entity"))
    }

    /// Re-parents an entity keeping its world transform.
    pub fn set_parent(&mut self, id: EntityId, parent: Option<EntityId>) -> EditorResult<()> {
        self.check_prefab_structure(&[id], parent)?;
        self.edit("Reparent", |w, _| {
            w.set_parent_keep_world(id, parent)
                .map_err(|e| invalid(e.to_string()))
        })
    }

    /// Drops selected entities that no longer exist in the active world.
    pub fn prune_selection(&mut self) {
        let world = match &self.play {
            Some(p) => &p.sim.state.world,
            None => &self.world,
        };
        self.selection.prune(world);
    }

    /// Renames an entity (undoable).
    pub fn rename_entity(&mut self, id: EntityId, name: &str) -> EditorResult<()> {
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let name = name.trim().to_string();
        self.edit(&format!("Rename to {name}"), |w, _| {
            w.insert(id, Name(name.clone()))
                .map_err(|e| invalid(e.to_string()))
        })
    }

    /// Deletes several entities (and their descendants) as one undo step.
    pub fn delete_entities(&mut self, ids: &[EntityId]) -> EditorResult<Vec<EntityId>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if ids.len() == 1 {
            return self.delete_entity(ids[0]);
        }
        for &id in ids {
            if !self.active_world().contains(id) {
                return Err(invalid(format!("entity {id} does not exist")));
            }
        }
        let removed = match &mut self.play {
            Some(play) => {
                let mut all = Vec::new();
                for &id in ids {
                    if play.sim.state.world.contains(id) {
                        all.extend(play.sim.destroy_now(id));
                    }
                }
                all
            }
            None => self.edit(&format!("Delete {} entities", ids.len()), |w, _| {
                let mut all = Vec::new();
                for &id in ids {
                    if w.contains(id) {
                        all.extend(w.despawn(id).map_err(|e| invalid(e.to_string()))?);
                    }
                }
                Ok(all)
            })?,
        };
        for r in &removed {
            self.selection.remove(*r);
        }
        Ok(removed)
    }

    /// Duplicates several entity subtrees as one undo step; returns the
    /// copies in the same order.
    pub fn duplicate_entities(&mut self, ids: &[EntityId]) -> EditorResult<Vec<EntityId>> {
        let label = match ids {
            [one] => format!("Duplicate {}", self.active_world().name(*one)),
            _ => format!("Duplicate {} entities", ids.len()),
        };
        self.edit(&label, |w, _| {
            let mut out = Vec::with_capacity(ids.len());
            for &id in ids {
                let copy = w.duplicate(id).map_err(|e| invalid(e.to_string()))?;
                let name = w.name(id);
                if !name.is_empty() {
                    let new_name = unique_copy_name(w, &name);
                    w.insert(copy, Name(new_name))
                        .map_err(|e| invalid(e.to_string()))?;
                }
                out.push(copy);
            }
            Ok(out)
        })
    }

    /// Re-parents several entities (keeping world transforms) as one undo
    /// step. Entities that would become their own ancestor are rejected.
    pub fn set_parent_many(
        &mut self,
        ids: &[EntityId],
        parent: Option<EntityId>,
    ) -> EditorResult<()> {
        self.check_prefab_structure(ids, parent)?;
        self.edit("Reparent", |w, _| {
            for &id in ids {
                w.set_parent_keep_world(id, parent)
                    .map_err(|e| invalid(e.to_string()))?;
            }
            Ok(())
        })
    }

    /// Moves entities under `parent` (keeping world transforms) and places
    /// them as one block, in the given order, at sibling position `index`
    /// (end when `None`), as one undo step. `index` counts the siblings
    /// that are *not* moved, so "after the second remaining child" is
    /// `Some(2)` however many of the moved entities were children already.
    pub fn move_entities(
        &mut self,
        ids: &[EntityId],
        parent: Option<EntityId>,
        index: Option<usize>,
    ) -> EditorResult<()> {
        if let Some(p) = parent
            && ids.contains(&p)
        {
            return Err(invalid("cannot move an entity into itself"));
        }
        let mut block: Vec<EntityId> = Vec::with_capacity(ids.len());
        let mut moved = std::collections::BTreeSet::new();
        for &id in ids {
            if !self.active_world().contains(id) {
                return Err(invalid(format!("entity {id} does not exist")));
            }
            if moved.insert(id) {
                block.push(id);
            }
        }
        if block.is_empty() {
            return Ok(());
        }
        self.check_prefab_structure(&block, parent)?;
        self.edit("Move in hierarchy", |w, _| {
            for &id in &block {
                if w.parent(id) != parent {
                    w.set_parent_keep_world(id, parent)
                        .map_err(|e| invalid(e.to_string()))?;
                }
            }
            // Build the final sibling list in one go: inserting the
            // entities one by one would count the not-yet-moved ones and
            // scatter a multi-selection.
            let mut list = match parent {
                Some(p) => w.children_ordered(p),
                None => w.roots_ordered(),
            };
            list.retain(|e| !moved.contains(e));
            let at = index.unwrap_or(list.len()).min(list.len());
            list.splice(at..at, block.iter().copied());
            for (i, e) in list.into_iter().enumerate() {
                let n = i32::try_from(i).unwrap_or(i32::MAX);
                w.insert(e, ember_runtime::core::SiblingOrder(n))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            Ok(())
        })
    }

    /// Serializes entity subtrees for the clipboard (RON prefabs, one per
    /// root, in a list, with the scene they come from).
    pub fn copy_entities(&self, ids: &[EntityId]) -> EditorResult<String> {
        self.clipboard_text(&clipboard::top_level(self.active_world(), ids), None)
    }

    /// The clipboard text of [`EditorCore::copy_entities`], with the
    /// original records when the entities are being cut.
    fn clipboard_text(
        &self,
        ids: &[EntityId],
        cut: Option<clipboard::CutRecords>,
    ) -> EditorResult<String> {
        let world = self.active_world();
        let mut prefabs = Vec::new();
        for &id in ids {
            prefabs.push(Prefab::from_world(world, id).map_err(|e| invalid(e.to_string()))?);
        }
        if prefabs.is_empty() {
            return Err(invalid("nothing to copy"));
        }
        ron::to_string(&ClipboardEntities {
            prefabs,
            scene: Some(self.scene_path.clone()),
            cut,
        })
        .map_err(|e| invalid(e.to_string()))
    }

    /// Pastes entities produced by [`EditorCore::copy_entities`] under
    /// `parent` as one undo step; returns the new roots. References to
    /// entities outside the copied subtrees are kept when pasting into the
    /// scene they were copied from and cleared otherwise (they would name
    /// unrelated entities). Copies of linked prefab instances stay linked.
    /// Entities cut with [`EditorCore::cut_entities`] are moved back with
    /// their own ids by the first paste into the scene they came from.
    pub fn paste_entities(
        &mut self,
        text: &str,
        parent: Option<EntityId>,
    ) -> EditorResult<Vec<EntityId>> {
        if text.len() > MAX_CLIPBOARD_BYTES {
            return Err(invalid("clipboard content is too large"));
        }
        let clip: ClipboardEntities = ron::from_str(text)
            .map_err(|_| invalid("the clipboard does not contain Ember entities"))?;
        let same_scene = clip.scene.as_deref() == Some(self.scene_path.as_str());
        if same_scene
            && let Some(cut) = &clip.cut
            && let Some(result) = self.paste_cut(cut, parent)
        {
            return result;
        }
        let outside = if same_scene {
            OutsideRefs::Keep
        } else {
            OutsideRefs::Clear
        };
        self.edit("Paste", |w, _| {
            let mut out = Vec::new();
            for prefab in &clip.prefabs {
                out.push(
                    prefab
                        .instantiate_with(w, parent, None, outside)
                        .map_err(|e| invalid(e.to_string()))?,
                );
            }
            Ok(out)
        })
    }

    // ------------------------------------------------------------ assets & scripts

    fn checked_asset_path(&self, path: &str) -> EditorResult<(String, PathBuf)> {
        let normalized = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if normalized.split('/').any(|seg| seg.starts_with('.')) {
            return Err(invalid(format!(
                "refusing to touch hidden path `{normalized}`"
            )));
        }
        let full = self
            .assets
            .full_path(&normalized)
            .map_err(|e| invalid(e.to_string()))?;
        // The watcher's echo of this change is not "outside the editor".
        script_files::note_editor_touch(&full);
        Ok((normalized, full))
    }

    /// Project folders (project-relative, sorted; hidden folders skipped),
    /// including empty ones.
    pub fn asset_dirs(&self) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>, depth: usize) {
            if depth > 32 {
                return;
            }
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with('.') || name == "target" {
                    continue;
                }
                let p = e.path();
                // Do not follow symlinks out of the project.
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    if let Ok(rel) = p.strip_prefix(root) {
                        out.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                    walk(root, &p, out, depth + 1);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.project_dir, &self.project_dir, &mut out, 0);
        out.sort();
        out
    }

    /// Creates a folder inside the project.
    pub fn create_folder(&mut self, path: &str) -> EditorResult<String> {
        let (normalized, full) = self.checked_asset_path(path)?;
        if full.exists() {
            return Err(invalid(format!("`{normalized}` already exists")));
        }
        std::fs::create_dir_all(&full)
            .map_err(|e| EditorError::Io(format!("{}: {e}", full.display())))?;
        Ok(normalized)
    }

    /// Renames or moves an asset file or folder inside the project and
    /// updates every reference to it in the open scene (scripts, models,
    /// textures, sounds, sky, prefab links) and in the other scene, prefab
    /// and script files. One undo step covers all of it. The step is a
    /// *move*: undoing it moves the file or folder back and rewrites the
    /// references again, on the files' current contents, so nothing edited
    /// after the rename is ever lost (see [`crate::history`]). Returns the
    /// new path.
    pub fn rename_asset(&mut self, from: &str, to: &str) -> EditorResult<String> {
        let (from_n, from_full) = self.checked_asset_path(from)?;
        let (to_n, to_full) = self.checked_asset_path(to)?;
        if !from_full.exists() {
            return Err(invalid(format!("`{from_n}` does not exist")));
        }
        if to_full.exists() {
            return Err(invalid(format!("`{to_n}` already exists")));
        }
        if to_n.starts_with(&format!("{from_n}/")) {
            return Err(invalid("cannot move a folder into itself"));
        }
        let recording = self.play.is_none();
        if recording {
            self.end_edit();
        }
        let before = Snapshot::capture(&self.world, &self.settings);
        if let Some(dir) = to_full.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| EditorError::Io(format!("{}: {e}", dir.display())))?;
        }
        std::fs::rename(&from_full, &to_full)
            .map_err(|e| EditorError::Io(format!("{}: {e}", from_full.display())))?;
        // Searches, checks and open scripts see the move at once, without
        // waiting for the disk watcher.
        find_lint::project_files_changed();
        script_files_changed();
        // A model's import settings move with it (see `import`); undo and
        // redo move them along with the model (see `move_for_step`).
        self.move_import_settings(&from_n, &to_n);
        self.follow_move(&from_n, &to_n);
        self.prefabs.invalidate(&from_n);
        if recording {
            remap_world_references(&mut self.world, &mut self.settings, &from_n, &to_n);
        }
        let updated = self.rewrite_references_on_disk(&from_n, &to_n);
        self.note_prefabs_written(updated.iter().map(String::as_str));
        if recording {
            let after = Snapshot::capture(&self.world, &self.settings);
            // Only references in the open scene make the scene dirty.
            let change =
                Change::file_move(format!("Rename {from_n}"), &before, &after, &from_n, &to_n);
            self.history.push(change);
            self.sync_dirty();
        }
        self.log.info(
            "editor",
            if updated.is_empty() {
                format!("renamed {from_n} to {to_n}")
            } else {
                format!(
                    "renamed {from_n} to {to_n}; updated references in {}",
                    updated.join(", ")
                )
            },
        );
        Ok(to_n)
    }

    /// Replaces quoted references to `from` (a file, or a folder prefix) by
    /// `to` in every scene, prefab, script, material asset (its textures) and
    /// model import settings file (its extracted materials) except the open
    /// document (which is updated in memory). The scene waiting behind a
    /// prefab open for editing is updated in memory *and* in its file, and
    /// keeps knowing which version of the file it matches, so it neither
    /// points at the old path nor mistakes the rewrite for an outside
    /// change. Text-level replacement of the exact quoted path keeps each
    /// file's formatting and comments, and works on whatever the files
    /// contain now (so undoing a rename, which rewrites them back, never
    /// loses edits made since). Returns the rewritten paths.
    fn rewrite_references_on_disk(&mut self, from: &str, to: &str) -> Vec<String> {
        let mut changed = Vec::new();
        // Plain and escaped spellings (RON escapes `'`, `"` and `\`), like
        // "find usages" (`usages::find_references`).
        let mut pairs = Vec::new();
        let (from_e, to_e) = (usages::escape_quoted(from), usages::escape_quoted(to));
        for (f, t) in [(from, to), (from_e.as_str(), to_e.as_str())] {
            for pair in [
                (format!("\"{f}\""), format!("\"{t}\"")),
                (format!("\"{f}/"), format!("\"{t}/")),
            ] {
                if !pairs.contains(&pair) {
                    pairs.push(pair);
                }
            }
        }
        let waiting = self.waiting_scene_path();
        for file in self.assets.list() {
            let is_ref_file = file.ends_with(".scene.ron")
                || file.ends_with(".prefab.ron")
                || file.ends_with(".spk")
                || file.ends_with(ember_runtime::core::lookdev::MATERIAL_EXTENSION)
                || is_import_settings(&file);
            if !is_ref_file
                || file == self.scene_path
                || Some(&file) == waiting.as_ref()
                || file.split('/').any(|s| s.starts_with('.'))
            {
                continue;
            }
            let Ok(text) = self.assets.read_string(&file) else {
                continue;
            };
            let Some(new) = replace_references(&text, &pairs) else {
                continue;
            };
            match self.write_asset_text(&file, &new) {
                Ok(()) => {
                    self.prefabs.invalidate(&file);
                    changed.push(file);
                }
                Err(e) => {
                    self.log.warn(
                        "editor",
                        format!("could not update references in {file}: {e}"),
                    );
                }
            }
        }
        if let Some(file) = self.waiting_scene_follows_rename(from, to, &pairs) {
            changed.push(file);
        }
        changed
    }

    /// Writes a text asset inside the project (creating directories).
    pub fn write_asset_text(&mut self, path: &str, text: &str) -> EditorResult<()> {
        self.write_asset_bytes(path, text.as_bytes())
    }

    /// Writes a binary asset inside the project (creating directories). The
    /// write is atomic (temporary file + rename).
    pub fn write_asset_bytes(&mut self, path: &str, bytes: &[u8]) -> EditorResult<()> {
        write_project_file(&self.assets, path, bytes)
    }

    /// Compiles one script from source (without saving). Empty when it
    /// compiles; otherwise its errors (and the warnings found with them).
    pub fn check_script_source(&self, path: &str, source: &str) -> Vec<ScriptDiagnostic> {
        if let Some(p) = editor_script(path) {
            let diags = self.lint_plugin_source(&p, source, &std::collections::HashMap::new());
            return if diags.iter().any(ScriptDiagnostic::is_error) {
                diags
            } else {
                Vec::new()
            };
        }
        self.checker
            .compile_in(self.assets.as_ref(), path, source)
            .err()
            .unwrap_or_default()
    }

    /// Every diagnostic of one script from source (without saving): its
    /// errors, or the warnings of a script that compiles (a misspelt hook
    /// name the engine never calls, for example). The script editor and
    /// `script.check` show these.
    pub fn lint_script_source(&self, path: &str, source: &str) -> Vec<ScriptDiagnostic> {
        if let Some(p) = editor_script(path) {
            return self.lint_plugin_source(&p, source, &std::collections::HashMap::new());
        }
        // `test` blocks are checked too (games compile without them).
        let no_overrides = std::collections::HashMap::new();
        let (module, mut diags) =
            self.checker
                .lint_tests_with(self.assets.as_ref(), &no_overrides, path, source);
        if let Some(module) = &module {
            diags.extend(self.project_lints(path, source, module));
        }
        diags
    }

    /// [`EditorCore::lint_script_source`] with `overrides` (script path →
    /// unsaved text) standing in for the files `import`s read, so a script
    /// is checked against the edited, unsaved modules it imports (the
    /// language server's open documents).
    pub fn lint_script_with(
        &self,
        path: &str,
        source: &str,
        overrides: &std::collections::HashMap<String, String>,
    ) -> Vec<ScriptDiagnostic> {
        if let Some(p) = editor_script(path) {
            return self.lint_plugin_source(&p, source, overrides);
        }
        let (module, mut diags) =
            self.checker
                .lint_tests_with(self.assets.as_ref(), overrides, path, source);
        if let Some(module) = &module {
            diags.extend(self.project_lints(path, source, module));
        }
        diags
    }

    /// Starts watching the project folder for files other programs change
    /// (see [`watcher`]); `wake` is called on the watcher's thread whenever a
    /// new change is recorded. The GUI and the headless editor start one, so
    /// the script checker's names and tags follow changes on disk at once
    /// (without a watcher they are trusted for up to five seconds). Replaces
    /// a running watcher.
    pub fn watch_disk(&mut self, wake: impl Fn() + Send + 'static) -> EditorResult<()> {
        let watcher =
            watcher::ProjectWatcher::start(&self.project_dir, wake).map_err(EditorError::Io)?;
        self.find_names.follow_disk(watcher.changes());
        self.disk_watcher = Some(watcher);
        // What other programs add or delete from now on is reported.
        self.known_scripts = Some(self.script_paths().into_iter().collect());
        Ok(())
    }

    /// The project files other programs changed since the last call (`None`:
    /// nothing changed, or no watcher runs; see [`EditorCore::watch_disk`]).
    pub fn take_disk_changes(&self) -> Option<watcher::FileChanges> {
        self.disk_watcher.as_ref()?.take()
    }

    /// Looks at the project files the script checker's names and tags came
    /// from and reads them again when another program changed one (the GUI
    /// calls this when the disk watcher wakes it and about once a second; see
    /// [`find_lint`]). Returns `true` when the names or tags changed, so
    /// open scripts should be checked again.
    pub fn watch_project_names(&self) -> bool {
        self.find_names
            .watch(self.assets.as_ref(), &self.project_dir)
    }

    /// Changes whenever a script file may have changed: the editor wrote,
    /// renamed or deleted one, or another program did
    /// ([`EditorCore::scripts_changed_on_disk`]). Open script tabs check
    /// themselves again when it moves, so a change to a module they import
    /// (a new enum variant, a removed function) shows at once.
    pub fn scripts_version(&self) -> u64 {
        SCRIPT_FILES_GENERATION.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Tells the editor that script files changed on disk (the GUI's
    /// watcher saw it; renames and deletes made by the editor count too):
    /// moves [`EditorCore::scripts_version`] on.
    pub fn scripts_changed_on_disk(&self) {
        script_files_changed();
    }

    /// Changes whenever the project's names or tags as the script checker
    /// knows them change (see [`EditorCore::watch_project_names`]).
    pub fn project_names_version(&self) -> u64 {
        self.find_names.version()
    }

    /// Warnings about a script that compiles which need the project to
    /// find: a `world.find("Name")` that no scene or prefab has an entity
    /// for (see [`find_lint`]), an input action, audio bus, file path or
    /// other name the project does not define (see [`name_check`]).
    pub(crate) fn project_lints(
        &self,
        path: &str,
        source: &str,
        module: &spark::Module<ember_runtime::GameState>,
    ) -> Vec<ScriptDiagnostic> {
        let mut worlds = vec![&self.world];
        if let Some(play) = &self.play {
            worlds.push(&play.sim.state.world);
        }
        let mut diags = find_lint::find_warnings(
            &self.find_names,
            self.assets.as_ref(),
            &worlds,
            path,
            source,
        );
        let literals = module.named_literals();
        if !literals.is_empty() {
            let project = self.find_names.project(self.assets.as_ref());
            diags.extend(name_check::name_warnings(
                literals,
                source,
                path,
                &project,
                &self.project_name_facts(),
                self.assets.as_ref(),
            ));
            diags.sort_by_key(|d| (d.line, d.col));
        }
        diags
    }

    /// The names the project's settings define, for [`name_check`]: input
    /// actions and contexts, audio buses, collision layers.
    fn project_name_facts(&self) -> name_check::ProjectFacts {
        let map = self.input_action_map().ok();
        let mut buses: std::collections::BTreeSet<String> =
            ember_runtime::audio::bus::BUILTIN_BUSES
                .iter()
                .map(|(n, _)| (*n).to_string())
                .collect();
        buses.extend(self.manifest.audio.buses.iter().map(|b| b.name.clone()));
        name_check::ProjectFacts {
            actions: map.as_ref().map(|m| m.names().into_iter().collect()),
            contexts: map
                .as_ref()
                .map(|m| m.context_names().into_iter().collect()),
            buses,
            layers: self
                .manifest
                .simulation
                .collision_layers
                .iter()
                .filter(|l| !l.is_empty())
                .cloned()
                .collect(),
            input_file: self.input_actions_path(),
        }
    }

    /// Compiles every script in the project.
    pub fn check_all_scripts(&self) -> Vec<ScriptDiagnostic> {
        self.checker.check_all(self.assets.as_ref())
    }

    /// Every error and warning of every script in the project, the project
    /// checks included (unknown entity names, tags, fields, input actions,
    /// file paths, ...): what `ember-editor check` prints. Sorted by path
    /// and position.
    pub fn lint_all_scripts(&self) -> Vec<ScriptDiagnostic> {
        let mut paths: Vec<String> = self
            .assets
            .list()
            .into_iter()
            .filter(|p| p.ends_with(".spk"))
            .collect();
        paths.sort();
        let mut out = Vec::new();
        for path in paths {
            match self.assets.read_string(&path) {
                Ok(source) => out.extend(self.lint_script_source(&path, &source)),
                Err(e) => out.push(ScriptDiagnostic {
                    path: path.clone(),
                    line: 0,
                    col: 0,
                    end_col: 0,
                    severity: ember_runtime::ScriptSeverity::Error,
                    message: e.to_string(),
                    help: Vec::new(),
                    suggestion: None,
                    replaces: None,
                    rendered: format!("error: {path}: {e}"),
                    unnecessary: false,
                    removal: None,
                }),
            }
        }
        out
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
        let before = self.assets.read_string(&path).ok();
        self.write_asset_text(&path, source)?;
        self.script_saved(&path);
        // The console lists what the saved version has (nothing when it
        // compiles: earlier errors of the script are removed).
        self.report_script_problems(&path, &diags);
        // Breakpoints stay on their statements.
        if let Some(before) = before {
            self.rebase_breakpoints(&path, &before, source);
        }
        if editor_script(&path).is_some() {
            // An editor plugin (or a module one imports): reload it now.
            self.reload_changed_plugins();
        } else if diags.is_empty()
            && let Some(play) = &mut self.play
        {
            let _ = play.sim.hot_reload(&path, source);
        }
        Ok(diags)
    }

    /// Saves an editor buffer of a script that was loaded (or last saved)
    /// as `based_on`, like [`EditorCore::write_script`], but only while the
    /// file still holds exactly that: a file changed since by another
    /// program or person is refused with [`EditorError::Conflict`] and left
    /// alone, so saving never replaces a change made elsewhere. A missing
    /// file is written (saving recreates it).
    pub fn save_script_buffer(
        &mut self,
        path: &str,
        source: &str,
        force: bool,
        based_on: &str,
    ) -> EditorResult<Vec<ScriptDiagnostic>> {
        let normalized = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if self.assets.exists(&normalized) {
            let current = self
                .assets
                .read(&normalized)
                .map_err(|e| EditorError::Io(format!("{normalized}: {e}")))?;
            if current != based_on.as_bytes() {
                return Err(EditorError::Conflict(format!(
                    "`{normalized}` changed on disk after you opened it; reload it, or keep your version and save again"
                )));
            }
        }
        self.write_script(&normalized, source, force)
    }

    /// Exported fields of a script (name, type, default), compiled from disk.
    /// Returns an empty list if the script is missing or does not compile.
    pub fn script_exports(&self, path: &str) -> Vec<spark::ExportInfo> {
        let Ok(source) = self.assets.read_string(path) else {
            return Vec::new();
        };
        let hash = spark::source_hash(&source);
        let dep_changed = |deps: &[(String, Option<u64>)]| {
            deps.iter().any(|(p, h)| {
                let now = self
                    .assets
                    .read(p)
                    .ok()
                    .map(|b| spark::source_hash(&String::from_utf8_lossy(&b)));
                now != *h
            })
        };
        if let Some(cached) = self.export_cache.borrow().get(path)
            && cached.hash == hash
            && !dep_changed(&cached.deps)
        {
            return cached.exports.clone();
        }
        let recorder = RecordingSource {
            inner: self.assets.as_ref(),
            reads: Default::default(),
        };
        let (exports, interface, structs, errors) =
            match self.checker.compile_in(&recorder, path, &source) {
                Ok(m) => (
                    m.exports().to_vec(),
                    Some(m.interface().clone()),
                    m.structs().to_vec(),
                    Vec::new(),
                ),
                Err(diags) => {
                    let errors: Vec<ScriptDiagnostic> = diags
                        .into_iter()
                        .filter(ScriptDiagnostic::is_error)
                        .collect();
                    (Vec::new(), None, Vec::new(), errors)
                }
            };
        self.script_error_reports
            .borrow_mut()
            .insert(path.to_string(), errors.clone());
        let deps = recorder
            .reads
            .into_inner()
            .unwrap_or_default()
            .into_iter()
            .filter(|(p, _)| p != path)
            .collect();
        self.export_cache.borrow_mut().insert(
            path.to_string(),
            CachedExports {
                hash,
                deps,
                exports: exports.clone(),
                interface,
                used_entities: None,
                structs,
                errors,
            },
        );
        exports
    }

    /// The compile errors of a script as it is on disk (empty when it
    /// compiles or is missing). Cached with [`EditorCore::script_exports`];
    /// the inspector shows the first on every object using the script.
    pub fn script_compile_errors(&self, path: &str) -> Vec<ScriptDiagnostic> {
        let _ = self.script_exports(path);
        self.export_cache
            .borrow()
            .get(path)
            .map(|c| c.errors.clone())
            .unwrap_or_default()
    }

    /// Puts the compile errors found since the last call into the console
    /// (each listed once, like a save's; a script that compiles again takes
    /// its old errors out), after checking the scripts of the edited scene
    /// at most once a second. A script with errors can then not sit on an
    /// object with only a quiet inspector hint: the console counts it. Hosts
    /// call it every frame ([`EditorCore::tick`]).
    pub fn pump_script_errors(&mut self) {
        let due = self
            .last_script_scan
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1));
        if due && self.play.is_none() {
            self.last_script_scan = Some(std::time::Instant::now());
            let mut paths = std::collections::BTreeSet::new();
            for script in self
                .world
                .ecs()
                .query::<&ember_runtime::core::Script>()
                .iter()
            {
                for entry in script.entries() {
                    if !entry.path.is_empty() {
                        paths.insert(entry.path);
                    }
                }
            }
            for path in &paths {
                let _ = self.script_exports(path);
            }
        }
        let reports = std::mem::take(&mut *self.script_error_reports.borrow_mut());
        for (path, errors) in reports {
            let current: Vec<&str> = errors.iter().map(|d| d.rendered.as_str()).collect();
            self.log.retain(|e| {
                !(is_compile_problem(e, &path) && e.level == LogLevel::Error)
                    || current.contains(&e.message.as_str())
            });
            for message in current {
                let listed = self.log.entries().any(|e| {
                    e.level == LogLevel::Error && e.source == path && e.message == message
                });
                if !listed {
                    self.log.push(LogLevel::Error, path.clone(), message);
                }
            }
        }
    }

    /// The `export var name: entity` fields of a script that its code uses
    /// (reads or calls methods on anywhere besides the declaration). The
    /// inspector marks such a field "not set" while no entity is assigned:
    /// `target.send(...)` on it would reach no one. A field the code checks
    /// with `name.valid()` is optional by design (a title screen's `hud`,
    /// hidden only when there is one) and left out. Cached with
    /// [`EditorCore::script_exports`].
    pub fn script_used_entity_exports(&self, path: &str) -> std::collections::BTreeSet<String> {
        let exports = self.script_exports(path);
        let entity: Vec<&str> = exports
            .iter()
            .filter(|e| e.ty == spark::Type::Entity)
            .map(|e| e.name.as_str())
            .collect();
        if entity.is_empty() {
            return Default::default();
        }
        if let Some(used) = self
            .export_cache
            .borrow()
            .get(path)
            .and_then(|c| c.used_entities.clone())
        {
            return used;
        }
        let Ok(source) = self.assets.read_string(path) else {
            return Default::default();
        };
        let index = self.script_symbols(path, &source, &std::collections::HashMap::new());
        let used: std::collections::BTreeSet<String> = entity
            .into_iter()
            .filter(|name| {
                index.occurrences.iter().any(|o| {
                    !o.declaration
                        && o.key.kind == spark::symbols::SymbolKind::Global
                        && o.key.name == *name
                        && o.key.file == path
                })
            })
            .filter(|name| !checks_valid(&source, name))
            .map(str::to_string)
            .collect();
        if let Some(c) = self.export_cache.borrow_mut().get_mut(path) {
            c.used_entities = Some(used.clone());
        }
        used
    }

    /// The project's named collision layers (bit `i` is the name at index
    /// `i`).
    pub fn collision_layers(&self) -> &[String] {
        &self.manifest.simulation.collision_layers
    }

    /// Validates and stores the project's collision layer names in the
    /// manifest (saved to disk). A running game picks them up immediately
    /// for `physics.layer`; colliders keep their numeric layer bits.
    pub fn set_collision_layers(&mut self, names: Vec<String>) -> EditorResult<()> {
        let layers = ember_runtime::core::CollisionLayers::new(&names)
            .map_err(|e| invalid(e.to_string()))?;
        let mut manifest = self.manifest.clone();
        manifest.simulation.collision_layers = names;
        manifest
            .save(&self.project_dir)
            .map_err(|e| EditorError::Io(e.to_string()))?;
        self.manifest = manifest;
        if let Some(play) = &mut self.play {
            play.sim.state.set_collision_layers(layers);
        }
        Ok(())
    }

    // ------------------------------------------------------------ play mode

    /// Chooses the game view's size (see [`game_resolution`]). Without a
    /// GUI to lay the view out, a running game gets the size at once.
    pub fn set_game_resolution(
        &mut self,
        resolution: game_resolution::GameResolution,
    ) -> EditorResult<()> {
        let resolution = resolution.validate().map_err(invalid)?;
        self.game_resolution = resolution;
        if self.game_screen.is_none()
            && let Some(play) = &mut self.play
            && let Some((screen, scale)) = resolution.headless_screen()
        {
            play.sim.state.screen_size = screen;
            play.sim.state.scale_factor = scale;
        }
        Ok(())
    }

    /// Enters play mode with a copy of the edited scene.
    pub fn start_play(&mut self) -> EditorResult<()> {
        self.start_play_with(|_| {})
    }

    /// [`EditorCore::start_play`], calling `prepare` on the game's copy of
    /// the scene before any script's `on_start` runs (Play From Here moves
    /// the player there). Does nothing when already playing.
    pub fn start_play_with(
        &mut self,
        prepare: impl FnOnce(&mut ember_runtime::state::GameState),
    ) -> EditorResult<()> {
        if self.play.is_some() {
            return Ok(());
        }
        if let Some(path) = self.prefab_mode() {
            return Err(EditorError::State(format!(
                "close the prefab `{path}` before playing"
            )));
        }
        self.end_edit();
        self.stop_sound_preview();
        self.stop_sequence_audio();
        // The game shows the whole scene: a local view ends (the camera goes back).
        self.leave_local_view();
        // The game rebuilds linked instances from their prefabs and the
        // overrides, which must therefore be current.
        self.prefabs.sync_all(&mut self.world);
        let mut audio = if self.audio_enabled {
            Audio::new()
        } else {
            Audio::silent()
        };
        // Every sound the game starts gets a console line, also one that ends within a
        // frame (`sound_log`).
        audio.record_starts(true);
        let assets: Arc<dyn AssetSource> = self.assets.clone();
        let scene = self.scene_file();
        let mut sim = Simulation::new(&scene, assets, audio, &self.manifest.simulation)
            .map_err(EditorError::State)?;
        // Headless clients play the same scene, unsaved edits included.
        let client_scene = (self.play_clients.count > 0).then(|| scene.clone());
        // `scene.current()` names the edited scene's file, as in the player,
        // and loading it (a restart) loads the scene being played, with its
        // unsaved edits, not the file on disk.
        sim.set_scene_path(&self.scene_path);
        if !self.scene_path.is_empty() {
            sim.set_scene_override(&self.scene_path, scene)
                .map_err(EditorError::State)?;
        }
        let start = self.log.info("editor", "play mode started");
        // The console's Collapse keeps each play session's counts apart.
        if self.play_session_starts.len() >= MAX_PLAY_SESSIONS {
            self.play_session_starts.remove(0);
        }
        self.play_session_starts.push(start);
        // A bake captures and saves the edited scene; the game's world must not receive it.
        self.cancel_irradiance_bake_for("play mode started");
        self.cancel_lightmap_bake_for("play mode started");
        self.warn_about_triggers();
        sim.configure_audio(&self.manifest.audio);
        sim.set_save_backend(self.play_save_backend_with_cloud()?);
        sim.state.steam = self.simulated_steam();
        // The viewport's renderer simulates GPU emitters, as in the player.
        sim.state.particles.set_gpu(self.gpu_particles());
        self.configure_debugger(&mut sim);
        let port = self.prepare_play_host(&mut sim);
        // The game starts at the game view's size (the GUI's layout, or
        // the chosen size headless).
        if let Some((screen, scale)) = self
            .game_screen
            .or_else(|| self.game_resolution.headless_screen())
        {
            sim.state.screen_size = screen;
            sim.state.scale_factor = scale;
        }
        prepare(&mut sim.state);
        sim.start();
        let clients = match (port, &client_scene) {
            (Some(port), Some(scene)) => self.start_play_clients(port, scene),
            _ => Vec::new(),
        };
        self.play_log_seq = 0;
        self.sound_watch.reset();
        let mut machines = state_machines::MachineMonitor::default();
        machines.sample(sim.state.state_machines(), sim.state.time.elapsed);
        self.play = Some(PlayState {
            sim,
            paused: false,
            clients,
            machines,
        });
        // `on_start` may already have stopped at a breakpoint.
        self.note_debug_pause(false);
        self.pump_play_log();
        Ok(())
    }

    /// The running game's state machines (`ember/state_machine.spk`) with
    /// their current state, time in it and recent transitions, by entity
    /// (all of them when `entity` is `None`). Empty outside play mode.
    pub fn state_machines(&self, entity: Option<EntityId>) -> Vec<&state_machines::MachineEntry> {
        let Some(play) = &self.play else {
            return Vec::new();
        };
        match entity {
            Some(e) => play.machines.of_entity(e).collect(),
            None => play.machines.machines().collect(),
        }
    }

    /// Log sequence numbers at which the latest play sessions began,
    /// ascending (the console's Collapse groups within one session).
    pub fn play_session_starts(&self) -> &[u64] {
        &self.play_session_starts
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

    /// Every runtime error the running game's scripts raised (counted
    /// before the console's flood control), with the latest one; `None`
    /// outside play mode.
    pub fn play_errors(&self) -> Option<&ember_runtime::ScriptErrorSummary> {
        self.play.as_ref().map(|p| p.sim.scripts().errors())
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

    /// Drops what the viewport forwarded to a paused game (see
    /// `Simulation::absorb_paused_input`). The GUI calls this every frame;
    /// RPC clients that queue input and step a paused game do not.
    pub fn absorb_paused_input(&mut self) {
        if let Some(play) = &mut self.play
            && play.paused
        {
            play.sim.absorb_paused_input();
        }
    }

    /// Advances play mode by real time (no-op when paused, stopped in the
    /// debugger or not playing) and, in edit mode, the live particle preview.
    pub fn tick(&mut self, real_dt: f64) {
        let was = self.is_debug_paused();
        if let Some(play) = &mut self.play {
            if play.paused || play.sim.is_debug_paused() {
                // Unpausable audio (the `ui` bus) keeps playing.
                play.sim.idle_audio(real_dt);
            } else {
                play.sim.frame(real_dt);
                net_play::step_clients(&mut play.clients, real_dt);
                play.machines
                    .sample(play.sim.state.state_machines(), play.sim.state.time.elapsed);
            }
        }
        self.note_debug_pause(was);
        self.prune_local_view();
        self.tick_plugins();
        self.pump_script_errors();
        self.tick_particle_preview(real_dt);
        self.pump_play_log();
        self.update_sound_preview(real_dt);
        self.update_sequence_audio(real_dt);
        // One editor tick is one profiler frame (see `profiler.start`).
        self.end_profiler_frame();
    }

    /// Ends the profiler frame (with this frame's counters) and lets the
    /// Profiler window's session take it.
    fn end_profiler_frame(&mut self) {
        if ember_runtime::core::profiler::is_enabled() {
            match &self.play {
                Some(play) => profiling::record_counters(
                    play.sim.state.world.len(),
                    Some(play.sim.state.physics.body_count()),
                ),
                None => profiling::record_counters(self.world.len(), None),
            }
        }
        ember_runtime::core::profiler::end_frame();
        self.profiler.update();
    }

    /// Steps play mode by `frames` frames of `dt` seconds, even if paused.
    pub fn step(&mut self, frames: u32, dt: f64) -> EditorResult<()> {
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode: start play mode first".into()))?;
        if !(dt.is_finite() && dt > 0.0 && dt <= 1.0) {
            return Err(invalid("dt must be in (0, 1]"));
        }
        if play.sim.is_debug_paused() {
            return Err(EditorError::State(
                "a script is paused in the debugger: continue or step it first".into(),
            ));
        }
        for _ in 0..frames {
            if let Some(play) = &mut self.play {
                play.sim.step_frames(1, dt);
                net_play::step_clients(&mut play.clients, dt);
                play.machines
                    .sample(play.sim.state.state_machines(), play.sim.state.time.elapsed);
            }
            self.end_profiler_frame();
        }
        self.note_debug_pause(false);
        self.pump_play_log();
        Ok(())
    }

    /// Copies new play-mode log entries into the editor log, plus a line per
    /// sound the game started.
    fn pump_play_log(&mut self) {
        if let Some(play) = &self.play {
            for e in play.sim.state.log.since(self.play_log_seq) {
                self.play_log_seq = e.seq;
                if is_compile_problem(&e, &e.source) && self.has_problem_entry(&e) {
                    // Already listed (the editor reported the same save).
                    continue;
                }
                if e.level == LogLevel::Info && e.message.starts_with("hot reloaded") {
                    // It compiles again: its old compile errors are history.
                    let path = e.source.clone();
                    self.log.retain(|old| !is_compile_problem(old, &path));
                }
                self.log.push_quiet(e.level, e.source, e.message);
            }
        }
        self.log_new_sounds();
    }

    /// Is this compile problem already in the console?
    fn has_problem_entry(&self, entry: &ember_runtime::LogEntry) -> bool {
        self.log.entries().any(|old| {
            old.level == entry.level && old.source == entry.source && old.message == entry.message
        })
    }

    /// Makes the console list `diags` as the compile problems `path` has now
    /// (call after a save checked it, in the editor or another program):
    /// its earlier compile errors and warnings that are gone are removed, so
    /// the console's error count is the project's current problems, and one
    /// already listed is not logged again (the running game's hot reload
    /// reports the same save). Entries look like the game's own: the
    /// script as source, the checker's rendered text with its excerpt.
    pub fn report_script_problems(&mut self, path: &str, diags: &[ScriptDiagnostic]) {
        let current: Vec<(LogLevel, &str)> = diags
            .iter()
            .map(|d| {
                let level = if d.is_error() {
                    LogLevel::Error
                } else {
                    LogLevel::Warn
                };
                (level, d.rendered.as_str())
            })
            .collect();
        self.log.retain(|e| {
            !is_compile_problem(e, path)
                || current
                    .iter()
                    .any(|(l, m)| *l == e.level && *m == e.message)
        });
        for (level, message) in current {
            let listed = self
                .log
                .entries()
                .any(|e| e.level == level && e.source == path && e.message == message);
            if !listed {
                self.log.push(level, path, message);
            }
        }
    }

    /// Hot-reloads assets changed on disk: scripts (and sounds, models,
    /// prefabs) of the running game, prefab instances of the edited scene.
    /// Same as [`EditorCore::poll_asset_changes`]; hosts call it a few times
    /// per second.
    pub fn reload_changed_scripts(&mut self) -> Vec<String> {
        let mut changed = self.reload_changed_plugins();
        changed.extend(self.poll_asset_changes());
        changed
    }

    // ------------------------------------------------------------ export

    /// Exports the project as a standalone game for `target`, shipping the
    /// `player` executable (which must be built for that target), with the
    /// scripts compiled to native code when `native_scripts` (see
    /// `ember_runtime::export_scripts`). The report's shipping notes
    /// (signing, permissions, scripts left uncompiled) are logged as
    /// warnings so the console shows them.
    pub fn export(
        &mut self,
        out_dir: &Path,
        player: &Path,
        target: ExportTarget,
        native_scripts: bool,
    ) -> EditorResult<ExportReport> {
        if let Some(path) = self.prefab_mode() {
            return Err(EditorError::State(format!(
                "close the prefab `{path}` before exporting"
            )));
        }
        if self.dirty {
            self.save_scene(None)?;
        }
        let checker = &self.checker;
        let report = export_game(
            &ExportOptions {
                project_dir: self.project_dir.clone(),
                out_dir: out_dir.to_path_buf(),
                player_binary: player.to_path_buf(),
                target,
                native_scripts,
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
        if let Some(id) = &report.identifier_assigned {
            // The export wrote it into the manifest on disk; keep the
            // in-memory copy in sync so a later save does not drop it.
            self.manifest.identifier = id.clone();
            self.log.info("editor", identifier_message(id));
        }
        self.log.info("editor", export_summary(&report));
        for note in &report.notes {
            self.log.warn("export", note.clone());
        }
        Ok(report)
    }

    /// The zip an earlier export of `out_dir` left next to it (where
    /// [`EditorCore::zip_export`] writes), if there is one: after a new
    /// export it describes the old files, so every export path brings it
    /// up to date rather than leaving a stale zip to be shared by mistake.
    pub fn existing_zip(report: &ExportReport, out_dir: &Path) -> Option<PathBuf> {
        let path = default_zip_path(report, out_dir);
        path.is_file().then_some(path)
    }

    /// Zips the game `report` describes (exported into `out_dir`) for
    /// sharing, next to `out_dir` (see `ember_runtime::export_zip`).
    pub fn zip_export(&mut self, report: &ExportReport, out_dir: &Path) -> EditorResult<ZipReport> {
        let path = default_zip_path(report, out_dir);
        let z = zip_export(report, &path).map_err(|e| EditorError::Io(e.to_string()))?;
        self.log.info(
            "editor",
            format!(
                "Created {} ({}); send this file to share the game",
                z.path.display(),
                ember_runtime::build_info::format_size(z.bytes)
            ),
        );
        Ok(z)
    }
}

mod anim_graph;
pub mod anim_preview;
pub use anim_graph::GraphWrite;
mod animation;
mod export_text;
pub use export_text::{export_summary, export_summary_at, identifier_message};
mod navigation;
pub use navigation::{NavBakeReport, default_navmesh_path, default_navmesh_path_for};
mod import;
mod model_info;
mod model_transform;
pub use import::{
    CollisionImport, ColorSpace, IMPORT_SUFFIX, ImportFileOverride, ImportOptions, ImportReport,
    MAX_IMPORT_FILES, ModelImportOptions, ModelImportSettings, NormalsImport, TEXTURE_SIZES,
    TangentsImport, TextureCompression, TextureImportSettings, TextureInfo, UpAxis, collect_folder,
    default_import_dir, gltf_dependencies, has_import_settings, is_import_settings, is_model_path,
    is_texture_path, settings_path as import_settings_path,
};
pub use model_info::{
    ModelDimensions, ModelPart, ScaleSuggestion, file_dimensions, instance_model, kit_parts,
    metres as format_metres, placed_kit_stacked, spread_offsets,
};
mod material_graph;
pub use material_graph::{
    GraphCheck, MaterialGraphWrite, check_graph, check_graph_with, editable_graph_path,
    material_path_for, starter_graph,
};
mod materials;
pub(crate) use materials::lod_level_nodes;
mod sequence;
mod sequence_audio;
pub use materials::{
    EffectiveMaterial, ExtractedMaterials, MATTE_ROUGHNESS, MaterialSource, ModelMaterials,
    looks_like_glossy_plastic, reset_asset_tint,
};
pub use sequence::{
    SequenceAction, SequencePreview, SequenceRenderJob, SequenceRenderReport, SequenceWrite,
    add_camera_cut, encode_video, key_property, key_setting, key_transform, player_of, target_path,
    track_title,
};
pub use sequence_audio::{GRAIN_INTERVAL, GRAIN_SECONDS, MAX_CLIPS, MAX_GRAINS, SequenceSound};
mod rendering;
pub use rendering::{GradingTarget, probe_count, profile_path};
mod shaders;
pub use shaders::{
    PresetSummary, SHADER_TEMPLATE, ShaderCheck, ShaderParamInfo, ShaderSummary, is_color,
};
pub mod dynamic_gi;
pub mod lighting;
pub mod lighting_scenarios;
pub use lighting::{BakeState, BakeStep};
pub mod lightmaps;
pub use lightmaps::{LightmapBakeState, LightmapsReport};
mod vfx;
pub mod vfx_modules;
pub use vfx::{MAX_PREVIEW_STEP, ParticleAction};
#[cfg(test)]
mod data_safety_review_tests;
#[cfg(test)]
mod data_safety_tests;
#[cfg(test)]
mod level_tests;
#[cfg(test)]
mod prefab_regression_tests;
#[cfg(test)]
mod prefab_tests;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod tests;
mod ui;
#[cfg(test)]
mod vfx_tests;

pub use ui::{UiPreset, UiSnap, apply_native_size};

/// Does `text` hold entities copied (or cut) by the editor, as
/// [`EditorCore::copy_entities`] writes them? Front ends paste the system
/// clipboard only when it does, so text copied elsewhere afterwards never
/// pastes the entities copied before it.
pub fn is_entity_clipboard(text: &str) -> bool {
    text.len() <= MAX_CLIPBOARD_BYTES && ron::from_str::<ClipboardEntities>(text).is_ok()
}

/// Largest clipboard text pasted.
const MAX_CLIPBOARD_BYTES: usize = 16 * 1024 * 1024;

/// Clipboard payload for copied entities.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ClipboardEntities {
    prefabs: Vec<Prefab>,
    /// The scene the entities were copied from.
    #[serde(default)]
    scene: Option<String>,
    /// The original records when the entities were cut (a move).
    #[serde(default)]
    cut: Option<clipboard::CutRecords>,
}

/// Hash identifying a file's contents (external-change detection).
pub(crate) fn content_hash(bytes: &[u8]) -> u64 {
    ember_runtime::core::pak::fnv1a64(bytes)
}

/// Validates a project-relative path for writing: normalized, not hidden.
fn writable_path(assets: &FsAssetSource, path: &str) -> EditorResult<(String, PathBuf)> {
    let normalized = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
    // Hidden files and directories (.git, .ember, ...) are tool state,
    // never game assets; refusing them keeps automated clients from
    // planting e.g. git hooks.
    if normalized.split('/').any(|seg| seg.starts_with('.')) {
        return Err(invalid(format!(
            "refusing to write hidden path `{normalized}`"
        )));
    }
    let full = assets
        .full_path(&normalized)
        .map_err(|e| invalid(e.to_string()))?;
    // The watcher's echo of this change is not "outside the editor".
    script_files::note_editor_touch(&full);
    Ok((normalized, full))
}

/// Writes a project file (creating directories).
pub(crate) fn write_project_file(
    assets: &FsAssetSource,
    path: &str,
    bytes: &[u8],
) -> EditorResult<()> {
    let (_, full) = writable_path(assets, path)?;
    if let Some(dir) = full.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| EditorError::Io(format!("{}: {e}", dir.display())))?;
    }
    // Atomic: a crash mid-save keeps the previous scene/script intact.
    let written = ember_runtime::core::fsutil::atomic_write(&full, bytes)
        .map_err(|e| EditorError::Io(format!("{}: {e}", full.display())));
    find_lint::project_files_changed();
    if path.ends_with(".spk") {
        script_files_changed();
    }
    written
}

/// Bumped whenever a script file may have changed (see
/// [`EditorCore::scripts_version`]).
static SCRIPT_FILES_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn script_files_changed() {
    SCRIPT_FILES_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Deletes a project file (missing files are fine).
pub(crate) fn remove_project_file(assets: &FsAssetSource, path: &str) -> EditorResult<()> {
    let (_, full) = writable_path(assets, path)?;
    find_lint::project_files_changed();
    if path.ends_with(".spk") {
        script_files_changed();
    }
    match std::fs::remove_file(&full) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(EditorError::Io(format!("{}: {e}", full.display()))),
    }
}

/// `"Crate"` -> `"Crate (2)"`, `"Crate (2)"` -> `"Crate (3)"`, skipping names
/// already used by another entity.
pub fn unique_copy_name(world: &World, name: &str) -> String {
    let base = match name.rfind(" (") {
        Some(i) if name.ends_with(')') && name[i + 2..name.len() - 1].parse::<u32>().is_ok() => {
            &name[..i]
        }
        _ => name,
    };
    let taken: std::collections::HashSet<String> = world
        .entities()
        .into_iter()
        .map(|e| world.name(e))
        .collect();
    (2..)
        .map(|n| format!("{base} ({n})"))
        .find(|candidate| !taken.contains(candidate))
        .unwrap_or_else(|| base.to_string())
}

/// `path` after moving `from` (a file, or a folder and everything in it)
/// to `to`; `None` when the move does not affect it.
/// `text` with every `(from, to)` pair replaced; `None` if none occurs.
pub(crate) fn replace_references(text: &str, pairs: &[(String, String)]) -> Option<String> {
    if !pairs.iter().any(|(f, _)| text.contains(f.as_str())) {
        return None;
    }
    Some(
        pairs
            .iter()
            .fold(text.to_string(), |acc, (f, t)| acc.replace(f.as_str(), t)),
    )
}

/// Points every asset reference of a world's components and its settings
/// at `to` instead of `from` (a file, or a folder prefix). Returns whether
/// anything changed.
pub(crate) fn remap_world_references(
    world: &mut World,
    settings: &mut SceneSettings,
    from: &str,
    to: &str,
) -> bool {
    let remap = |s: &str| remap_path(s, from, to);
    let mut changed = false;
    for id in world.entities() {
        for kind in world.component_kinds(id).unwrap_or_default() {
            let Ok(mut j) = world.get_component_json(id, kind) else {
                continue;
            };
            if remap_strings(&mut j, &remap) {
                changed |= world.set_component_json(id, kind, j).is_ok();
            }
        }
    }
    if let Some(h) = &settings.environment.hdri
        && let Some(n) = remap(h)
    {
        settings.environment.hdri = Some(n);
        changed = true;
    }
    changed
}

pub(crate) fn remap_path(path: &str, from: &str, to: &str) -> Option<String> {
    if path == from {
        Some(to.to_string())
    } else {
        path.strip_prefix(from)
            .and_then(|rest| rest.strip_prefix('/'))
            .map(|rest| format!("{to}/{rest}"))
    }
}

/// Rewrites every string in `v` for which `f` returns a replacement.
/// Returns true if anything changed.
fn remap_strings(v: &mut serde_json::Value, f: &dyn Fn(&str) -> Option<String>) -> bool {
    match v {
        serde_json::Value::String(s) => match f(s) {
            Some(n) => {
                *s = n;
                true
            }
            None => false,
        },
        serde_json::Value::Array(a) => a.iter_mut().fold(false, |acc, x| remap_strings(x, f) | acc),
        serde_json::Value::Object(o) => o
            .values_mut()
            .fold(false, |acc, x| remap_strings(x, f) | acc),
        _ => false,
    }
}

/// Whether `source` calls `name.valid()` (the variable `name`, not a longer
/// one ending in it): the script handles the entity being missing.
fn checks_valid(source: &str, name: &str) -> bool {
    let needle = format!("{name}.valid()");
    source.match_indices(&needle).any(|(at, _)| {
        !source[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
    })
}
