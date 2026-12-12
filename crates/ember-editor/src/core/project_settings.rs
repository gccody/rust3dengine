//! **File → Project Settings…**: the game's name, version, what Escape does,
//! and what the shipped game looks like (icon, publisher, splash screen, the
//! window it opens), edited in a dialog instead of in `ember.project.ron`.
//!
//! The export report used to end with "To turn it off, set `player: (escape_menu: Off)`
//! in ember.project.ron" — an instruction to hand-edit a file that a beginner had never
//! opened. The settings that matter to someone shipping a first game are edited here
//! (and over RPC, `project.settings` / `project.set_settings`), validated the way the
//! player and the exporter read them (an icon or splash image that does not decode is
//! refused here, not found out by players); the manifest is saved atomically, and a
//! running game keeps its settings until the next Play.

use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::project::{
    EscapeMenu, MAX_PUBLISHER_LEN, MAX_SPLASH_SECONDS, MAX_WINDOW_SIZE, MIN_WINDOW_SIZE,
    SplashSettings, WindowMode,
};
use ember_runtime::core::steam::SteamSettings;
use ember_runtime::game_icon::GameIcon;
use serde_json::{Value, json};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Longest game name and version accepted (bytes).
pub const MAX_SETTING_LEN: usize = 120;
/// Shortest splash screen accepted (seconds): shorter is a flash nobody reads.
pub const MIN_SPLASH_SECONDS: f32 = 0.5;

/// The project settings the dialog edits.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectSettings {
    /// The game's name (the exported executable is named after it).
    pub name: String,
    /// The game's version string.
    pub version: String,
    /// What Escape does in the exported game.
    pub escape_menu: EscapeMenu,
    /// The game's icon (a project image; empty: Ember's icon).
    pub icon: String,
    /// Company or developer name (the Windows executable's details).
    pub company: String,
    /// Copyright line (the Windows executable's details, the macOS app).
    pub copyright: String,
    /// How the window starts.
    pub window_mode: WindowMode,
    /// Default window width (logical pixels; the resolution in exclusive
    /// fullscreen).
    pub width: u32,
    /// Default window height.
    pub height: u32,
    /// Vertical sync on at start.
    pub vsync: bool,
    /// The player may resize the window.
    pub resizable: bool,
    /// Keep running while the window is in the background.
    pub run_in_background: bool,
    /// The splash screen.
    pub splash: SplashSettings,
    /// Steam: App ID, achievements, stats, leaderboards, DLC, cloud saves.
    pub steam: SteamSettings,
}

/// The scene-file name of an Escape choice (`"Auto"`, `"Always"`, `"Off"`).
pub fn escape_menu_name(m: EscapeMenu) -> &'static str {
    match m {
        EscapeMenu::Auto => "Auto",
        EscapeMenu::Always => "Always",
        EscapeMenu::Off => "Off",
    }
}

/// Parses [`escape_menu_name`] (case-insensitive).
pub fn parse_escape_menu(name: &str) -> Option<EscapeMenu> {
    [EscapeMenu::Auto, EscapeMenu::Always, EscapeMenu::Off]
        .into_iter()
        .find(|m| escape_menu_name(*m).eq_ignore_ascii_case(name.trim()))
}

/// Common window sizes offered next to the width and height fields.
pub const RESOLUTION_PRESETS: [(u32, u32); 6] = [
    (1280, 720),
    (1600, 900),
    (1920, 1080),
    (2560, 1440),
    (1024, 768),
    (800, 600),
];

impl ProjectSettings {
    /// JSON for RPC clients (the shape `project.set_settings` accepts).
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "version": self.version,
            "escape_menu": escape_menu_name(self.escape_menu),
            "icon": self.icon,
            "company": self.company,
            "copyright": self.copyright,
            "window": {
                "mode": self.window_mode.name(),
                "width": self.width,
                "height": self.height,
                "vsync": self.vsync,
                "resizable": self.resizable,
                "run_in_background": self.run_in_background,
            },
            "splash": {
                "image": self.splash.image,
                "seconds": self.splash.seconds,
                "made_with_ember": self.splash.made_with_ember,
                "background": self.splash.background,
            },
            "steam": serde_json::to_value(&self.steam).unwrap_or(Value::Null),
        })
    }
}

