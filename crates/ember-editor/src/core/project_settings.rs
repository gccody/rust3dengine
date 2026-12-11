//! **File → Project Settings…**: the game's name, version and what Escape does in the
//! exported game, edited in a dialog instead of in `ember.project.ron`.
//!
//! The export report used to end with "To turn it off, set `player: (escape_menu: Off)`
//! in ember.project.ron" — an instruction to hand-edit a file that a beginner had never
//! opened. The settings that matter to someone shipping a first game are edited here
//! (and over RPC); the manifest is saved atomically, and a running game keeps its
//! settings until the next Play.

use ember_runtime::core::project::EscapeMenu;
use serde_json::{Value, json};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Longest game name and version accepted (bytes).
pub const MAX_SETTING_LEN: usize = 120;

/// The project settings the dialog edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectSettings {
    /// The game's name (the exported executable is named after it).
    pub name: String,
    /// The game's version string.
    pub version: String,
    /// What Escape does in the exported game.
    pub escape_menu: EscapeMenu,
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

impl ProjectSettings {
    /// JSON for RPC clients.
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "version": self.version,
            "escape_menu": escape_menu_name(self.escape_menu),
        })
    }
}

impl EditorCore {
    /// The project settings edited by **File → Project Settings…**.
    pub fn project_settings(&self) -> ProjectSettings {
        ProjectSettings {
            name: self.manifest.name.clone(),
            version: self.manifest.version.clone(),
            escape_menu: self.manifest.player.escape_menu,
        }
    }

    /// Validates and stores the project settings in `ember.project.ron` (saved
    /// atomically). Returns whether anything changed.
    ///
    /// # Errors
    /// An empty or too long name, a too long version, or a manifest that cannot be
    /// written.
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
        let mut manifest = self.manifest.clone();
        manifest.name = name.to_string();
        manifest.version = settings.version.trim().to_string();
        manifest.player.escape_menu = settings.escape_menu;
        if manifest == self.manifest {
            return Ok(false);
        }
        manifest
            .save(&self.project_dir)
            .map_err(|e| EditorError::Io(e.to_string()))?;
        self.manifest = manifest;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::project::ProjectManifest;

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
    fn escape_choices_parse() {
        for m in [EscapeMenu::Auto, EscapeMenu::Always, EscapeMenu::Off] {
            assert_eq!(parse_escape_menu(escape_menu_name(m)), Some(m));
        }
        assert_eq!(parse_escape_menu("off"), Some(EscapeMenu::Off));
        assert_eq!(parse_escape_menu("sometimes"), None);
    }
}
