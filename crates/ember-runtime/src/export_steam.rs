//! Shipping a Steam game: the Steam player and Valve's `steam_api` library.
//!
//! Steam support is a cargo feature (`steam`) of the player because it
//! links Valve's `steam_api` library, which then has to ship next to the
//! executable on every system; games that never touch Steam should not
//! carry (or be allowed to fail on) a Valve binary. Packaged editors
//! therefore ship two players per target (`tools/build_dist.py`):
//!
//! ```text
//! players/<target>/ember-player[.exe]          no Steam
//! players/<target>/steam/ember-player[.exe]    Steam, with its library:
//! players/<target>/steam/libsteam_api.so | steam_api64.dll | libsteam_api.dylib
//! ```
//!
//! When the project has a Steam App ID ([`SteamSettings::enabled`]), the
//! export swaps the chosen player for its `steam/` sibling, so neither the
//! export dialog, the command line nor RPC clients need to know about the
//! second player. A player that carries Steam (its build marker says so,
//! [`crate::build_info`]) always gets its library copied next to the
//! executable (inside `Contents/MacOS` of a macOS app), because without it
//! the game would not start at all; a player built by cargo finds the
//! library in cargo's build folder (`build/steamworks-sys-*/out/`).
//!
//! No `steam_appid.txt` is written: the player passes the App ID to Steam
//! itself (`SteamAPI_InitEx` through `steamworks::Client::init_app`), and
//! a stale `steam_appid.txt` from an older export is removed because it
//! stops "start through Steam" (`SteamAPI_RestartAppIfNecessary`) from
//! working.

use std::path::{Path, PathBuf};

use ember_core::steam::SteamSettings;

use crate::build_info::read_build_info;
use crate::export_targets::ExportTarget;

/// The file name of Valve's library for `target`.
pub fn steam_library_name(target: ExportTarget) -> &'static str {
    match target {
        ExportTarget::Linux => "libsteam_api.so",
        ExportTarget::Windows => "steam_api64.dll",
        ExportTarget::MacOs => "libsteam_api.dylib",
    }
}

/// The folder next to a player that holds its Steam variant.
pub const STEAM_PLAYER_DIR: &str = "steam";

/// Does the player at `path` carry Steam (its build marker says
/// `steam=true`)?
pub fn is_steam_player(path: &Path) -> bool {
    read_build_info(path).is_some_and(|b| b.steam)
}

/// The Steam variant of `player`: `<its folder>/steam/<its file name>`,
/// when it exists.
pub fn steam_variant(player: &Path) -> Option<PathBuf> {
    let name = player.file_name()?;
    let p = player.parent()?.join(STEAM_PLAYER_DIR).join(name);
    p.is_file().then_some(p)
}

/// Finds Valve's library for a Steam `player`: next to it (packaged
/// editors), or in cargo's build folder next to a player built by cargo
/// (`<profile>/build/steamworks-sys-*/out/` or, with newer cargo,
/// `<profile>/build/steamworks-sys/*/out/`; the newest).
pub fn find_steam_library(player: &Path, target: ExportTarget) -> Option<PathBuf> {
    let name = steam_library_name(target);
    let dir = player.parent()?;
    let beside = dir.join(name);
    if beside.is_file() {
        return Some(beside);
    }
    // Older cargo: `build/steamworks-sys-<hash>/out`; newer:
    // `build/steamworks-sys/<hash>/out`.
    let build = dir.join("build");
    let mut outs = Vec::new();
    for e in std::fs::read_dir(&build).ok()?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with("steamworks-sys-") {
            outs.push(e.path().join("out"));
        } else if n == "steamworks-sys" {
            let hashes = std::fs::read_dir(e.path()).into_iter().flatten().flatten();
            outs.extend(hashes.map(|h| h.path().join("out")));
        }
    }
    outs.into_iter()
        .map(|o| o.join(name))
        .filter(|p| p.is_file())
        .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

/// What the export does about Steam.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SteamPlan {
    /// The player to ship (the Steam variant when one was found).
    pub player: PathBuf,
    /// The library to copy next to the executable (a Steam player only).
    pub library: Option<PathBuf>,
    /// Plain-language notes for the export report.
    pub notes: Vec<String>,
}

/// An export problem with Steam.
#[derive(Debug, thiserror::Error)]
pub enum SteamExportError {
    /// The player needs Valve's library and it cannot be found.
    #[error(
        "{} was built with Steam and needs {library} next to it, which was not found. \
         Copy {library} from the Steamworks SDK (redistributable_bin) next to the player, \
         or use the Steam player of a packaged editor (players/<target>/steam/)",
        player.display()
    )]
    MissingLibrary {
        /// The player.
        player: PathBuf,
        /// The library's file name.
        library: &'static str,
    },
}