/// Checks a publisher text (company, copyright).
fn check_publisher(what: &str, text: &str) -> EditorResult<String> {
    let text = text.trim();
    if text.chars().count() > MAX_PUBLISHER_LEN {
        return Err(invalid(format!(
            "the {what} is at most {MAX_PUBLISHER_LEN} characters"
        )));
    }
    if text.chars().any(char::is_control) {
        return Err(invalid(format!(
            "the {what} cannot contain control characters"
        )));
    }
    Ok(text.to_string())
}

impl EditorCore {
    /// The project settings edited by **File → Project Settings…**.
    pub fn project_settings(&self) -> ProjectSettings {
        let m = &self.manifest;
        ProjectSettings {
            name: m.name.clone(),
            version: m.version.clone(),
            escape_menu: m.player.escape_menu,
            icon: m.player.icon.clone(),
            company: m.player.company.clone(),
            copyright: m.player.copyright.clone(),
            window_mode: m.window.start_mode(),
            width: m.window.width,
            height: m.window.height,
            vsync: m.window.vsync,
            resizable: m.window.resizable,
            run_in_background: m.window.run_in_background,
            splash: m.player.splash.clone(),
            steam: m.steam.clone(),
        }
    }

    /// Checks that `path` names an image the game can use as its icon or
    /// splash (`""` is fine: none). Returns the normalized path.
    fn check_image(&self, what: &str, path: &str) -> EditorResult<String> {
        let path = path.trim();
        if path.is_empty() {
            return Ok(String::new());
        }
        let path = normalize_path(path).map_err(|e| invalid(format!("{what}: {e}")))?;
        let bytes = self
            .assets
            .read(&path)
            .map_err(|e| invalid(format!("{what} {path}: {e}")))?;
        GameIcon::decode(&path, &bytes).map_err(|e| invalid(format!("{what}: {e}")))?;
        Ok(path)
    }

    /// Validates and stores the project settings in `ember.project.ron` (saved
    /// atomically). The window title follows the name unless it was set to
    /// something else. Returns whether anything changed.
    ///
    /// # Errors
    /// An empty or too long name, a too long version or publisher text, an
    /// icon or splash image that is missing or not an image, a window size
    /// or splash duration out of range, or a manifest that cannot be written.
    pub fn set_project_settings(&mut self, settings: ProjectSettings) -> EditorResult<bool> {
        let name = settings.name.trim();
        if name.is_empty() {
            return Err(invalid("the game needs a name"));
        }
        if name.len() > MAX_SETTING_LEN || settings.version.trim().len() > MAX_SETTING_LEN {
            return Err(invalid(format!(
                "names and versions are at most {MAX_SETTING_LEN} characters"
            )));
        }
        if name.chars().any(char::is_control) || settings.version.chars().any(char::is_control) {
            return Err(invalid(
                "names and versions cannot contain control characters",
            ));
        }
        let company = check_publisher("company", &settings.company)?;
        let copyright = check_publisher("copyright", &settings.copyright)?;
        let icon = self.check_image("the icon", &settings.icon)?;
        let splash_image = self.check_image("the splash image", &settings.splash.image)?;
        for (what, v) in [("width", settings.width), ("height", settings.height)] {
            if !(MIN_WINDOW_SIZE..=MAX_WINDOW_SIZE).contains(&v) {
                return Err(invalid(format!(
                    "the window {what} must be {MIN_WINDOW_SIZE} to {MAX_WINDOW_SIZE} pixels (got {v})"
                )));
            }
        }
        let seconds = settings.splash.seconds;
        if !seconds.is_finite() || !(MIN_SPLASH_SECONDS..=MAX_SPLASH_SECONDS).contains(&seconds) {
            return Err(invalid(format!(
                "the splash shows for {MIN_SPLASH_SECONDS} to {MAX_SPLASH_SECONDS} seconds"
            )));
        }
        let background = settings.splash.background;
        if background
            .iter()
            .any(|c| !c.is_finite() || !(0.0..=1.0).contains(c))
        {
            return Err(invalid(
                "the splash background colour has components from 0 to 1",
            ));
        }

        let steam_problems = settings.steam.problems();
        if !steam_problems.is_empty() {
            return Err(invalid(format!("Steam: {}", steam_problems.join("; "))));
        }

        let mut manifest = self.manifest.clone();
        let old_name = manifest.name.trim().to_string();
        let title = manifest.window.title.trim();
        if title.is_empty() || title == old_name || title == "Ember Game" {
            manifest.window.title = name.to_string();
        }
        manifest.name = name.to_string();
        manifest.version = settings.version.trim().to_string();
        manifest.player.escape_menu = settings.escape_menu;
        manifest.player.icon = icon;
        manifest.player.company = company;
        manifest.player.copyright = copyright;
        manifest.player.splash = SplashSettings {
            image: splash_image,
            seconds,
            made_with_ember: settings.splash.made_with_ember,
            background,
        };
        // `mode` replaces the older `fullscreen` flag.
        manifest.window.mode = settings.window_mode;
        manifest.window.fullscreen = false;
        manifest.window.width = settings.width;
        manifest.window.height = settings.height;
        manifest.window.vsync = settings.vsync;
        manifest.window.resizable = settings.resizable;
        manifest.window.run_in_background = settings.run_in_background;
        manifest.steam = settings.steam;
        if manifest == self.manifest {
            return Ok(false);
        }
        manifest
            .save(&self.project_dir)
            .map_err(|e| EditorError::Io(e.to_string()))?;
        self.manifest = manifest;
        // The editor's simulated Steam knows the new achievements and stats.
        self.sync_simulated_steam();
        Ok(true)
    }
}

