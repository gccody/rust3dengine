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

/// How the game's window covers the screen when the game starts (Unity's
/// "Fullscreen Mode", Godot's window mode). Scripts can change it later with
/// `display.set_fullscreen`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowMode {
    /// A normal window of the default size.
    #[default]
    Windowed,
    /// A borderless window covering the whole monitor at the desktop
    /// resolution (fast alt-tab; what most games call "Fullscreen").
    Borderless,
    /// Exclusive fullscreen at the default resolution (the monitor switches
    /// video mode; borderless where the system does not support it).
    Exclusive,
}

impl WindowMode {
    /// Every mode, in menu order.
    pub const ALL: [WindowMode; 3] = [
        WindowMode::Windowed,
        WindowMode::Borderless,
        WindowMode::Exclusive,
    ];

    /// The name used in the manifest and over RPC.
    pub fn name(self) -> &'static str {
        match self {
            WindowMode::Windowed => "Windowed",
            WindowMode::Borderless => "Borderless",
            WindowMode::Exclusive => "Exclusive",
        }
    }

    /// Parses [`WindowMode::name`] (case-insensitive; `"fullscreen"` is
    /// borderless).
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.trim();
        if name.eq_ignore_ascii_case("fullscreen") {
            return Some(WindowMode::Borderless);
        }
        Self::ALL
            .into_iter()
            .find(|m| m.name().eq_ignore_ascii_case(name))
    }
}

/// Smallest default window size accepted (logical pixels).
pub const MIN_WINDOW_SIZE: u32 = 320;
/// Largest default window size accepted (logical pixels).
pub const MAX_WINDOW_SIZE: u32 = 16384;

/// Window configuration for the game.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSettings {
    /// Title bar text.
    pub title: String,
    /// Initial client width in logical pixels (the resolution of
    /// [`WindowMode::Exclusive`]).
    pub width: u32,
    /// Initial client height in logical pixels.
    pub height: u32,
    /// Synchronize presentation with the display.
    pub vsync: bool,
    /// Start in borderless fullscreen. Superseded by [`WindowSettings::mode`]
    /// (manifests written before it set this); read through
    /// [`WindowSettings::start_mode`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fullscreen: bool,
    /// How the window starts (see [`WindowMode`]).
    pub mode: WindowMode,
    /// Allow the user to resize the window.
    pub resizable: bool,
    /// Keep the game running while its window is in the background (another
    /// window has the focus, or it is minimized). Off pauses the game and its
    /// sounds until the player comes back, like Unity's "Run In Background"
    /// unticked.
    pub run_in_background: bool,
}

impl Default for WindowSettings {
    fn default() -> Self {
        Self {
            title: "Ember Game".into(),
            width: 1280,
            height: 720,
            vsync: true,
            fullscreen: false,
            mode: WindowMode::Windowed,
            resizable: true,
            run_in_background: true,
        }
    }
}

impl WindowSettings {
    /// How the window starts: [`WindowSettings::mode`], or borderless for a
    /// manifest that only set the older `fullscreen` flag.
    pub fn start_mode(&self) -> WindowMode {
        if self.fullscreen && self.mode == WindowMode::Windowed {
            WindowMode::Borderless
        } else {
            self.mode
        }
    }
}

/// An optional splash screen shown when the exported game starts, while its
/// first scene gets ready (Unity's Splash Image, Godot's boot splash).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplashSettings {
    /// A project image (PNG or JPEG) shown centred, scaled to fit; empty for
    /// none.
    pub image: String,
    /// Seconds the splash stays (at least; longer while the game loads).
    pub seconds: f32,
    /// Show the Ember logo with "Made with Ember".
    pub made_with_ember: bool,
    /// Background colour behind the image (linear RGB 0..1).
    pub background: [f32; 3],
}

/// Longest splash screen accepted (seconds).
pub const MAX_SPLASH_SECONDS: f32 = 10.0;

impl Default for SplashSettings {
    fn default() -> Self {
        Self {
            image: String::new(),
            seconds: 2.0,
            made_with_ember: false,
            background: [0.03, 0.03, 0.035],
        }
    }
}

impl SplashSettings {
    /// Is there anything to show?
    pub fn enabled(&self) -> bool {
        !self.image.trim().is_empty() || self.made_with_ember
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

/// Behaviour and identity of the game's player executable that are not part
/// of the game's own code: what Escape does, and what a shipped game looks
/// like to the operating system (Unity's Player Settings, Godot's export
/// presets).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerSettings {
    /// What Escape does (see [`EscapeMenu`]).
    pub escape_menu: EscapeMenu,
    /// The game's icon: a square PNG in the project (256×256 or larger is
    /// best). It is the window's icon, the Windows executable's icon, the
    /// macOS app's icon and the Linux `.desktop` icon. Empty: Ember's icon.
    pub icon: String,
    /// The company or developer name (the Windows executable's details).
    pub company: String,
    /// The copyright line, e.g. "© 2026 Slime Studio" (the Windows
    /// executable's details, the macOS app's Get Info).
    pub copyright: String,
    /// The splash screen (see [`SplashSettings`]).
    pub splash: SplashSettings,
}

/// Longest company name and copyright line accepted (characters).
pub const MAX_PUBLISHER_LEN: usize = 200;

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
    /// Steam: the App ID, achievements, stats, leaderboards and DLC
    /// (left out of the file while unused).
    #[serde(skip_serializing_if = "crate::steam::SteamSettings::is_default")]
    pub steam: crate::steam::SteamSettings,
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
            steam: crate::steam::SteamSettings::default(),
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
    fn window_modes_and_old_fullscreen_manifests() {
        let m = ProjectManifest::default();
        assert_eq!(m.window.start_mode(), WindowMode::Windowed);
        assert!(m.window.run_in_background);
        // Manifests from before `mode` keep starting borderless.
        let old = ProjectManifest::from_ron("(window: (fullscreen: true))").unwrap();
        assert_eq!(old.window.start_mode(), WindowMode::Borderless);
        let m = ProjectManifest::from_ron("(window: (mode: Exclusive, width: 1920, height: 1080))")
            .unwrap();
        assert_eq!(m.window.start_mode(), WindowMode::Exclusive);
        let text = m.to_ron().unwrap();
        assert!(
            !text.contains("fullscreen"),
            "the old flag is not written: {text}"
        );
        assert_eq!(ProjectManifest::from_ron(&text).unwrap(), m);
        for mode in WindowMode::ALL {
            assert_eq!(WindowMode::from_name(mode.name()), Some(mode));
        }
        assert_eq!(
            WindowMode::from_name("fullscreen"),
            Some(WindowMode::Borderless)
        );
        assert_eq!(WindowMode::from_name("tiny"), None);
    }

    #[test]
    fn shipping_settings_round_trip() {
        let mut m = ProjectManifest::default();
        assert!(!m.player.splash.enabled(), "no splash by default");
        assert!(m.player.icon.is_empty());
        m.player.icon = "assets/icon.png".into();
        m.player.company = "Slime Studio".into();
        m.player.copyright = "© 2026 Slime Studio".into();
        m.player.splash.made_with_ember = true;
        m.player.splash.seconds = 3.0;
        m.window.run_in_background = false;
        assert!(m.player.splash.enabled());
        let back = ProjectManifest::from_ron(&m.to_ron().unwrap()).unwrap();
        assert_eq!(back, m);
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
