//! The real Steam, through Valve's Steamworks API (the `steamworks` crate,
//! which links Valve's redistributable `steam_api` library). Only in players
//! built with the `steam` cargo feature; see the parent module.
//!
//! Every call is a plain method on the Steamworks client: Steam keeps
//! achievements and stats in its own cache (stored on `store_stats`), shows
//! its own unlock toasts, and answers leaderboard requests later through
//! call results, which [`RealSteam::update`] runs once a frame.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ember_core::save::{SaveBackend, SaveError, StoreKind, validate_slot_name};
use ember_core::steam::{SteamSettings, SteamStatKind};
use steamworks::{
    AppId, CallbackHandle, Client, GameOverlayActivated, Leaderboard, LeaderboardDataRequest,
    OverlayToStoreFlag, UploadScoreMethod,
};

use super::{BoardEntry, Steam, SteamStart};

/// Biggest save slot mirrored to Steam Cloud (Steam's per-file limit is
/// 100 MB; saves are far smaller).
const MAX_CLOUD_FILE: usize = 64 << 20;

/// The connected Steamworks client and what the game needs alongside it.
pub(super) struct RealSteam {
    client: Client,
    settings: SteamSettings,
    overlay: Arc<AtomicBool>,
    _overlay_callback: CallbackHandle,
    /// Leaderboard handles found so far, by name.
    boards: Arc<Mutex<HashMap<String, Leaderboard>>>,
}

/// Initialises Steam for an exported game (see [`Steam::start`]).
pub(super) fn start(settings: &SteamSettings) -> SteamStart {
    let app = AppId(settings.app_id);
    if settings.restart_through_steam && steamworks::restart_app_if_necessary(app) {
        return SteamStart::RestartThroughSteam;
    }
    match Client::init_app(app) {
        Ok(client) => {
            let overlay = Arc::new(AtomicBool::new(false));
            let flag = overlay.clone();
            let handle = client.register_callback(move |v: GameOverlayActivated| {
                flag.store(v.active, Ordering::Relaxed);
            });
            let real = RealSteam {
                client,
                settings: settings.clone(),
                overlay,
                _overlay_callback: handle,
                boards: Arc::new(Mutex::new(HashMap::new())),
            };
            let mut steam = Steam {
                backend: super::Backend::Real(Box::new(real)),
                ..Steam::default()
            };
            steam.info(format!(
                "steam: connected as {} (App ID {})",
                steam.user_name(),
                settings.app_id
            ));
            SteamStart::Run(steam)
        }
        Err(e) => SteamStart::Run(Steam::off(format!(
            "Steam could not start ({e}); is the Steam client running and does this account own App ID {}?",
            settings.app_id
        ))),
    }
}

impl RealSteam {
    pub(super) fn update(&mut self) {
        self.client.run_callbacks();
    }

    pub(super) fn user_name(&self) -> String {
        self.client.friends().name()
    }

    pub(super) fn user_id(&self) -> u64 {
        self.client.user().steam_id().raw()
    }

    pub(super) fn app_id(&self) -> u32 {
        self.client.utils().app_id().0
    }

    pub(super) fn language(&self) -> String {
        self.client.apps().current_game_language()
    }

    pub(super) fn set_achievement(&self, id: &str, on: bool) -> bool {
        if id.contains('\0') {
            return false;
        }
        let stats = self.client.user_stats();
        let a = stats.achievement(id);
        if on {
            a.set().is_ok()
        } else {
            a.clear().is_ok()
        }
    }

    pub(super) fn achievement(&self, id: &str) -> bool {
        !id.contains('\0')
            && self
                .client
                .user_stats()
                .achievement(id)
                .get()
                .unwrap_or(false)
    }

    fn stat_kind(&self, id: &str) -> SteamStatKind {
        self.settings
            .stat(id)
            .map(|s| s.kind)
            .unwrap_or(SteamStatKind::Int)
    }

    pub(super) fn set_stat(&self, id: &str, value: f64) -> bool {
        if id.contains('\0') {
            return false;
        }
        let stats = self.client.user_stats();
        match self.stat_kind(id) {
            SteamStatKind::Int => stats
                .set_stat_i32(
                    id,
                    value.trunc().clamp(i32::MIN as f64, i32::MAX as f64) as i32,
                )
                .is_ok(),
            SteamStatKind::Float => stats.set_stat_f32(id, value as f32).is_ok(),
        }
    }

    pub(super) fn stat(&self, id: &str) -> f64 {
        if id.contains('\0') {
            return 0.0;
        }
        let stats = self.client.user_stats();
        match self.stat_kind(id) {
            SteamStatKind::Int => stats.get_stat_i32(id).map(f64::from).unwrap_or(0.0),
            SteamStatKind::Float => stats.get_stat_f32(id).map(f64::from).unwrap_or(0.0),
        }
    }

    pub(super) fn store_stats(&self) -> bool {
        self.client.user_stats().store_stats().is_ok()
    }

    pub(super) fn set_rich_presence(&self, key: &str, value: &str) -> bool {
        if key.contains('\0') || value.contains('\0') {
            return false;
        }
        let value = (!value.is_empty()).then_some(value);
        self.client.friends().set_rich_presence(key, value)
    }

    pub(super) fn clear_rich_presence(&self) {
        self.client.friends().clear_rich_presence();
    }

    pub(super) fn open_overlay(&self, dialog: &str) -> bool {
        self.client.friends().activate_game_overlay(dialog);
        true
    }

