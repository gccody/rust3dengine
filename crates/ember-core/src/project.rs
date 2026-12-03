//! The project manifest (`ember.project.ron`) and project scaffolding.

use std::path::{Path, PathBuf};

use glam::Vec3;
use ron::ser::PrettyConfig;
use serde::{Deserialize, Serialize};

use crate::World;
use crate::audio::AudioProjectSettings;
use crate::components::*;
use crate::scene::{SceneError, SceneFile, SceneSettings};

/// File name of the project manifest inside a project directory.
pub const PROJECT_FILE: &str = "ember.project.ron";

/// Errors produced while loading or creating projects.
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    /// I/O failure.
    #[error("{path}: {source}")]
    Io {
        /// Path involved.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The manifest could not be parsed.
    #[error("invalid project manifest: {0}")]
    Parse(String),
    /// The directory already contains a project.
    #[error("{0} already contains a project")]
    AlreadyExists(PathBuf),
    /// Scene serialization failed.
    #[error(transparent)]
    Scene(#[from] SceneError),
}

/// Window configuration for the game.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSettings {
    /// Title bar text.
    pub title: String,
    /// Initial client width in logical pixels.
    pub width: u32,
    /// Initial client height in logical pixels.
    pub height: u32,
    /// Synchronize presentation with the display.
    pub vsync: bool,
    /// Start in borderless fullscreen.
    pub fullscreen: bool,
    /// Allow the user to resize the window.
    pub resizable: bool,
}

impl Default for WindowSettings {
    fn default() -> Self {
        Self {
            title: "Ember Game".into(),
            width: 1280,
            height: 720,
            vsync: true,
            fullscreen: false,
            resizable: true,
        }
    }
}

/// Fixed-step simulation settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SimulationSettings {
    /// Physics and `on_fixed_update` rate in Hz.
    pub fixed_hz: f64,
    /// Maximum fixed steps per rendered frame.
    pub max_steps_per_frame: u32,
    /// Instruction budget for one script hook invocation.
    pub script_instruction_budget: u64,
    /// Solver substeps per physics step (rapier's `num_solver_iterations`,
    /// clamped to 1..=16). More substeps stabilize stacks and joints; a
    /// single substep makes the step plain symplectic Euler
    /// (`v += a*dt; x += v*dt`), which keeps orbits under script-applied
    /// gravity forces from gaining energy. A constant force over `n`
    /// substeps moves a body by `v*dt + a*dt*dt*(n+1)/(2n)` per step.
    pub physics_substeps: u32,
    /// Input action map asset (see [`crate::actions`]). A missing file means
    /// the game defines no actions; a malformed one fails to start.
    pub input_actions: String,
    /// Named collision layers: the name at index `i` is layer bit `i`
    /// (see [`CollisionLayers`](crate::CollisionLayers)). At most 32.
    pub collision_layers: Vec<String>,
}

impl Default for SimulationSettings {
    fn default() -> Self {
        Self {
            fixed_hz: 60.0,
            max_steps_per_frame: 8,
            script_instruction_budget: 10_000_000,
            physics_substeps: 4,
            input_actions: crate::actions::DEFAULT_ACTIONS_PATH.into(),
            collision_layers: crate::physics::default_layer_names(),
        }
    }
}

/// What the Escape key does in a shipped game when the game's scripts do not
/// handle it themselves. Testers found exported games they could not leave
/// without the window's close button, so by default the player offers a
/// small built-in pause menu (Resume / Quit) — unless the game uses Escape
/// for its own pause menu, which the player detects (see
/// `ember_runtime::pause_menu`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EscapeMenu {
    /// The built-in pause menu, unless a script passes the Escape key's
    /// name to an `input.*` function, uses a binding string with Escape,
    /// defines `on_ui_cancel`, or an input action is bound to Escape.
    #[default]
    Auto,
    /// Always the built-in pause menu: scripts see Escape presses only
    /// while a UI text field is being edited (Escape cancels the edit).
    Always,
    /// Never: Escape goes to the game like any other key.
    Off,
}

/// Behaviour of the game's player executable that is not part of the
/// game's own code.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerSettings {
    /// What Escape does (see [`EscapeMenu`]).
    pub escape_menu: EscapeMenu,
}

/// The project manifest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectManifest {
    /// Game name (also used for the exported executable).
    pub name: String,
    /// Game version string.
    pub version: String,
    /// Scene loaded when the game starts.
    pub startup_scene: String,
    /// Window configuration.
    pub window: WindowSettings,
    /// Simulation configuration.
    pub simulation: SimulationSettings,
    /// Stable identity of the game for per-user data (save games,
    /// preferences, logs, crash reports), e.g. `"com.studio.mygame"`. Empty
    /// derives it from `name` (see [`ProjectManifest::data_identity`]).
    /// Changing it after release orphans the players' existing saves.
    pub identifier: String,
    /// Audio mixer and streaming configuration.
    pub audio: AudioProjectSettings,
    /// Player behaviour outside the game's code (the Escape menu).
    pub player: PlayerSettings,
}

