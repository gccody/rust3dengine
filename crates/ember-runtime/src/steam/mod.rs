//! Steam: achievements, stats, leaderboards, rich presence, the overlay, DLC
//! and cloud saves for games sold on Steam, the way GodotSteam and
//! Steamworks.NET offer them.
//!
//! Scripts call `steam.*` (see `bindings_steam.rs`); what answers depends on
//! where the game runs:
//!
//! * **Real Steam** ([`SteamMode::Steam`]): an exported game whose project
//!   has an App ID (Project Settings → Steam), started with a player built
//!   with the `steam` cargo feature (the editor download ships one per
//!   system in `players/<system>/steam/`, with Valve's redistributable
//!   library next to it) while the Steam client runs. Calls go to
//!   Steamworks through the `steamworks` crate (`real.rs`).
//! * **Simulated Steam** ([`SteamMode::Simulated`]): the editor's play mode.
//!   A [`SimulatedSteam`] keeps unlocked achievements, stats, leaderboards,
//!   rich presence, the overlay requests and cloud files in memory for the
//!   editor session, so a game is testable without a Steam client or
//!   network, and the editor shows (and resets) that state. Names the
//!   project does not declare are reported, so a typo is found in the
//!   editor rather than after release.
//! * **Off** ([`SteamMode::Off`]): no App ID, Steam not running, or a player
//!   without the `steam` feature. Every call is a quiet no-op returning
//!   "nothing" (false, 0, empty), so the same game runs everywhere, as on
//!   itch.io; `steam.available()` tells scripts which case they are in.
//!
//! Steam needs no `steam_appid.txt`: the player passes the project's App ID
//! to Steamworks itself (`SteamAPI_Init` with `SteamAppId` set), which is
//! what the file would do, and refuses to start through Steam only when
//! asked (`restart_through_steam`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ember_core::save::{MemorySaveBackend, SaveBackend};
use ember_core::steam::{SteamSettings, SteamStatKind};
use serde_json::{Value as Json, json};

#[cfg(feature = "steam")]
mod real;

/// Longest rich-presence key or value (Steamworks limits: 64 and 256).
pub const MAX_PRESENCE_KEY: usize = 64;
/// Longest rich-presence value.
pub const MAX_PRESENCE_VALUE: usize = 256;
/// Most leaderboard entries kept per board (simulated and downloaded).
pub const MAX_BOARD_ENTRIES: usize = 1000;
/// Overlay requests remembered by the simulated Steam.
const MAX_OVERLAY_LOG: usize = 32;
/// Longest URL the overlay is asked to open.
pub const MAX_URL: usize = 2048;

/// Which Steam a game talks to (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteamMode {
    /// No Steam: every call is a no-op.
    Off,
    /// The editor's simulated Steam.
    Simulated,
    /// The Steam client, through Steamworks.
    Steam,
}

impl SteamMode {
    /// Name used in logs and over RPC.
    pub fn name(self) -> &'static str {
        match self {
            SteamMode::Off => "off",
            SteamMode::Simulated => "simulated",
            SteamMode::Steam => "steam",
        }
    }
}

/// One leaderboard row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardEntry {
    /// Global rank (1 = best).
    pub rank: i64,
    /// The player's Steam name.
    pub name: String,
    /// The score.
    pub score: i64,
}

/// What the editor's simulated Steam remembers (shared between the editor and
/// every play session through an `Arc<Mutex<_>>`, see [`Steam::simulated`]).
#[derive(Debug)]
pub struct SimulatedSteam {
    /// The project's Steam settings (declared names, App ID, owned DLC).
    pub settings: SteamSettings,
    /// Pretend the Steam client is not running (to test a game's fallback).
    pub offline: bool,
    /// The simulated player's name.
    pub user_name: String,
    /// The simulated player's Steam ID.
    pub user_id: u64,
    /// Unlocked achievements, in unlock order.
    pub unlocked: Vec<String>,
    /// Stat values as the game last set them.
    pub stats: BTreeMap<String, f64>,
    /// Stat values as last stored (`steam.store_stats`).
    pub stored_stats: BTreeMap<String, f64>,
    /// How often `steam.store_stats` was called.
    pub stores: u32,
    /// Rich presence keys and values.
    pub presence: BTreeMap<String, String>,
    /// What the game asked the overlay to show, newest last.
    pub overlay: Vec<String>,
    /// Leaderboards: the best score per player name, best first.
    pub boards: BTreeMap<String, Vec<BoardEntry>>,
    /// Steam Cloud: the mirror of the game's save slots.
    pub cloud: Arc<MemorySaveBackend>,
}

