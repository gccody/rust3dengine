//! A game's Steam setup (**Project Settings → Steam**): its App ID and the
//! achievements, stats, leaderboards and DLC it declares.
//!
//! Selling on Steam means achievements, stats, leaderboards, rich presence,
//! the overlay's store page and cloud saves, all through Valve's Steamworks
//! API. The settings live in the project manifest, like GodotSteam's project
//! settings or Unreal's `DefaultEngine.ini` Steam section, so every part of
//! the engine sees the same thing: the exported player initialises Steam
//! with the App ID, and the editor's *simulated* Steam (see
//! `ember_runtime::steam`) knows which achievements and stats exist, so a
//! game can be played and tested in the editor without a Steam client.
//!
//! The lists are the developer's copy of what is configured on the
//! Steamworks site (*Stats & Achievements*): Steam itself only knows API
//! names. A name the game uses that is not declared here is an error in
//! the editor (a typo would otherwise silently never unlock), and a
//! warning-free no-op against real Steam, which reports it itself.

use serde::{Deserialize, Serialize};

/// Longest API name (achievement, stat, leaderboard) accepted; Steamworks
/// allows 128 bytes.
pub const MAX_API_NAME: usize = 128;
/// Most achievements, stats, leaderboards or DLC entries declared.
pub const MAX_ENTRIES: usize = 1000;

/// One achievement, as set up on the Steamworks site.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SteamAchievement {
    /// API name (`ACH_WIN_ONE_GAME`): what scripts pass to
    /// `steam.unlock_achievement`.
    pub id: String,
    /// Display name ("Winner").
    pub name: String,
    /// What the player did ("Win one game").
    pub description: String,
    /// Hidden until unlocked.
    pub hidden: bool,
}

/// The type of a stat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SteamStatKind {
    /// A whole number (`INT` on the Steamworks site).
    #[default]
    Int,
    /// A number with a fraction (`FLOAT`).
    Float,
}

/// One stat, as set up on the Steamworks site.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SteamStat {
    /// API name (`NumGames`).
    pub id: String,
    /// Whole number or fraction.
    pub kind: SteamStatKind,
    /// Value before the player ever set it.
    pub default: f64,
}

/// One downloadable content, by its own App ID.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SteamDlc {
    /// The DLC's App ID.
    pub app_id: u32,
    /// Its name (shown in the editor).
    pub name: String,
    /// Owned in the editor's simulated Steam.
    pub owned_in_editor: bool,
}

/// The Steam section of the project manifest.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SteamSettings {
    /// The game's Steam App ID (0: not a Steam game; the exported game
    /// then never loads Steam and every `steam.*` call is a quiet no-op).
    /// Valve's test app, Spacewar, is 480.
    pub app_id: u32,
    /// Achievements the game can unlock.
    pub achievements: Vec<SteamAchievement>,
    /// Stats the game keeps.
    pub stats: Vec<SteamStat>,
    /// Leaderboard names (created on the Steamworks site, or by the game).
    pub leaderboards: Vec<String>,
    /// DLC the game checks for.
    pub dlc: Vec<SteamDlc>,
    /// Keep save slots in Steam Cloud too (the `save.*` slots are written
    /// to the player's disk and mirrored to Steam's Remote Storage; a slot
    /// missing locally, on a new computer, is read back from the cloud).
    pub cloud_saves: bool,
    /// Started outside Steam (double-clicking the executable), the game
    /// quits and Steam starts it again (`SteamAPI_RestartAppIfNecessary`),
    /// so the overlay and the player's account are always there. Leave off
    /// while testing exports outside Steam.
    pub restart_through_steam: bool,
}