    pub(super) fn open_store(&self, app_id: u32) -> bool {
        let id = if app_id == 0 {
            self.settings.app_id
        } else {
            app_id
        };
        self.client
            .friends()
            .activate_game_overlay_to_store(AppId(id), OverlayToStoreFlag::None);
        true
    }

    pub(super) fn open_url(&self, url: &str) -> bool {
        if url.contains('\0') {
            return false;
        }
        self.client.friends().activate_game_overlay_to_web_page(url);
        true
    }

    pub(super) fn overlay_active(&self) -> bool {
        self.overlay.load(Ordering::Relaxed)
    }

    pub(super) fn owns_dlc(&self, app_id: u32) -> bool {
        self.client.apps().is_dlc_installed(AppId(app_id))
    }

    /// Runs `then` with the board called `name`, finding it first if needed
    /// (the answer arrives through a call result).
    fn with_board(&self, name: &str, then: impl FnOnce(&Client, &Leaderboard) + Send + 'static) {
        if name.contains('\0') {
            return;
        }
        let known = self
            .boards
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(name)
            .cloned();
        if let Some(board) = known {
            then(&self.client, &board);
            return;
        }
        let client = self.client.clone();
        let boards = self.boards.clone();
        let key = name.to_string();
        self.client
            .user_stats()
            .find_leaderboard(name, move |found| {
                if let Ok(Some(board)) = found {
                    boards
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(key, board.clone());
                    then(&client, &board);
                }
            });
    }

    pub(super) fn upload_score(&self, board: &str, score: i64) -> bool {
        let score = score.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        self.with_board(board, move |client, b| {
            client.user_stats().upload_leaderboard_score(
                b,
                UploadScoreMethod::KeepBest,
                score,
                &[],
                |_| {},
            );
        });
        true
    }

    pub(super) fn request_scores(
        &self,
        board: &str,
        count: usize,
        out: Arc<Mutex<BTreeMap<String, Option<Vec<BoardEntry>>>>>,
    ) -> bool {
        let key = board.to_string();
        self.with_board(board, move |client, b| {
            let names = client.clone();
            client.user_stats().download_leaderboard_entries(
                b,
                LeaderboardDataRequest::Global,
                1,
                count,
                0,
                move |rows| {
                    let rows: Vec<BoardEntry> = rows
                        .unwrap_or_default()
                        .into_iter()
                        .map(|e| BoardEntry {
                            rank: i64::from(e.global_rank),
                            name: names.friends().get_friend(e.user).name(),
                            score: i64::from(e.score),
                        })
                        .collect();
                    out.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(key, Some(rows));
                },
            );
        });
        true
    }

    pub(super) fn cloud_enabled(&self) -> bool {
        let rs = self.client.remote_storage();
        rs.is_cloud_enabled_for_account() && rs.is_cloud_enabled_for_app()
    }

    pub(super) fn cloud_backend(&self) -> Option<Arc<dyn SaveBackend>> {
        Some(Arc::new(SteamCloud {
            client: self.client.clone(),
        }))
    }
}

/// Steam Cloud (Remote Storage) as a save store: slot `<slot>` of a store is
/// the cloud file `<store>/<slot>`. Used as the mirror of the local save
/// files (`ember_core::save::MirroredSaveBackend`).
struct SteamCloud {
    client: Client,
}

impl std::fmt::Debug for SteamCloud {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SteamCloud")
    }
}

fn cloud_name(store: StoreKind, slot: &str) -> Result<String, SaveError> {
    validate_slot_name(slot)?;
    Ok(format!("{}/{}", store.name(), slot.to_lowercase()))
}

fn cloud_error(e: impl std::fmt::Display) -> SaveError {
    SaveError::Io(format!("Steam Cloud: {e}"))
}

impl SaveBackend for SteamCloud {
    fn read(&self, store: StoreKind, slot: &str) -> Result<Option<Vec<u8>>, SaveError> {
        let file = self.client.remote_storage().file(&cloud_name(store, slot)?);
        if !file.exists() {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        file.read()
            .take(MAX_CLOUD_FILE as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(cloud_error)?;
        if bytes.len() > MAX_CLOUD_FILE {
            return Err(cloud_error("the file is too large"));
        }
        Ok(Some(bytes))
    }

    fn write(&self, store: StoreKind, slot: &str, bytes: &[u8]) -> Result<(), SaveError> {
        if bytes.len() > MAX_CLOUD_FILE {
            return Err(cloud_error("the save is too large for Steam Cloud"));
        }
        let file = self.client.remote_storage().file(&cloud_name(store, slot)?);
        let mut w = file.write();
        w.write_all(bytes).map_err(cloud_error)?;
        w.flush().map_err(cloud_error)
    }

    fn delete(&self, store: StoreKind, slot: &str) -> Result<bool, SaveError> {
        let file = self.client.remote_storage().file(&cloud_name(store, slot)?);
        Ok(file.exists() && file.delete())
    }

    fn list(&self, store: StoreKind) -> Result<Vec<String>, SaveError> {
        let prefix = format!("{}/", store.name());
        let mut names: Vec<String> = self
            .client
            .remote_storage()
            .files()
            .into_iter()
            .filter_map(|f| f.name.strip_prefix(&prefix).map(str::to_lowercase))
            .filter(|n| validate_slot_name(n).is_ok())
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn location(&self) -> String {
        "Steam Cloud".into()
    }
}
