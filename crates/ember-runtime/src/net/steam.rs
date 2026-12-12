//! Online games through Steam: a host opens a lobby (friends-only on real
//! Steam) and listens on Steam P2P; friends join the lobby (from a list,
//! an invite or the overlay's "Join Game") and connect to its owner. Steam
//! relays the traffic, so nobody opens ports or shares an address. In the
//! editor the simulated Steam keeps lobbies inside the process, so the play
//! session and its headless clients can meet through them.

use ember_net::NetSession;

use super::Transport;
use crate::scripts::Hook;
use crate::state::GameState;
use spark::Value;

/// How long joining a lobby may take.
const JOIN_WAIT: f64 = 20.0;

/// `net.host_steam`: hosts over Steam P2P and opens a lobby.
///
/// # Errors
/// Already online, or Steam is off.
pub(crate) fn host(state: &mut GameState) -> Result<(), String> {
    if state.net.session.is_some() || state.net.steam_join.is_some() {
        return Err("already in an online game (call net.leave() first)".into());
    }
    let Some(link) = state.steam.p2p_link() else {
        return Err(format!("Steam is not available ({})", state.steam.status()));
    };
    let at = link.local_addr();
    let session = NetSession::host(link, state.net.config());
    super::start(state, session, Transport::Steam);
    let max = state.net.max_players;
    state.steam.create_lobby(max, at);
    state.net.lobby_id = None;
    poll_lobby(state);
    state.log.info(
        "net",
        format!("hosting through Steam (up to {max} players)"),
    );
    Ok(())
}

/// `net.join_steam`: enters a lobby, then connects to its host.
///
/// # Errors
/// Already online, Steam is off, or `lobby` is not a lobby id.
pub(crate) fn join(state: &mut GameState, lobby: &str) -> Result<(), String> {
    if state.net.session.is_some() || state.net.steam_join.is_some() {
        return Err("already in an online game (call net.leave() first)".into());
    }
    if !state.steam.available() {
        return Err(format!("Steam is not available ({})", state.steam.status()));
    }
    let id: u64 = lobby
        .trim()
        .parse()
        .map_err(|_| format!("\"{lobby}\" is not a lobby id"))?;
    state.steam.join_lobby(id);
    state.net.steam_join = Some((id, state.net.clock));
    state.net.error.clear();
    state.log.info("net", format!("joining Steam lobby {id}"));
    Ok(())
}

/// Lobby bookkeeping, once a frame: a hosted lobby's id, and the answer to
/// a lobby join (which starts the session or reports why not).
pub(crate) fn update(state: &mut GameState) {
    poll_lobby(state);
    let Some((lobby, since)) = state.net.steam_join else {
        return;
    };
    let answer = state.steam.joined_lobby();
    let failed = |state: &mut GameState, why: String| {
        state.net.steam_join = None;
        state.log.warn("net", format!("disconnected: {why}"));
        state.net.error.clone_from(&why);
        state
            .net
            .queued
            .push((Hook::NetDisconnected, vec![Value::str(&why)]));
    };
    match answer {
        Some(Ok(host)) => {
            state.net.steam_join = None;
            let Some(link) = state.steam.p2p_link() else {
                failed(state, "Steam stopped".into());
                return;
            };
            let session = NetSession::join(link, host, state.net.config());
            super::start(state, session, Transport::Steam);
            state.net.lobby_id = Some(lobby);
            state.net.lobby = lobby.to_string();
        }
        Some(Err(why)) => failed(state, why),
        None if state.net.clock - since > JOIN_WAIT => {
            failed(state, format!("Steam did not answer about lobby {lobby}"));
        }
        None => {}
    }
}

fn poll_lobby(state: &mut GameState) {
    if state.net.transport == Transport::Steam
        && state.net.is_host()
        && state.net.lobby_id.is_none()
        && let Some(id) = state.steam.created_lobby()
    {
        state.net.lobby_id = Some(id);
        state.net.lobby = id.to_string();
        state.log.info("net", format!("Steam lobby {id} is open"));
    }
}

/// Closes the lobby of a session that ends.
pub(crate) fn leave(state: &mut GameState) {
    state.net.steam_join = None;
    if let Some(id) = state.net.lobby_id.take() {
        state.steam.leave_lobby(id);
    }
}

/// `net.find_lobbies`: the open lobbies Steam reported last (asking again).
pub(crate) fn lobbies(state: &mut GameState) -> Vec<String> {
    if !state.steam.available() {
        return Vec::new();
    }
    if state.net.clock - state.net.lobbies_asked >= 2.0 || state.net.lobbies_asked == 0.0 {
        state.net.lobbies_asked = state.net.clock.max(1e-9);
        state.steam.request_lobbies();
    }
    state
        .steam
        .lobbies()
        .into_iter()
        .map(|l| l.to_string())
        .collect()
}

/// `net.invite_friends`: the overlay's invite dialog for the hosted lobby.
pub(crate) fn invite(state: &mut GameState) -> bool {
    match state.net.lobby_id {
        Some(id) if state.net.is_host() => state.steam.invite_friends(id),
        _ => false,
    }
}

/// `net.pending_invite`: a lobby a friend invited this player to ("" none).
pub(crate) fn pending_invite(state: &mut GameState) -> String {
    if state.net.invite.is_none() {
        state.net.invite = state.steam.take_invite();
    }
    state
        .net
        .invite
        .take()
        .map(|l| l.to_string())
        .unwrap_or_default()
}