impl SteamSettings {
    /// Is the game set up for Steam (it has an App ID)?
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.app_id != 0
    }

    /// Whether every field is at its default (the manifest leaves the
    /// section out then).
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The declared achievement called `id`.
    #[must_use]
    pub fn achievement(&self, id: &str) -> Option<&SteamAchievement> {
        self.achievements.iter().find(|a| a.id == id)
    }

    /// The declared stat called `id`.
    #[must_use]
    pub fn stat(&self, id: &str) -> Option<&SteamStat> {
        self.stats.iter().find(|s| s.id == id)
    }

    /// Problems with the settings, one sentence each (empty when fine):
    /// empty, overlong or duplicate API names, names with characters
    /// Steamworks does not allow, too many entries, non-finite defaults.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut check = |what: &str, ids: Vec<&str>| {
            if ids.len() > MAX_ENTRIES {
                out.push(format!("more than {MAX_ENTRIES} {what}s"));
            }
            let mut seen = std::collections::BTreeSet::new();
            for id in ids {
                if let Err(e) = validate_api_name(id) {
                    out.push(format!("{what} `{id}`: {e}"));
                } else if !seen.insert(id) {
                    out.push(format!("{what} `{id}` is declared twice"));
                }
            }
        };
        check(
            "achievement",
            self.achievements.iter().map(|a| a.id.as_str()).collect(),
        );
        check("stat", self.stats.iter().map(|s| s.id.as_str()).collect());
        check(
            "leaderboard",
            self.leaderboards.iter().map(String::as_str).collect(),
        );
        for s in &self.stats {
            if !s.default.is_finite() {
                out.push(format!("stat `{}`: the default must be a number", s.id));
            }
        }
        if self.dlc.len() > MAX_ENTRIES {
            out.push(format!("more than {MAX_ENTRIES} DLC"));
        }
        for d in &self.dlc {
            if d.app_id == 0 {
                out.push(format!("DLC `{}` has no App ID", d.name));
            }
        }
        out
    }
}

/// Checks an API name: 1 to [`MAX_API_NAME`] bytes of ASCII letters,
/// digits and `_` (what the Steamworks site accepts; leaderboards also
/// allow spaces and `-`, `.`).
///
/// # Errors
/// A sentence saying what is wrong.
pub fn validate_api_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("the name is empty".into());
    }
    if name.len() > MAX_API_NAME {
        return Err(format!("longer than {MAX_API_NAME} characters"));
    }
    if let Some(c) = name
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | ' ' | '-' | '.')))
    {
        return Err(format!(
            "`{c}` is not allowed (letters, digits, spaces and _ - .)"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_report_problems() {
        let s = SteamSettings {
            app_id: 480,
            achievements: vec![SteamAchievement {
                id: "ACH_WIN_ONE_GAME".into(),
                name: "Winner".into(),
                ..SteamAchievement::default()
            }],
            stats: vec![SteamStat {
                id: "NumGames".into(),
                ..SteamStat::default()
            }],
            leaderboards: vec!["Fastest Run".into()],
            ..SteamSettings::default()
        };
        assert!(s.enabled() && !s.is_default());
        assert!(s.problems().is_empty(), "{:?}", s.problems());
        let text = ron::to_string(&s).unwrap();
        assert_eq!(ron::from_str::<SteamSettings>(&text).unwrap(), s);
        assert!(s.achievement("ACH_WIN_ONE_GAME").is_some());
        assert!(s.stat("NumGames").is_some() && s.stat("x").is_none());
        let mut bad = s.clone();
        bad.achievements.push(bad.achievements[0].clone());
        bad.stats.push(SteamStat {
            id: "a/b".into(),
            default: f64::NAN,
            ..SteamStat::default()
        });
        bad.dlc.push(SteamDlc::default());
        let problems = bad.problems().join("\n");
        assert!(problems.contains("declared twice"), "{problems}");
        assert!(problems.contains("`/` is not allowed"), "{problems}");
        assert!(problems.contains("must be a number"), "{problems}");
        assert!(problems.contains("no App ID"), "{problems}");
        assert!(validate_api_name(&"x".repeat(129)).is_err());
        assert!(validate_api_name("").is_err());
        assert!(SteamSettings::default().is_default());
        assert!(!SteamSettings::default().enabled());
    }
}