impl Default for SimulatedSteam {
    fn default() -> Self {
        Self {
            settings: SteamSettings::default(),
            offline: false,
            user_name: "Player".into(),
            user_id: 76_561_197_960_287_930,
            unlocked: Vec::new(),
            stats: BTreeMap::new(),
            stored_stats: BTreeMap::new(),
            stores: 0,
            presence: BTreeMap::new(),
            overlay: Vec::new(),
            boards: BTreeMap::new(),
            cloud: Arc::new(MemorySaveBackend::new()),
        }
    }
}

impl SimulatedSteam {
    /// A simulated Steam for a project with these settings.
    pub fn new(settings: SteamSettings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }

    /// Forgets everything the game did (achievements, stats, boards,
    /// presence, overlay requests, cloud files), keeping the settings.
    pub fn reset(&mut self) {
        let settings = std::mem::take(&mut self.settings);
        let offline = self.offline;
        *self = Self {
            settings,
            offline,
            ..Self::default()
        };
    }

    /// The state as JSON (RPC `steam.simulated`, the editor's Steam window).
    pub fn to_json(&self) -> Json {
        let achievements: Vec<Json> = self
            .settings
            .achievements
            .iter()
            .map(|a| {
                json!({
                    "id": a.id, "name": a.name, "description": a.description,
                    "unlocked": self.unlocked.contains(&a.id),
                })
            })
            .collect();
        let stats: Vec<Json> = self
            .settings
            .stats
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "kind": match s.kind { SteamStatKind::Int => "int", SteamStatKind::Float => "float" },
                    "value": self.stats.get(&s.id).copied().unwrap_or(s.default),
                    "stored": self.stored_stats.get(&s.id).copied().unwrap_or(s.default),
                })
            })
            .collect();
        let boards: serde_json::Map<String, Json> = self
            .boards
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    Json::Array(
                        v.iter()
                            .map(|e| json!({"rank": e.rank, "name": e.name, "score": e.score}))
                            .collect(),
                    ),
                )
            })
            .collect();
        let cloud = self
            .cloud
            .list(ember_core::save::StoreKind::Saves)
            .unwrap_or_default();
        json!({
            "app_id": self.settings.app_id,
            "offline": self.offline,
            "user": {"name": self.user_name, "id": self.user_id.to_string()},
            "achievements": achievements,
            "unlocked": self.unlocked,
            "stats": stats,
            "stores": self.stores,
            "rich_presence": self.presence,
            "overlay": self.overlay,
            "leaderboards": boards,
            "cloud_saves": self.settings.cloud_saves,
            "cloud_slots": cloud,
            "owned_dlc": self.settings.dlc.iter().filter(|d| d.owned_in_editor).map(|d| d.app_id).collect::<Vec<_>>(),
        })
    }

    fn remember_overlay(&mut self, what: String) {
        if self.overlay.len() >= MAX_OVERLAY_LOG {
            self.overlay.remove(0);
        }
        self.overlay.push(what);
    }
}

/// The engine's Steam: [`SteamMode::Off`], the editor's simulated Steam or the
/// real one. Lives in [`crate::state::GameState::steam`].
#[derive(Default)]
pub struct Steam {
    backend: Backend,
    /// Why Steam is off (for `steam.status()` and logs), empty otherwise.
    reason: String,
    /// Messages for the game's log (unlocks in the simulation, problems).
    log: Vec<(bool, String)>,
    /// Leaderboards downloaded with [`Steam::request_scores`].
    downloads: Arc<Mutex<BTreeMap<String, Option<Vec<BoardEntry>>>>>,
    /// Lobby requests and their answers.
    lobby: Arc<Mutex<LobbyState>>,
}

#[derive(Default)]
enum Backend {
    #[default]
    Off,
    Simulated(Arc<Mutex<SimulatedSteam>>),
    #[cfg(feature = "steam")]
    Real(Box<real::RealSteam>),
}