/// Applies `project.set_settings` parameters to `settings`: every key is
/// optional; `window` and `splash` are objects with the keys
/// [`ProjectSettings::to_json`] returns.
///
/// # Errors
/// A parameter of the wrong type or an unknown name.
pub fn apply_json(settings: &mut ProjectSettings, p: &Value) -> Result<(), String> {
    let text = |v: &Value, name: &str| -> Result<Option<String>, String> {
        match v.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_str()
                .map(|s| Some(s.to_string()))
                .ok_or_else(|| format!("`{name}` must be a string")),
        }
    };
    let flag = |v: &Value, name: &str| -> Result<Option<bool>, String> {
        match v.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_bool()
                .map(Some)
                .ok_or_else(|| format!("`{name}` must be true or false")),
        }
    };
    let size = |v: &Value, name: &str| -> Result<Option<u32>, String> {
        match v.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| format!("`{name}` must be a whole number of pixels")),
        }
    };
    if let Some(v) = text(p, "name")? {
        settings.name = v;
    }
    if let Some(v) = text(p, "version")? {
        settings.version = v;
    }
    if let Some(m) = text(p, "escape_menu")? {
        settings.escape_menu =
            parse_escape_menu(&m).ok_or("`escape_menu` must be \"Auto\", \"Always\" or \"Off\"")?;
    }
    if let Some(v) = text(p, "icon")? {
        settings.icon = v;
    }
    if let Some(v) = text(p, "company")? {
        settings.company = v;
    }
    if let Some(v) = text(p, "copyright")? {
        settings.copyright = v;
    }
    if let Some(w) = p.get("window").filter(|w| !w.is_null()) {
        if !w.is_object() {
            return Err("`window` must be an object".into());
        }
        if let Some(m) = text(w, "mode")? {
            settings.window_mode = WindowMode::from_name(&m)
                .ok_or("`window.mode` must be \"Windowed\", \"Borderless\" or \"Exclusive\"")?;
        }
        if let Some(v) = size(w, "width")? {
            settings.width = v;
        }
        if let Some(v) = size(w, "height")? {
            settings.height = v;
        }
        if let Some(v) = flag(w, "vsync")? {
            settings.vsync = v;
        }
        if let Some(v) = flag(w, "resizable")? {
            settings.resizable = v;
        }
        if let Some(v) = flag(w, "run_in_background")? {
            settings.run_in_background = v;
        }
    }
    if let Some(st) = p.get("steam").filter(|s| !s.is_null()) {
        settings.steam = serde_json::from_value(st.clone())
            .map_err(|e| format!("`steam` must be the shape project.settings returns: {e}"))?;
    }
    if let Some(s) = p.get("splash").filter(|s| !s.is_null()) {
        if !s.is_object() {
            return Err("`splash` must be an object".into());
        }
        if let Some(v) = text(s, "image")? {
            settings.splash.image = v;
        }
        if let Some(v) = s.get("seconds").filter(|v| !v.is_null()) {
            settings.splash.seconds = v.as_f64().ok_or("`splash.seconds` must be a number")? as f32;
        }
        if let Some(v) = flag(s, "made_with_ember")? {
            settings.splash.made_with_ember = v;
        }
        if let Some(v) = s.get("background").filter(|v| !v.is_null()) {
            let c: Vec<f64> = v
                .as_array()
                .filter(|a| a.len() == 3)
                .and_then(|a| a.iter().map(Value::as_f64).collect())
                .ok_or("`splash.background` must be [r, g, b] (0 to 1)")?;
            settings.splash.background = [c[0] as f32, c[1] as f32, c[2] as f32];
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::project::ProjectManifest;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbaImage::from_pixel(w, h, image::Rgba([10, 200, 90, 255]))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn settings_are_saved_to_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut s = core.project_settings();
        assert_eq!(s.escape_menu, EscapeMenu::Auto);
        assert!(!core.set_project_settings(s.clone()).unwrap(), "unchanged");
        s.name = "  Coin Rush ".into();
        s.version = "1.2".into();
        s.escape_menu = EscapeMenu::Off;
        assert!(core.set_project_settings(s.clone()).unwrap());
        let saved = ProjectManifest::load(dir.path()).unwrap();
        assert_eq!(saved.name, "Coin Rush");
        assert_eq!(
            saved.window.title, "Coin Rush",
            "the title follows the name"
        );
        assert_eq!(saved.version, "1.2");
        assert_eq!(saved.player.escape_menu, EscapeMenu::Off);
        assert_eq!(core.project_settings().to_json()["escape_menu"], "Off");
        for bad in ["", "   ", "a\nb"] {
            let mut b = s.clone();
            b.name = bad.into();
            assert!(core.set_project_settings(b).is_err(), "{bad:?}");
        }
        let mut long = s.clone();
        long.name = "x".repeat(MAX_SETTING_LEN + 1);
        assert!(core.set_project_settings(long).is_err());
        assert_eq!(ProjectManifest::load(dir.path()).unwrap().name, "Coin Rush");
    }

    #[test]
    fn shipping_settings_are_validated_and_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        std::fs::create_dir_all(dir.path().join("art")).unwrap();
        std::fs::write(dir.path().join("art/icon.png"), png(256, 256)).unwrap();
        std::fs::write(dir.path().join("art/logo.png"), png(400, 100)).unwrap();
        std::fs::write(dir.path().join("art/notes.png"), b"not an image").unwrap();

        let mut s = core.project_settings();
        assert_eq!(s.window_mode, WindowMode::Windowed);
        assert!(s.run_in_background);
        s.icon = "art\\icon.png".into();
        s.company = " Slime Studio ".into();
        s.copyright = "© 2026 Slime Studio".into();
        s.window_mode = WindowMode::Exclusive;
        s.width = 1920;
        s.height = 1080;
        s.vsync = false;
        s.resizable = false;
        s.run_in_background = false;
        s.splash.image = "art/logo.png".into();
        s.splash.made_with_ember = true;
        s.splash.seconds = 3.0;
        assert!(core.set_project_settings(s.clone()).unwrap());
        let m = ProjectManifest::load(dir.path()).unwrap();
        assert_eq!(m.player.icon, "art/icon.png", "paths are normalized");
        assert_eq!(m.player.company, "Slime Studio");
        assert_eq!(m.player.copyright, "© 2026 Slime Studio");
        assert_eq!(m.window.mode, WindowMode::Exclusive);
        assert_eq!((m.window.width, m.window.height), (1920, 1080));
        assert!(!m.window.vsync && !m.window.resizable && !m.window.run_in_background);
        assert!(m.player.splash.enabled());
        assert_eq!(m.player.splash.seconds, 3.0);
        let json = core.project_settings().to_json();
        assert_eq!(json["window"]["mode"], "Exclusive");
        assert_eq!(json["splash"]["image"], "art/logo.png");

        // Each bad value is refused and nothing is saved.
        type Breaks = Box<dyn Fn(&mut ProjectSettings)>;
        let bad: Vec<(&str, Breaks)> = vec![
            ("missing icon", Box::new(|s| s.icon = "art/gone.png".into())),
            (
                "not an image",
                Box::new(|s| s.icon = "art/notes.png".into()),
            ),
            ("outside", Box::new(|s| s.icon = "../icon.png".into())),
            (
                "splash image",
                Box::new(|s| s.splash.image = "art/gone.png".into()),
            ),
            ("tiny window", Box::new(|s| s.width = 100)),
            ("huge window", Box::new(|s| s.height = MAX_WINDOW_SIZE + 1)),
            ("short splash", Box::new(|s| s.splash.seconds = 0.1)),
            ("long splash", Box::new(|s| s.splash.seconds = 60.0)),
            ("nan splash", Box::new(|s| s.splash.seconds = f32::NAN)),
            (
                "colour",
                Box::new(|s| s.splash.background = [0.0, 2.0, 0.0]),
            ),
            (
                "company",
                Box::new(|s| s.company = "x".repeat(MAX_PUBLISHER_LEN + 1)),
            ),
            ("copyright", Box::new(|s| s.copyright = "a\u{7}b".into())),
        ];
        for (what, change) in bad {
            let mut b = s.clone();
            change(&mut b);
            assert!(core.set_project_settings(b).is_err(), "{what}");
        }
        assert_eq!(ProjectManifest::load(dir.path()).unwrap(), m);

        // A custom window title is kept when the game is renamed.
        let mut m2 = core.manifest.clone();
        m2.window.title = "Slime Quest — Deluxe".into();
        m2.save(dir.path()).unwrap();
        core.manifest = m2;
        let mut renamed = core.project_settings();
        renamed.name = "Slime Quest 2".into();
        core.set_project_settings(renamed).unwrap();
        assert_eq!(core.manifest.window.title, "Slime Quest — Deluxe");
    }

    #[test]
    fn old_fullscreen_manifests_open_as_borderless_and_save_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut m = core.manifest.clone();
        m.window.fullscreen = true;
        m.save(dir.path()).unwrap();
        core.manifest = m;
        let mut s = core.project_settings();
        assert_eq!(s.window_mode, WindowMode::Borderless);
        s.window_mode = WindowMode::Windowed;
        core.set_project_settings(s).unwrap();
        let saved = ProjectManifest::load(dir.path()).unwrap();
        assert!(!saved.window.fullscreen);
        assert_eq!(saved.window.start_mode(), WindowMode::Windowed);
    }

    #[test]
    fn rpc_parameters_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        let mut s = core.project_settings();
        let start = s.to_json();
        apply_json(&mut s, &start).unwrap();
        assert_eq!(s, core.project_settings(), "get → set changes nothing");
        apply_json(
            &mut s,
            &json!({
                "company": "Slime Studio",
                "window": {"mode": "fullscreen", "width": 1600, "run_in_background": false},
                "splash": {"made_with_ember": true, "seconds": 1.5, "background": [1, 1, 1]},
            }),
        )
        .unwrap();
        assert_eq!(s.company, "Slime Studio");
        assert_eq!(s.window_mode, WindowMode::Borderless);
        assert_eq!(s.width, 1600);
        assert_eq!(s.height, 720, "omitted keys are kept");
        assert!(!s.run_in_background);
        assert!(s.splash.made_with_ember);
        assert_eq!(s.splash.seconds, 1.5);
        assert_eq!(s.splash.background, [1.0, 1.0, 1.0]);
        for bad in [
            json!({"window": {"mode": "tiny"}}),
            json!({"window": {"width": -5}}),
            json!({"window": 3}),
            json!({"splash": {"background": [1, 1]}}),
            json!({"splash": {"seconds": "long"}}),
            json!({"icon": 7}),
            json!({"escape_menu": "Sometimes"}),
        ] {
            assert!(apply_json(&mut s, &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn escape_choices_parse() {
        for m in [EscapeMenu::Auto, EscapeMenu::Always, EscapeMenu::Off] {
            assert_eq!(parse_escape_menu(escape_menu_name(m)), Some(m));
        }
        assert_eq!(parse_escape_menu("off"), Some(EscapeMenu::Off));
        assert_eq!(parse_escape_menu("sometimes"), None);
    }
}