/// Decides which player ships and whether Valve's library goes with it.
pub fn plan(
    steam: &SteamSettings,
    player: &Path,
    target: ExportTarget,
) -> Result<SteamPlan, SteamExportError> {
    let mut notes = Vec::new();
    let mut chosen = player.to_path_buf();
    if steam.enabled() && !is_steam_player(player) {
        if let Some(variant) = steam_variant(player) {
            chosen = variant;
        } else {
            notes.push(format!(
                "The game has a Steam App ID ({}), but this {} player was built without Steam, \
                 so steam.available() is false and every steam call does nothing. Export with \
                 the Steam player of a packaged editor (players/{}/steam/) or build one with \
                 `cargo build --profile dist -p ember-runtime --features steam --bin ember-player`.",
                steam.app_id,
                target.label(),
                target.name()
            ));
        }
    }
    let carries_steam = is_steam_player(&chosen);
    let library = if carries_steam {
        let lib = find_steam_library(&chosen, target).ok_or_else(|| {
            SteamExportError::MissingLibrary {
                player: chosen.clone(),
                library: steam_library_name(target),
            }
        })?;
        if steam.enabled() {
            notes.push(format!(
                "Steam: App ID {}; {} ships next to the game. Upload the whole folder as the \
                 depot for {} on the Steamworks partner site.",
                steam.app_id,
                steam_library_name(target),
                target.label()
            ));
        } else {
            notes.push(format!(
                "This player was built with Steam, so {} ships with the game, but the project \
                 has no Steam App ID (File → Project Settings → Steam): steam.available() is false.",
                steam_library_name(target)
            ));
        }
        Some(lib)
    } else {
        None
    };
    Ok(SteamPlan {
        player: chosen,
        library,
        notes,
    })
}

/// Puts Valve's library (if the plan has one) next to the executable in
/// `exe_dir`, removes a library left from an older Steam export when the
/// plan has none, and removes a stale `steam_appid.txt`.
pub fn install(plan: &SteamPlan, exe_dir: &Path, target: ExportTarget) -> std::io::Result<()> {
    let dest = exe_dir.join(steam_library_name(target));
    match &plan.library {
        Some(lib) => {
            let bytes = std::fs::read(lib)?;
            ember_core::fsutil::atomic_write(&dest, &bytes)?;
        }
        None if dest.is_file() => std::fs::remove_file(&dest)?,
        None => {}
    }
    let appid = exe_dir.join("steam_appid.txt");
    if appid.is_file() {
        std::fs::remove_file(appid)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_info::MARKER_PREFIX;
    use crate::export_targets::sample_header;

    const FIELDS: &str = "version=1.2.3;profile=dist;target=x86_64-unknown-linux-gnu;opt=3;debuginfo=false;assertions=false;source=00ff00ff00ff00ff";

    fn player(path: &Path, steam: bool) {
        let mut bytes = sample_header(ExportTarget::Linux.binary_format());
        bytes.extend(format!("{MARKER_PREFIX}{FIELDS};steam={steam}}}").into_bytes());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn steam_game() -> SteamSettings {
        SteamSettings {
            app_id: 480,
            ..SteamSettings::default()
        }
    }

    #[test]
    fn a_steam_game_ships_the_steam_player_and_its_library() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("players/linux/ember-player");
        let steam = dir.path().join("players/linux/steam/ember-player");
        player(&plain, false);
        player(&steam, true);
        std::fs::write(steam.with_file_name("libsteam_api.so"), b"lib").unwrap();
        let p = plan(&steam_game(), &plain, ExportTarget::Linux).unwrap();
        assert_eq!(p.player, steam);
        assert_eq!(
            p.library.as_deref(),
            Some(steam.with_file_name("libsteam_api.so").as_path())
        );
        assert!(p.notes[0].contains("App ID 480"), "{:?}", p.notes);
        // The library lands next to the executable; a stale appid file goes.
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("steam_appid.txt"), "480").unwrap();
        install(&p, &out, ExportTarget::Linux).unwrap();
        assert_eq!(std::fs::read(out.join("libsteam_api.so")).unwrap(), b"lib");
        assert!(!out.join("steam_appid.txt").exists());
        // A game without Steam ships the plain player and no Valve library.
        let p = plan(&SteamSettings::default(), &plain, ExportTarget::Linux).unwrap();
        assert_eq!((p.player.clone(), p.library.clone()), (plain.clone(), None));
        assert!(p.notes.is_empty());
        install(&p, &out, ExportTarget::Linux).unwrap();
        assert!(!out.join("libsteam_api.so").exists(), "an old library goes");
    }

    #[test]
    fn missing_steam_pieces_are_explained() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("release/ember-player");
        player(&plain, false);
        // No Steam variant: the plain player ships, with a note.
        let p = plan(&steam_game(), &plain, ExportTarget::Linux).unwrap();
        assert_eq!(p.player, plain);
        assert!(p.notes[0].contains("without Steam"), "{:?}", p.notes);
        // A Steam player without its library cannot ship.
        let steam = dir.path().join("release2/ember-player");
        player(&steam, true);
        let e = plan(&steam_game(), &steam, ExportTarget::Linux).unwrap_err();
        assert!(e.to_string().contains("libsteam_api.so"), "{e}");
        // A cargo-built Steam player finds it in cargo's build folder.
        let out = steam
            .parent()
            .unwrap()
            .join("build/steamworks-sys-0123/out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("libsteam_api.so"), b"lib").unwrap();
        let p = plan(&SteamSettings::default(), &steam, ExportTarget::Linux).unwrap();
        assert_eq!(p.library, Some(out.join("libsteam_api.so")));
        // Newer cargo nests the hash.
        std::fs::remove_dir_all(steam.parent().unwrap().join("build")).unwrap();
        let out = steam
            .parent()
            .unwrap()
            .join("build/steamworks-sys/0123/out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("libsteam_api.so"), b"lib").unwrap();
        let p = plan(&SteamSettings::default(), &steam, ExportTarget::Linux).unwrap();
        assert_eq!(p.library, Some(out.join("libsteam_api.so")));
        assert!(p.notes[0].contains("no Steam App ID"), "{:?}", p.notes);
    }

    #[test]
    fn library_names_follow_the_system() {
        assert_eq!(steam_library_name(ExportTarget::Windows), "steam_api64.dll");
        assert_eq!(
            steam_library_name(ExportTarget::MacOs),
            "libsteam_api.dylib"
        );
    }
}
