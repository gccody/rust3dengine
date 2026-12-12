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
    _invite_callback: CallbackHandle,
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
            let lobby: Lobby = Arc::default();
            let invites = watch_invites(&client, lobby.clone());
            let real = RealSteam {
                client,
                settings: settings.clone(),
                overlay,
                _overlay_callback: handle,
                _invite_callback: invites,
                boards: Arc::new(Mutex::new(HashMap::new())),
            };
            let mut steam = Steam {
                backend: super::Backend::Real(Box::new(real)),
                lobby,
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

// ----------------------------------------------------------- lobbies and P2P

/// Packets to and from Steam users through Steam's relays (Steam Networking
/// Messages, channel 0, unreliable: Ember's session layer does reliability).
pub(super) struct SteamLink {
    messages: steamworks::networking_messages::NetworkingMessages,
    me: u64,
    inbox: std::collections::VecDeque<(u64, Vec<u8>)>,
}

impl std::fmt::Debug for SteamLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SteamLink")
            .field("me", &self.me)
            .finish_non_exhaustive()
    }
}

impl ember_net::Link for SteamLink {
    fn send(&mut self, to: &ember_net::LinkAddr, packet: &[u8]) -> std::io::Result<()> {
        use steamworks::networking_types::{NetworkingIdentity, SendFlags};
        let ember_net::LinkAddr::Steam(id) = *to else {
            return Ok(());
        };
        let who = NetworkingIdentity::new_steam_id(steamworks::SteamId::from_raw(id));
        // A failed send is packet loss; the session resends or times out.
        let _ = self.messages.send_message_to_user(
            who,
            SendFlags::UNRELIABLE_NO_NAGLE | SendFlags::AUTO_RESTART_BROKEN_SESSION,
            packet,
            0,
        );
        Ok(())
    }

    fn recv(&mut self, buf: &mut [u8]) -> std::io::Result<Option<(ember_net::LinkAddr, usize)>> {
        if self.inbox.is_empty() {
            for m in self.messages.receive_messages_on_channel(0, 256) {
                if let Some(from) = m.identity_peer().steam_id() {
                    self.inbox.push_back((from.raw(), m.data().to_vec()));
                }
            }
        }
        while let Some((from, data)) = self.inbox.pop_front() {
            if data.len() <= buf.len() {
                buf[..data.len()].copy_from_slice(&data);
                return Ok(Some((ember_net::LinkAddr::Steam(from), data.len())));
            }
        }
        Ok(None)
    }

    fn local_addr(&self) -> Option<ember_net::LinkAddr> {
        Some(ember_net::LinkAddr::Steam(self.me))
    }
}

type Lobby = Arc<Mutex<super::LobbyState>>;

fn lobby_lock(l: &Lobby) -> std::sync::MutexGuard<'_, super::LobbyState> {
    l.lock().unwrap_or_else(|p| p.into_inner())
}

impl RealSteam {
    /// A P2P link; sessions from anyone are accepted (Ember's handshake
    /// decides who gets in).
    pub(super) fn p2p_link(&self) -> Box<dyn ember_net::Link> {
        let messages = self.client.networking_messages();
        messages.session_request_callback(|request| {
            request.accept();
        });
        Box::new(SteamLink {
            messages,
            me: self.client.user().steam_id().raw(),
            inbox: std::collections::VecDeque::new(),
        })
    }

    pub(super) fn create_lobby(&self, max_members: usize, lobby: Lobby) {
        let max = u32::try_from(max_members.clamp(2, 250)).unwrap_or(2);
        self.client.matchmaking().create_lobby(
            steamworks::LobbyType::FriendsOnly,
            max,
            move |result| {
                if let Ok(id) = result {
                    lobby_lock(&lobby).created = Some(id.raw());
                }
            },
        );
    }

    pub(super) fn join_lobby(&self, id: u64, lobby: Lobby) {
        let client = self.client.clone();
        self.client
            .matchmaking()
            .join_lobby(steamworks::LobbyId::from_raw(id), move |result| {
                lobby_lock(&lobby).joined = Some(match result {
                    Ok(l) => {
                        let owner = client.matchmaking().lobby_owner(l).raw();
                        if owner == 0 {
                            Err("the lobby has no host".to_string())
                        } else {
                            Ok(ember_net::LinkAddr::Steam(owner))
                        }
                    }
                    Err(()) => Err(format!(
                        "could not enter lobby {id} (full, closed or private)"
                    )),
                });
            });
    }

    pub(super) fn leave_lobby(&self, id: u64) {
        self.client
            .matchmaking()
            .leave_lobby(steamworks::LobbyId::from_raw(id));
    }

    pub(super) fn request_lobbies(&self, lobby: Lobby) {
        self.client.matchmaking().request_lobby_list(move |result| {
            if let Ok(list) = result {
                lobby_lock(&lobby).list = list.iter().map(steamworks::LobbyId::raw).collect();
            }
        });
    }

    pub(super) fn invite_friends(&self, id: u64) -> bool {
        self.client
            .friends()
            .activate_invite_dialog(steamworks::LobbyId::from_raw(id));
        true
    }
}

/// Remembers lobbies friends invite the player to: Steam's "Join Game"
/// while the game runs, and `+connect_lobby <id>` when Steam starts it for
/// an invite. The callback handle lives as long as the game.
pub(super) fn watch_invites(client: &Client, lobby: Lobby) -> CallbackHandle {
    let mut args = std::env::args().skip_while(|a| a != "+connect_lobby");
    if args.next().is_some()
        && let Some(id) = args.next().and_then(|a| a.parse::<u64>().ok())
    {
        lobby_lock(&lobby).invite = Some(id);
    }
    client.register_callback(move |v: steamworks::GameLobbyJoinRequested| {
        lobby_lock(&lobby).invite = Some(v.lobby_steam_id.raw());
    })
}