impl std::fmt::Debug for Steam {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Steam")
            .field("mode", &self.mode())
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// What [`Steam::start`] decided for an exported game.
#[derive(Debug)]
pub enum SteamStart {
    /// Run the game with this Steam.
    Run(Steam),
    /// Steam is starting the game again through the Steam client
    /// (`restart_through_steam`): quit now.
    RestartThroughSteam,
}

fn sim_lock(s: &Arc<Mutex<SimulatedSteam>>) -> std::sync::MutexGuard<'_, SimulatedSteam> {
    // A panic while holding the lock leaves plain data behind: keep using it.
    s.lock().unwrap_or_else(|p| p.into_inner())
}

impl Steam {
    /// Steam off, saying why.
    pub fn off(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            ..Self::default()
        }
    }

    /// The editor's simulated Steam over shared state (the editor keeps the
    /// other handle to show and reset it).
    pub fn simulated(state: Arc<Mutex<SimulatedSteam>>) -> Self {
        Self {
            backend: Backend::Simulated(state),
            ..Self::default()
        }
    }

    /// Starts Steam for an exported game with the project's settings: off
    /// without an App ID or the `steam` feature, or when the Steam client
    /// is not running (the reason is kept for [`Steam::status`]).
    pub fn start(settings: &SteamSettings) -> SteamStart {
        if !settings.enabled() {
            return SteamStart::Run(Self::off(
                "the project has no Steam App ID (Project Settings > Steam)",
            ));
        }
        #[cfg(feature = "steam")]
        {
            real::start(settings)
        }
        #[cfg(not(feature = "steam"))]
        {
            SteamStart::Run(Self::off(
                "this player was built without Steam (export with the Steam player, players/<system>/steam/)",
            ))
        }
    }

    /// Which Steam this is (the simulated one counts as off while it
    /// pretends the client is not running, or without an App ID).
    pub fn mode(&self) -> SteamMode {
        match &self.backend {
            Backend::Off => SteamMode::Off,
            Backend::Simulated(s) => {
                let s = sim_lock(s);
                if s.offline || !s.settings.enabled() {
                    SteamMode::Off
                } else {
                    SteamMode::Simulated
                }
            }
            #[cfg(feature = "steam")]
            Backend::Real(_) => SteamMode::Steam,
        }
    }

    /// Steam is there (real or simulated).
    pub fn available(&self) -> bool {
        self.mode() != SteamMode::Off
    }

    /// One line about the state: "steam", "simulated", or "off: <why>".
    pub fn status(&self) -> String {
        match (&self.backend, self.mode()) {
            (Backend::Simulated(s), SteamMode::Off) => {
                let s = sim_lock(s);
                if s.offline {
                    "off: the editor pretends Steam is not running".into()
                } else {
                    "off: the project has no Steam App ID (Project Settings > Steam)".into()
                }
            }
            (_, SteamMode::Off) if self.reason.is_empty() => {
                "off: Steam is not started here (a recording, a test or a tool)".into()
            }
            (_, SteamMode::Off) => format!("off: {}", self.reason),
            (_, m) => m.name().into(),
        }
    }

    /// Messages for the game's log since the last call: `(is_warning, text)`.
    pub fn take_log(&mut self) -> Vec<(bool, String)> {
        std::mem::take(&mut self.log)
    }

    fn warn(&mut self, text: String) {
        if self.log.len() < 64 {
            self.log.push((true, text));
        }
    }

    fn info(&mut self, text: String) {
        if self.log.len() < 64 {
            self.log.push((false, text));
        }
    }

    /// Runs Steam's callbacks (once a frame).
    pub fn update(&mut self) {
        #[cfg(feature = "steam")]
        if let Backend::Real(r) = &mut self.backend {
            r.update();
        }
    }

    /// With the simulated Steam: runs `f` on its state when it is available.
    fn with_sim<T>(&self, f: impl FnOnce(&mut SimulatedSteam) -> T) -> Option<T> {
        match &self.backend {
            Backend::Simulated(s) if self.mode() == SteamMode::Simulated => {
                Some(f(&mut sim_lock(s)))
            }
            _ => None,
        }
    }

    /// The player's Steam name ("" when off).
    pub fn user_name(&self) -> String {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.user_name(),
            _ => self.with_sim(|s| s.user_name.clone()).unwrap_or_default(),
        }
    }

    /// The player's 64-bit Steam ID (0 when off).
    pub fn user_id(&self) -> u64 {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.user_id(),
            _ => self.with_sim(|s| s.user_id).unwrap_or(0),
        }
    }

    /// The game's App ID as Steam sees it (0 when off).
    pub fn app_id(&self) -> u32 {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.app_id(),
            _ => self.with_sim(|s| s.settings.app_id).unwrap_or(0),
        }
    }

    /// The language the player runs the game in on Steam ("english", ...;
    /// "" when off).
    pub fn language(&self) -> String {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.language(),
            _ => self.with_sim(|_| "english".to_string()).unwrap_or_default(),
        }
    }

    /// Checks a name the game uses against the declared ones (simulated
    /// Steam only): false, with a log line, for an undeclared name.
    fn declared(&mut self, what: &str, id: &str, known: bool) -> bool {
        if !known {
            self.warn(format!(
                "steam: {what} `{id}` is not declared in Project Settings > Steam (Steam would ignore it)"
            ));
        }
        known
    }

    /// Unlocks an achievement; false when Steam is off or it is unknown.
    pub fn unlock_achievement(&mut self, id: &str) -> bool {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.set_achievement(id, true),
            _ => {
                let Some((known, name, fresh)) = self.with_sim(|s| {
                    let known = s.settings.achievement(id).map(|a| a.name.clone());
                    let fresh = known.is_some() && !s.unlocked.iter().any(|u| u == id);
                    if fresh {
                        s.unlocked.push(id.to_string());
                    }
                    (known.is_some(), known.unwrap_or_default(), fresh)
                }) else {
                    return false;
                };
                if !self.declared("achievement", id, known) {
                    return false;
                }
                if fresh {
                    let shown = if name.is_empty() { id } else { &name };
                    self.info(format!("steam (simulated): achievement unlocked: {shown}"));
                }
                true
            }
        }
    }

    /// Locks an achievement again (for testing; games rarely do this).
    pub fn clear_achievement(&mut self, id: &str) -> bool {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.set_achievement(id, false),
            _ => {
                let Some(known) = self.with_sim(|s| {
                    s.unlocked.retain(|u| u != id);
                    s.settings.achievement(id).is_some()
                }) else {
                    return false;
                };
                self.declared("achievement", id, known)
            }
        }
    }

    /// Is the achievement unlocked? (false when off or unknown)
    pub fn achievement_unlocked(&mut self, id: &str) -> bool {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.achievement(id),
            _ => {
                let Some((known, on)) = self.with_sim(|s| {
                    (
                        s.settings.achievement(id).is_some(),
                        s.unlocked.iter().any(|u| u == id),
                    )
                }) else {
                    return false;
                };
                self.declared("achievement", id, known) && on
            }
        }
    }

    /// Sets a stat (an int stat takes the value rounded towards zero);
    /// call [`Steam::store_stats`] to send it. False when off or unknown.
    pub fn set_stat(&mut self, id: &str, value: f64) -> bool {
        if !value.is_finite() {
            self.warn(format!("steam: stat `{id}` must be set to a number"));
            return false;
        }
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.set_stat(id, value),
            _ => {
                let Some(known) = self.with_sim(|s| {
                    let Some(kind) = s.settings.stat(id).map(|st| st.kind) else {
                        return false;
                    };
                    let v = match kind {
                        SteamStatKind::Int => value.trunc(),
                        SteamStatKind::Float => value,
                    };
                    s.stats.insert(id.to_string(), v);
                    true
                }) else {
                    return false;
                };
                self.declared("stat", id, known)
            }
        }
    }

    /// A stat's value (0 when off or unknown).
    pub fn stat(&mut self, id: &str) -> f64 {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.stat(id),
            _ => {
                let Some((known, v)) = self.with_sim(|s| match s.settings.stat(id) {
                    Some(st) => (true, s.stats.get(id).copied().unwrap_or(st.default)),
                    None => (false, 0.0),
                }) else {
                    return 0.0;
                };
                self.declared("stat", id, known);
                v
            }
        }
    }

    /// Sends the stats and achievements to Steam (Steam shows unlock
    /// notifications then). False when off.
    pub fn store_stats(&mut self) -> bool {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.store_stats(),
            _ => self
                .with_sim(|s| {
                    s.stored_stats = s.stats.clone();
                    s.stores += 1;
                })
                .is_some(),
        }
    }

    /// Sets a rich presence key ("status", "steam_display", ...); an empty
    /// value removes it. False when off or too long.
    pub fn set_rich_presence(&mut self, key: &str, value: &str) -> bool {
        if key.is_empty() || key.len() > MAX_PRESENCE_KEY || value.len() > MAX_PRESENCE_VALUE {
            self.warn(format!(
                "steam: rich presence keys are 1 to {MAX_PRESENCE_KEY} bytes, values up to {MAX_PRESENCE_VALUE}"
            ));
            return false;
        }
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.set_rich_presence(key, value),
            _ => self
                .with_sim(|s| {
                    if value.is_empty() {
                        s.presence.remove(key);
                    } else {
                        s.presence.insert(key.to_string(), value.to_string());
                    }
                })
                .is_some(),
        }
    }

    /// Removes every rich presence key.
    pub fn clear_rich_presence(&mut self) {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.clear_rich_presence(),
            _ => {
                self.with_sim(|s| s.presence.clear());
            }
        }
    }

    /// Opens the Steam overlay on a page: `friends`, `community`,
    /// `players`, `settings`, `officialgamegroup`, `stats`, `achievements`.
    pub fn open_overlay(&mut self, dialog: &str) -> bool {
        const DIALOGS: &[&str] = &[
            "friends",
            "community",
            "players",
            "settings",
            "officialgamegroup",
            "stats",
            "achievements",
        ];
        if !DIALOGS.contains(&dialog) {
            self.warn(format!(
                "steam.open_overlay: `{dialog}` is not an overlay page ({})",
                DIALOGS.join(", ")
            ));
            return false;
        }
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.open_overlay(dialog),
            _ => self
                .with_sim(|s| s.remember_overlay(format!("dialog {dialog}")))
                .is_some(),
        }
    }

    /// Opens the overlay's store page of `app_id` (0: this game), e.g. a
    /// DLC to buy.
    pub fn open_store(&mut self, app_id: u32) -> bool {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.open_store(app_id),
            _ => self
                .with_sim(|s| {
                    let id = if app_id == 0 {
                        s.settings.app_id
                    } else {
                        app_id
                    };
                    s.remember_overlay(format!("store {id}"));
                })
                .is_some(),
        }
    }

    /// Opens a web page in the overlay (http or https).
    pub fn open_url(&mut self, url: &str) -> bool {
        let lower = url.to_ascii_lowercase();
        if url.len() > MAX_URL || !(lower.starts_with("https://") || lower.starts_with("http://")) {
            self.warn(format!("steam.open_url: `{url}` is not an http(s) address"));
            return false;
        }
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.open_url(url),
            _ => self
                .with_sim(|s| s.remember_overlay(format!("url {url}")))
                .is_some(),
        }
    }

    /// Is the Steam overlay open right now (pause the game while it is)?
    pub fn overlay_active(&self) -> bool {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.overlay_active(),
            _ => false,
        }
    }

    /// Does the player own the DLC (and is it installed)?
    pub fn owns_dlc(&self, app_id: u32) -> bool {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.owns_dlc(app_id),
            _ => self
                .with_sim(|s| {
                    s.settings
                        .dlc
                        .iter()
                        .any(|d| d.app_id == app_id && d.owned_in_editor)
                })
                .unwrap_or(false),
        }
    }

    /// Sends a score to a leaderboard (kept when better than the player's
    /// best). False when off or the board is unknown (simulated).
    pub fn upload_score(&mut self, board: &str, score: i64) -> bool {
        if let Err(e) = ember_core::steam::validate_api_name(board) {
            self.warn(format!("steam.upload_score: leaderboard `{board}`: {e}"));
            return false;
        }
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.upload_score(board, score),
            _ => {
                let Some(known) = self.with_sim(|s| {
                    if !s.settings.leaderboards.iter().any(|b| b == board) {
                        return false;
                    }
                    let name = s.user_name.clone();
                    let rows = s.boards.entry(board.to_string()).or_default();
                    if let Some(e) = rows.iter_mut().find(|e| e.name == name) {
                        e.score = e.score.max(score);
                    } else if rows.len() < MAX_BOARD_ENTRIES {
                        rows.push(BoardEntry {
                            rank: 0,
                            name,
                            score,
                        });
                    }
                    rows.sort_by(|a, b| b.score.cmp(&a.score).then(a.name.cmp(&b.name)));
                    for (i, e) in rows.iter_mut().enumerate() {
                        e.rank = i as i64 + 1;
                    }
                    true
                }) else {
                    return false;
                };
                self.declared("leaderboard", board, known)
            }
        }
    }

    /// Asks for the best `count` scores of a board; they arrive later
    /// ([`Steam::scores`] returns them once [`Steam::scores_ready`]).
    pub fn request_scores(&mut self, board: &str, count: usize) -> bool {
        let count = count.clamp(1, MAX_BOARD_ENTRIES);
        if let Err(e) = ember_core::steam::validate_api_name(board) {
            self.warn(format!("steam.request_scores: leaderboard `{board}`: {e}"));
            return false;
        }
        let downloads = self.downloads.clone();
        let mut lock = downloads.lock().unwrap_or_else(|p| p.into_inner());
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => {
                lock.insert(board.to_string(), None);
                drop(lock);
                r.request_scores(board, count, self.downloads.clone())
            }
            _ => {
                let Some(rows) = self.with_sim(|s| {
                    s.settings
                        .leaderboards
                        .iter()
                        .any(|b| b == board)
                        .then(|| s.boards.get(board).cloned().unwrap_or_default())
                }) else {
                    return false;
                };
                let known = rows.is_some();
                if let Some(mut rows) = rows {
                    rows.truncate(count);
                    lock.insert(board.to_string(), Some(rows));
                }
                drop(lock);
                self.declared("leaderboard", board, known)
            }
        }
    }

    /// Have the scores asked for with [`Steam::request_scores`] arrived?
    pub fn scores_ready(&self, board: &str) -> bool {
        self.downloads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(board)
            .is_some_and(Option::is_some)
    }

    /// The downloaded scores of a board, best first (empty until ready).
    pub fn scores(&self, board: &str) -> Vec<BoardEntry> {
        self.downloads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(board)
            .cloned()
            .flatten()
            .unwrap_or_default()
    }

    /// Is Steam Cloud on for this game and this player?
    pub fn cloud_enabled(&self) -> bool {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.cloud_enabled(),
            _ => self.with_sim(|s| s.settings.cloud_saves).unwrap_or(false),
        }
    }

    /// The save store that mirrors the game's slots to Steam Cloud, when
    /// Steam is there and the project keeps saves in the cloud.
    pub fn cloud_backend(&self, settings: &SteamSettings) -> Option<Arc<dyn SaveBackend>> {
        if !settings.cloud_saves {
            return None;
        }
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.cloud_backend(),
            _ => self.with_sim(|s| s.cloud.clone() as Arc<dyn SaveBackend>),
        }
    }

    // ----------------------------------------------------- lobbies and P2P

    /// A link that reaches other Steam users over Steam's relays (the
    /// simulated Steam: a link inside this process). `None` when off.
    pub fn p2p_link(&self) -> Option<Box<dyn ember_net::Link>> {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => Some(r.p2p_link()),
            _ => self
                .with_sim(|_| Box::new(lock_lobbies().hub.open(None)) as Box<dyn ember_net::Link>),
        }
    }

    /// Opens a lobby for a game hosted at `host` (the simulated Steam
    /// registers it right away; Steam answers later, see
    /// [`Steam::created_lobby`]).
    pub fn create_lobby(&mut self, max_members: usize, host: Option<ember_net::LinkAddr>) {
        let lobby = self.lobby.clone();
        lock(&lobby).created = None;
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.create_lobby(max_members, lobby),
            _ => {
                if let Some(ember_net::LinkAddr::Memory(addr)) = host
                    && self.available()
                {
                    let mut reg = lock_lobbies();
                    reg.next += 1;
                    let id = SIM_LOBBY_BASE + reg.next;
                    reg.lobbies.insert(id, addr);
                    lock(&lobby).created = Some(id);
                }
                let _ = max_members;
            }
        }
    }

    /// The lobby [`Steam::create_lobby`] opened, once it exists.
    pub fn created_lobby(&self) -> Option<u64> {
        lock(&self.lobby).created
    }

    /// Enters a lobby; [`Steam::joined_lobby`] gives its host's address.
    pub fn join_lobby(&mut self, lobby: u64) {
        let state = self.lobby.clone();
        lock(&state).joined = None;
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.join_lobby(lobby, state),
            _ => {
                let found = if self.available() {
                    let reg = lock_lobbies();
                    reg.lobbies
                        .get(&lobby)
                        .copied()
                        .filter(|a| reg.hub.is_open(*a))
                } else {
                    None
                };
                lock(&state).joined = Some(match found {
                    Some(a) => Ok(ember_net::LinkAddr::Memory(a)),
                    None => Err(format!(
                        "there is no lobby {lobby} (it closed, or the id is wrong)"
                    )),
                });
            }
        }
    }

    /// The answer to [`Steam::join_lobby`] (taken), once there is one.
    pub fn joined_lobby(&mut self) -> Option<Result<ember_net::LinkAddr, String>> {
        lock(&self.lobby).joined.take()
    }

    /// Leaves (or closes) a lobby.
    pub fn leave_lobby(&mut self, lobby: u64) {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.leave_lobby(lobby),
            _ => {
                lock_lobbies().lobbies.remove(&lobby);
            }
        }
    }

    /// Asks for the open lobbies of this game ([`Steam::lobbies`] has them
    /// when Steam answers; the simulated Steam answers at once).
    pub fn request_lobbies(&mut self) {
        let state = self.lobby.clone();
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.request_lobbies(state),
            _ => {
                let list = if self.available() {
                    let mut reg = lock_lobbies();
                    let hub = reg.hub.clone();
                    reg.lobbies.retain(|_, a| hub.is_open(*a));
                    reg.lobbies.keys().copied().collect()
                } else {
                    Vec::new()
                };
                lock(&state).list = list;
            }
        }
    }

    /// The lobbies found by the last [`Steam::request_lobbies`].
    pub fn lobbies(&self) -> Vec<u64> {
        lock(&self.lobby).list.clone()
    }

    /// Opens the overlay's invite dialog for `lobby`.
    pub fn invite_friends(&mut self, lobby: u64) -> bool {
        match &self.backend {
            #[cfg(feature = "steam")]
            Backend::Real(r) => r.invite_friends(lobby),
            _ => self
                .with_sim(|s| s.remember_overlay(format!("invite friends to lobby {lobby}")))
                .is_some(),
        }
    }

    /// A lobby a friend invited this player to (Steam's "Join Game", or a
    /// game started with `+connect_lobby <id>`), taken.
    pub fn take_invite(&mut self) -> Option<u64> {
        lock(&self.lobby).invite.take()
    }

    /// The simulated Steam: pretends a friend invited this player to
    /// `lobby` (the editor's way to test invites).
    pub fn simulate_invite(&mut self, lobby: u64) {
        if self.mode() == SteamMode::Simulated {
            lock(&self.lobby).invite = Some(lobby);
        }
    }
}

