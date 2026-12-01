//! Per-user data locations of a shipped game.
//!
//! Save games, preferences, log files and crash reports belong to the
//! player, not to the game's install directory (which is often read-only,
//! shared between users or replaced by updates). They live in the
//! platform's per-user application data directory, in a folder named after
//! the game's identity ([`crate::project::ProjectManifest::data_identity`]):
//!
//! | Platform | Directory |
//! |----------|-----------|
//! | Windows | `%APPDATA%\Ember\<identity>` |
//! | macOS | `~/Library/Application Support/Ember/<identity>` |
//! | Linux & other Unix | `$XDG_DATA_HOME/ember/<identity>` (default `~/.local/share/ember/<identity>`) |
//!
//! The `EMBER_DATA_DIR` environment variable overrides the base directory
//! (useful for portable installs and tests).

use std::path::{Path, PathBuf};

/// Environment variable overriding the base data directory.
pub const DATA_DIR_ENV: &str = "EMBER_DATA_DIR";

/// Computes the base directory from environment values (separated from the
/// process environment for testing). Relative paths are ignored, as the XDG
/// specification requires.
pub fn base_dir_from(get: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let absolute = |v: Option<String>| {
        v.filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    if let Some(p) = absolute(get(DATA_DIR_ENV)) {
        return Some(p);
    }
    if cfg!(windows) {
        absolute(get("APPDATA")).map(|p| p.join("Ember"))
    } else if cfg!(target_os = "macos") {
        absolute(get("HOME")).map(|h| h.join("Library/Application Support/Ember"))
    } else {
        absolute(get("XDG_DATA_HOME"))
            .or_else(|| absolute(get("HOME")).map(|h| h.join(".local/share")))
            .map(|p| p.join("ember"))
    }
}

/// The base directory for all Ember games of this user, if the platform
/// provides one.
pub fn base_dir() -> Option<PathBuf> {
    base_dir_from(|k| std::env::var(k).ok())
}

/// The data directory of one game: `<base>/<identity>`. `identity` must
/// already be sanitized ([`crate::project::sanitize_identity`]).
pub fn game_data_dir(identity: &str) -> Option<PathBuf> {
    base_dir().map(|b| b.join(identity))
}

/// Save games and preferences of a game (`<game dir>/` holds `saves/` and
/// `prefs/`).
pub fn saves_root(game_dir: &Path) -> PathBuf {
    game_dir.to_path_buf()
}

/// Rotating log files of a game.
pub fn logs_dir(game_dir: &Path) -> PathBuf {
    game_dir.join("logs")
}

/// Crash reports of a game.
pub fn crashes_dir(game_dir: &Path) -> PathBuf {
    game_dir.join("crashes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn override_wins_and_must_be_absolute() {
        let abs = if cfg!(windows) { "C:\\data" } else { "/data" };
        assert_eq!(
            base_dir_from(env(&[(DATA_DIR_ENV, abs), ("HOME", "/home/u")])),
            Some(PathBuf::from(abs))
        );
        let fallback = base_dir_from(env(&[(DATA_DIR_ENV, "relative"), ("HOME", "/home/u")]));
        assert_ne!(fallback, Some(PathBuf::from("relative")));
        assert_eq!(base_dir_from(env(&[])), None);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn xdg_layout() {
        assert_eq!(
            base_dir_from(env(&[("HOME", "/home/u")])),
            Some(PathBuf::from("/home/u/.local/share/ember"))
        );
        assert_eq!(
            base_dir_from(env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "/xdg")])),
            Some(PathBuf::from("/xdg/ember"))
        );
        assert_eq!(
            base_dir_from(env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "rel")])),
            Some(PathBuf::from("/home/u/.local/share/ember"))
        );
    }

    #[test]
    fn subdirectories() {
        let g = Path::new("/g");
        assert_eq!(logs_dir(g), PathBuf::from("/g/logs"));
        assert_eq!(crashes_dir(g), PathBuf::from("/g/crashes"));
        assert_eq!(saves_root(g), PathBuf::from("/g"));
    }
}