impl Default for ProjectManifest {
    fn default() -> Self {
        Self {
            name: "Untitled".into(),
            version: "0.1.0".into(),
            startup_scene: "scenes/main.scene.ron".into(),
            window: WindowSettings::default(),
            simulation: SimulationSettings::default(),
            identifier: String::new(),
            audio: AudioProjectSettings::default(),
            player: PlayerSettings::default(),
        }
    }
}

/// Longest per-user data directory name derived by
/// [`ProjectManifest::data_identity`].
pub const MAX_IDENTITY_LEN: usize = 64;

/// Turns arbitrary text into a portable directory name: ASCII letters,
/// digits, `_` and interior `.` survive, every other run of characters
/// becomes one `-`; the result is lowercase, at most [`MAX_IDENTITY_LEN`]
/// bytes and never empty, `.`/`..` or a Windows device name.
pub fn sanitize_identity(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        if out.len() >= MAX_IDENTITY_LEN {
            break;
        }
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '.');
    if trimmed.is_empty() {
        "game".to_string()
    } else if crate::save::is_reserved_name(trimmed) {
        format!("game-{trimmed}")
    } else {
        trimmed.to_string()
    }
}

impl ProjectManifest {
    /// Parses a manifest.
    pub fn from_ron(text: &str) -> Result<Self, ProjectError> {
        ron::from_str(text).map_err(|e| ProjectError::Parse(e.to_string()))
    }

    /// Serializes the manifest.
    pub fn to_ron(&self) -> Result<String, ProjectError> {
        ron::ser::to_string_pretty(self, PrettyConfig::default().struct_names(false))
            .map_err(|e| ProjectError::Parse(e.to_string()))
    }

    /// The directory name of this game's per-user data: the sanitized
    /// [`identifier`](Self::identifier), or the sanitized `name` when no
    /// identifier is set.
    pub fn data_identity(&self) -> String {
        if self.identifier.trim().is_empty() {
            sanitize_identity(&self.name)
        } else {
            sanitize_identity(&self.identifier)
        }
    }

    /// Loads `dir/ember.project.ron`.
    pub fn load(dir: &Path) -> Result<Self, ProjectError> {
        let path = dir.join(PROJECT_FILE);
        let text =
            std::fs::read_to_string(&path).map_err(|source| ProjectError::Io { path, source })?;
        Self::from_ron(&text)
    }

    /// Saves to `dir/ember.project.ron` atomically (a crash mid-save keeps
    /// the previous manifest; see [`crate::fsutil`]).
    pub fn save(&self, dir: &Path) -> Result<(), ProjectError> {
        let path = dir.join(PROJECT_FILE);
        crate::fsutil::atomic_write(&path, self.to_ron()?.as_bytes())
            .map_err(|source| ProjectError::Io { path, source })
    }
}

/// Builds the default starter scene: a camera, a sun, a floor and a cube.
pub fn starter_scene() -> SceneFile {
    let mut w = World::new();
    let cam = w.spawn_named("Main Camera");
    w.insert(cam, Camera::default()).ok();
    w.insert(
        cam,
        Transform::from_translation(Vec3::new(0.0, 3.0, 8.0)).looking_at(Vec3::ZERO, Vec3::Y),
    )
    .ok();
    w.insert(cam, AudioListener::default()).ok();
    let sun = w.spawn_named("Sun");
    w.insert(sun, DirectionalLight::default()).ok();
    w.insert(
        sun,
        Transform::from_translation(Vec3::new(4.0, 8.0, 4.0)).looking_at(Vec3::ZERO, Vec3::Y),
    )
    .ok();
    let floor = w.spawn_named("Floor");
    w.insert(
        floor,
        Transform::IDENTITY.with_scale(Vec3::new(20.0, 1.0, 20.0)),
    )
    .ok();
    w.insert(
        floor,
        MeshRenderer::primitive(Primitive::Plane, Material::color(Vec3::splat(0.6))),
    )
    .ok();
    w.insert(
        floor,
        RigidBody {
            body_type: BodyType::Fixed,
            ..RigidBody::default()
        },
    )
    .ok();
    w.insert(
        floor,
        Collider {
            shape: ColliderShape::Box {
                half_extents: Vec3::new(0.5, 0.01, 0.5),
            },
            ..Collider::default()
        },
    )
    .ok();
    let cube = w.spawn_named("Cube");
    w.insert(cube, Transform::from_translation(Vec3::new(0.0, 0.5, 0.0)))
        .ok();
    w.insert(
        cube,
        MeshRenderer::primitive(Primitive::Cube, Material::color(Vec3::new(0.9, 0.3, 0.2))),
    )
    .ok();
    // Solid by default: a static box collider matching the mesh, so a new
    // player object collides with it instead of falling through.
    w.insert(cube, Collider::default()).ok();
    SceneFile::from_world(&w, "Main", SceneSettings::default())
}