/// Lobby ids of the simulated Steam start here (real lobby ids are Steam
/// IDs of this size too).
const SIM_LOBBY_BASE: u64 = 109_775_240_000_000_000;

/// Where lobby requests stand (shared with Steam's callbacks).
#[derive(Debug, Default)]
pub(crate) struct LobbyState {
    pub(crate) created: Option<u64>,
    pub(crate) joined: Option<Result<ember_net::LinkAddr, String>>,
    pub(crate) list: Vec<u64>,
    pub(crate) invite: Option<u64>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The simulated Steam's lobbies: every game in this process (the editor's
/// play session and its headless clients) sees the same ones, and their
/// P2P links meet in one hub.
#[derive(Debug, Default)]
struct SimLobbies {
    hub: ember_net::MemoryHub,
    /// Lobby id to the host's link address.
    lobbies: BTreeMap<u64, u64>,
    next: u64,
}

fn lock_lobbies() -> std::sync::MutexGuard<'static, SimLobbies> {
    static LOBBIES: std::sync::OnceLock<Mutex<SimLobbies>> = std::sync::OnceLock::new();
    lock(LOBBIES.get_or_init(Mutex::default))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::steam::{SteamAchievement, SteamDlc, SteamStat};

    fn settings() -> SteamSettings {
        SteamSettings {
            app_id: 480,
            achievements: vec![SteamAchievement {
                id: "ACH_WIN".into(),
                name: "Winner".into(),
                ..SteamAchievement::default()
            }],
            stats: vec![
                SteamStat {
                    id: "Wins".into(),
                    ..SteamStat::default()
                },
                SteamStat {
                    id: "BestTime".into(),
                    kind: SteamStatKind::Float,
                    default: 99.0,
                },
            ],
            leaderboards: vec!["Fastest".into()],
            dlc: vec![SteamDlc {
                app_id: 1001,
                name: "Extra".into(),
                owned_in_editor: true,
            }],
            cloud_saves: true,
            ..SteamSettings::default()
        }
    }

