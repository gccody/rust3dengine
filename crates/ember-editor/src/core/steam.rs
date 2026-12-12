//! The editor's simulated Steam: what `steam.*` answers in play mode.
//!
//! A game written for Steam (achievements, stats, leaderboards, rich
//! presence, the overlay, DLC, cloud saves) must be playable and testable
//! in the editor, where there is no Steam client and tests have no network.
//! Play mode therefore talks to an [`ember_runtime::steam::SimulatedSteam`]
//! that lives as long as the editor session, like the in-memory save store:
//! achievements unlocked in one run stay unlocked in the next, as on a real
//! account, until **Reset** (Project Settings → Steam, or RPC
//! `steam.reset`). Its state is shown in that tab and returned by
//! `steam.simulated`; `steam.set_offline` pretends the Steam client is not
//! running, to try the game's non-Steam path.

use std::sync::Arc;

use ember_runtime::core::save::{MirroredSaveBackend, SaveBackend};
use ember_runtime::steam::Steam;
use serde_json::Value;

use super::{EditorCore, EditorResult};

impl EditorCore {
    /// Gives the simulated Steam the project's current Steam settings.
    pub fn sync_simulated_steam(&mut self) {
        let mut s = self.steam_sim.lock().unwrap_or_else(|p| p.into_inner());
        s.settings = self.manifest.steam.clone();
    }

    /// The Steam a new play session talks to.
    pub(super) fn simulated_steam(&mut self) -> Steam {
        self.sync_simulated_steam();
        Steam::simulated(self.steam_sim.clone())
    }

    /// The play-mode save store, mirrored to the simulated Steam Cloud when
    /// the project keeps its saves there.
    pub(super) fn play_save_backend_with_cloud(&mut self) -> EditorResult<Arc<dyn SaveBackend>> {
        let local = self.play_save_backend()?;
        self.sync_simulated_steam();
        let cloud = Steam::simulated(self.steam_sim.clone()).cloud_backend(&self.manifest.steam);
        Ok(match cloud {
            Some(cloud) => Arc::new(MirroredSaveBackend::new(local, cloud)),
            None => local,
        })
    }

    /// The simulated Steam's state as JSON (RPC `steam.simulated`).
    pub fn simulated_steam_json(&mut self) -> Value {
        self.sync_simulated_steam();
        let s = self.steam_sim.lock().unwrap_or_else(|p| p.into_inner());
        s.to_json()
    }

    /// Forgets what games did to the simulated Steam (achievements, stats,
    /// leaderboards, rich presence, overlay requests, cloud files).
    pub fn reset_simulated_steam(&mut self) {
        let mut s = self.steam_sim.lock().unwrap_or_else(|p| p.into_inner());
        s.reset();
    }

    /// Pretends the Steam client is not running (`steam.available()` is
    /// false in play mode) or running again.
    pub fn set_simulated_steam_offline(&mut self, offline: bool) {
        let mut s = self.steam_sim.lock().unwrap_or_else(|p| p.into_inner());
        s.offline = offline;
    }

    /// Does the simulated Steam pretend the client is not running?
    pub fn simulated_steam_offline(&self) -> bool {
        self.steam_sim
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .offline
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::steam::{SteamAchievement, SteamSettings};

    #[test]
    fn play_mode_talks_to_the_simulated_steam_and_it_lasts_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut settings = core.project_settings();
        settings.steam = SteamSettings {
            app_id: 480,
            achievements: vec![SteamAchievement {
                id: "ACH_START".into(),
                name: "First steps".into(),
                ..SteamAchievement::default()
            }],
            cloud_saves: true,
            ..SteamSettings::default()
        };
        assert!(core.set_project_settings(settings).unwrap());
        core.write_script(
            "scripts/steam.spk",
            "fn on_start() {\n    steam.unlock_achievement(\"ACH_START\")\n    save.set_int(\"x\", 1)\n    save.commit(\"slot1\")\n}\n",
            true,
        )
        .unwrap();
        let e = core.create_entity("Steam User", None, None).unwrap();
        core.attach_script(e, "scripts/steam.spk").unwrap();
        core.start_play().unwrap();
        core.step(2, 1.0 / 60.0).unwrap();
        core.stop_play();
        let j = core.simulated_steam_json();
        assert_eq!(j["unlocked"][0], "ACH_START", "{j}");
        assert_eq!(j["achievements"][0]["unlocked"], true);
        assert_eq!(
            j["cloud_slots"][0], "slot1",
            "saves reach the simulated cloud: {j}"
        );
        assert!(
            core.log
                .entries()
                .any(|l| l.message.contains("achievement unlocked: First steps")),
            "the console says so"
        );
        // Pretending Steam is not running.
        core.set_simulated_steam_offline(true);
        assert!(core.simulated_steam_offline());
        assert_eq!(core.simulated_steam_json()["offline"], true);
        core.set_simulated_steam_offline(false);
        core.reset_simulated_steam();
        assert_eq!(
            core.simulated_steam_json()["unlocked"],
            serde_json::json!([])
        );
        assert_eq!(core.simulated_steam_json()["app_id"], 480, "settings kept");
    }
}