/// Creates a new project skeleton in `dir` (which may exist but must not
/// already contain a manifest). Returns the manifest.
pub fn create_project(dir: &Path, name: &str) -> Result<ProjectManifest, ProjectError> {
    if dir.join(PROJECT_FILE).exists() {
        return Err(ProjectError::AlreadyExists(dir.to_path_buf()));
    }
    for sub in ["scenes", "scripts", "prefabs", "assets"] {
        let p = dir.join(sub);
        std::fs::create_dir_all(&p).map_err(|source| ProjectError::Io { path: p, source })?;
    }
    let manifest = ProjectManifest {
        name: name.to_string(),
        window: WindowSettings {
            title: name.to_string(),
            ..WindowSettings::default()
        },
        ..ProjectManifest::default()
    };
    let scene_path = dir.join(&manifest.startup_scene);
    crate::fsutil::atomic_write(&scene_path, starter_scene().to_ron()?.as_bytes()).map_err(
        |source| ProjectError::Io {
            path: scene_path,
            source,
        },
    )?;
    manifest.save(dir)?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_round_trip_and_defaults() {
        let m = ProjectManifest::default();
        let text = m.to_ron().unwrap();
        assert_eq!(ProjectManifest::from_ron(&text).unwrap(), m);
        let partial = ProjectManifest::from_ron(r#"(name: "Tetris")"#).unwrap();
        assert_eq!(partial.name, "Tetris");
        assert_eq!(partial.window.width, 1280);
        assert!(ProjectManifest::from_ron("(name: 5)").is_err());
    }

    #[test]
    fn escape_menu_defaults_to_auto_and_parses_every_choice() {
        assert_eq!(
            ProjectManifest::default().player.escape_menu,
            EscapeMenu::Auto
        );
        for (text, want) in [
            ("Auto", EscapeMenu::Auto),
            ("Always", EscapeMenu::Always),
            ("Off", EscapeMenu::Off),
        ] {
            let m = ProjectManifest::from_ron(&format!("(player: (escape_menu: {text}))")).unwrap();
            assert_eq!(m.player.escape_menu, want);
            assert_eq!(ProjectManifest::from_ron(&m.to_ron().unwrap()).unwrap(), m);
        }
        assert!(ProjectManifest::from_ron("(player: (escape_menu: Sometimes))").is_err());
    }

    #[test]
    fn data_identity_is_portable() {
        let mut m = ProjectManifest {
            name: "Cinderfall Arena!".into(),
            ..ProjectManifest::default()
        };
        assert_eq!(m.data_identity(), "cinderfall-arena");
        m.identifier = "com.Studio.Game".into();
        assert_eq!(m.data_identity(), "com.studio.game");
        assert_eq!(sanitize_identity("../../etc"), "etc");
        assert_eq!(sanitize_identity(""), "game");
        assert_eq!(sanitize_identity(".."), "game");
        assert_eq!(sanitize_identity("CON"), "game-con");
        assert_eq!(sanitize_identity("ゲーム"), "game");
        assert!(sanitize_identity(&"x".repeat(500)).len() <= MAX_IDENTITY_LEN);
        let m = ProjectManifest::from_ron(r#"(name: "A")"#).unwrap();
        assert_eq!(m.simulation.input_actions, "input.ron");
        assert_eq!(m.identifier, "");
    }

    #[test]
    fn physics_substeps_default_and_override() {
        assert_eq!(SimulationSettings::default().physics_substeps, 4);
        let m = ProjectManifest::from_ron(r#"(simulation: (physics_substeps: 1))"#).unwrap();
        assert_eq!(m.simulation.physics_substeps, 1);
        assert_eq!(
            m.simulation.fixed_hz, 60.0,
            "other fields keep their defaults"
        );
    }

    #[test]
    fn create_and_load_project() {
        let dir = tempfile::tempdir().unwrap();
        let m = create_project(dir.path(), "My Game").unwrap();
        assert_eq!(m.window.title, "My Game");
        for sub in ["scenes", "scripts", "prefabs", "assets"] {
            assert!(dir.path().join(sub).is_dir());
        }
        let loaded = ProjectManifest::load(dir.path()).unwrap();
        assert_eq!(loaded, m);
        let text = std::fs::read_to_string(dir.path().join(&m.startup_scene)).unwrap();
        let scene = SceneFile::from_ron(&text).unwrap();
        let world = scene.to_world().unwrap();
        assert!(world.find_by_name("Main Camera").is_some());
        assert!(matches!(
            create_project(dir.path(), "Again"),
            Err(ProjectError::AlreadyExists(_))
        ));
    }

    #[test]
    fn load_missing_project_fails() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            ProjectManifest::load(dir.path()),
            Err(ProjectError::Io { .. })
        ));
    }

    #[test]
    fn starter_cube_is_solid() {
        let w = starter_scene().to_world().unwrap();
        let cube = w.find_by_name("Cube").unwrap();
        assert!(w.has::<Collider>(cube));
    }

    #[test]
    fn starter_scene_camera_faces_origin() {
        let w = starter_scene().to_world().unwrap();
        let cam = w.find_by_name("Main Camera").unwrap();
        let t = *w.get::<Transform>(cam).unwrap();
        let to_origin = (-t.translation).normalize();
        assert!(t.forward().dot(to_origin) > 0.999);
    }
}