    #[test]
    fn off_steam_answers_nothing_quietly() {
        let mut s = Steam::off("no Steam here");
        assert_eq!(s.mode(), SteamMode::Off);
        assert!(!s.available());
        assert!(s.status().contains("no Steam here"));
        assert!(
            Steam::default()
                .status()
                .starts_with("off: Steam is not started")
        );
        assert!(!s.unlock_achievement("ACH_WIN"));
        assert!(!s.set_stat("Wins", 1.0));
        assert_eq!(s.stat("Wins"), 0.0);
        assert!(!s.store_stats());
        assert!(!s.open_store(0));
        assert!(!s.owns_dlc(1001));
        assert!(!s.upload_score("Fastest", 3));
        assert_eq!(s.user_name(), "");
        assert!(s.cloud_backend(&settings()).is_none());
        assert!(s.take_log().is_empty(), "no noise");
        // Without an App ID an exported game never starts Steam.
        match Steam::start(&SteamSettings::default()) {
            SteamStart::Run(s) => assert_eq!(s.mode(), SteamMode::Off),
            SteamStart::RestartThroughSteam => panic!("no restart without an App ID"),
        }
    }

    #[test]
    fn the_simulated_steam_keeps_achievements_stats_and_boards() {
        let state = Arc::new(Mutex::new(SimulatedSteam::new(settings())));
        let mut s = Steam::simulated(state.clone());
        assert_eq!(s.mode(), SteamMode::Simulated);
        assert_eq!(s.user_name(), "Player");
        assert_eq!(s.app_id(), 480);
        assert!(!s.achievement_unlocked("ACH_WIN"));
        assert!(s.unlock_achievement("ACH_WIN"));
        assert!(s.unlock_achievement("ACH_WIN"), "twice is fine");
        assert!(s.achievement_unlocked("ACH_WIN"));
        let log = s.take_log();
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(log[0].1.contains("achievement unlocked: Winner"));
        // An undeclared name is a warning, not a silent no-op.
        assert!(!s.unlock_achievement("ACH_TYPO"));
        assert!(s.take_log()[0].1.contains("not declared"));
        // Stats: int stats drop the fraction; defaults until set.
        assert_eq!(s.stat("BestTime"), 99.0);
        assert!(s.set_stat("Wins", 2.7));
        assert_eq!(s.stat("Wins"), 2.0);
        assert!(!s.set_stat("Wins", f64::NAN));
        assert!(s.store_stats());
        assert_eq!(state.lock().unwrap().stored_stats.get("Wins"), Some(&2.0));
        // Leaderboards keep each player's best, best first.
        assert!(s.upload_score("Fastest", 30));
        assert!(s.upload_score("Fastest", 10));
        assert!(!s.upload_score("Nope", 1));
        assert!(s.request_scores("Fastest", 10));
        assert!(s.scores_ready("Fastest"));
        let rows = s.scores("Fastest");
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].rank, rows[0].score), (1, 30));
        // Presence, overlay, DLC.
        assert!(s.set_rich_presence("status", "Level 2"));
        assert!(!s.set_rich_presence("", "x"));
        assert!(s.open_store(0));
        assert!(s.open_url("https://example.com/page"));
        assert!(!s.open_url("file:///etc/passwd"));
        assert!(s.open_overlay("achievements"));
        assert!(!s.open_overlay("nope"));
        assert!(s.owns_dlc(1001) && !s.owns_dlc(1002));
        assert!(s.cloud_backend(&settings()).is_some());
        let j = state.lock().unwrap().to_json();
        assert_eq!(j["unlocked"][0], "ACH_WIN");
        assert_eq!(j["rich_presence"]["status"], "Level 2");
        assert_eq!(j["overlay"][0], "store 480");
        assert_eq!(j["leaderboards"]["Fastest"][0]["score"], 30);
        // The editor pretends Steam is not running: the game's fallback.
        state.lock().unwrap().offline = true;
        assert!(!s.available());
        assert!(!s.unlock_achievement("ACH_WIN"));
        assert!(s.status().contains("pretends"));
        state.lock().unwrap().offline = false;
        // Reset forgets the game's progress, not the settings.
        state.lock().unwrap().reset();
        assert!(!s.achievement_unlocked("ACH_WIN"));
        assert_eq!(s.app_id(), 480);
    }
}
