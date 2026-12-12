//! Online multiplayer for games: sessions, replication and network
//! messages between scripts (`net.*` in Spark, see `docs/multiplayer.md`).
//!
//! The model is Godot's high-level multiplayer and Unity's Netcode: one
//! player hosts (server *and* player, peer id 1), others join by address
//! (or through a Steam lobby). The host is the authority: it owns the scene
//! and every networked entity unless it hands one to a player
//! (`e.network_owner`), whose game then sends that entity's state instead —
//! the usual setup for each player's character, so it answers its owner's
//! input without a round trip. Every peer runs every script; scripts ask
//! `self.is_network_owner` or `net.is_server()` before doing what only the
//! authority should do.
//!
//! What travels, per frame:
//!
//! * **State** (unreliable, each entity at its [`NetworkSync::rate`]): the
//!   transform, velocities and chosen script variables of the networked
//!   entities a peer is authority for. Receivers buffer it and show remote
//!   entities a little in the past, interpolating between updates
//!   (extrapolating briefly with the velocity when one is late). Dynamic
//!   bodies a peer is not authority for become kinematic there, so local
//!   physics never fights the authority.
//! * **World changes** (reliable, host to clients): the scene (clients
//!   follow the host's level changes), networked prefab spawns
//!   (`net.spawn`), despawns and ownership. A client joining late gets all
//!   of it first.
//! * **Script messages** (`net.send`/`net.broadcast`, received by
//!   `fn on_net_message(from: int, msg: T)`) and **remote calls**
//!   (`net.rpc(e, "function", value)` calls a `pub fn` of `e`'s script on
//!   other peers). Values travel as save values (`crate::save_values`),
//!   so anything `save.set_value` stores can be sent, typed on both ends.
//!
//! The host checks what clients send: state only for entities the sender
//! owns, finite and bounded numbers, script variables only when the
//! entity's [`NetworkSync`] lists them, values that match the receiver's
//! types; the transport (`ember-net`) limits sizes and rates per client.
//!
//! Identity: scene entities are matched across machines by their position
//! in the scene file (the same scene expands the same way everywhere),
//! spawned ones by an id the host assigns. Scenes and spawns are tied to the
//! host's scene generation, so a message about the previous level never
//! touches the next one.

pub(crate) mod steam;
pub(crate) mod wire;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::time::Duration;

use ember_core::glam::{Quat, Vec3};
use ember_core::{BodyType, EntityId, NetworkSync, RigidBody, Transform};
use ember_net::{
    Channel, HOST_ID, LinkAddr, NetConfig, NetEvent, NetSession, PeerId, SessionState,
};
use spark::{Type, Value};

use crate::scripts::Hook;
use crate::signals::SignalCall;
use crate::state::GameState;
use wire::{Entry, Msg};

pub use ember_net::{DEFAULT_PORT, LinkConditions, MAX_PEERS, MemoryHub};

/// Net ids of scene entities: this bit and the entity's rank in its scene.
const SCENE_BIT: u64 = 1 << 62;
/// Net ids of networked spawns: this bit and a counter.
const SPAWN_BIT: u64 = 1 << 61;
/// Largest coordinate accepted from the network.
const MAX_COORD: f32 = 1.0e7;
/// Samples kept per remote entity.
const MAX_SAMPLES: usize = 32;
/// Longest a remote entity keeps moving on its last velocity.
const MAX_EXTRAPOLATION: f64 = 0.25;
/// Messages held back while a client loads the host's scene.
const MAX_DEFERRED: usize = 8192;
/// Longest a client waits for its scene load before giving up on it.
const SCENE_WAIT: f64 = 15.0;
/// Most networked entities (spawns included).
pub const MAX_NETWORKED: usize = 16_384;

/// The function that receives `net.send` values.
pub const MESSAGE_FUNCTION: &str = "on_net_message";
/// `on_peer_joined(id: int)`.
pub const PEER_JOINED_HOOK: &str = "on_peer_joined";
/// `on_peer_left(id: int)`.
pub const PEER_LEFT_HOOK: &str = "on_peer_left";
/// `on_connected()`: a client got in.
pub const CONNECTED_HOOK: &str = "on_connected";
/// `on_disconnected(reason: str)`: a client's session ended.
pub const DISCONNECTED_HOOK: &str = "on_disconnected";

/// How a session reaches its peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// UDP over the internet or a LAN.
    Udp,
    /// Steam P2P through a lobby (real or simulated).
    Steam,
    /// Inside this process (tests).
    Memory,
}

/// One received state of a remote entity.
#[derive(Debug, Clone, Copy)]
struct Sample {
    /// The sender's clock.
    t: f64,
    transform: Option<(Vec3, Quat, Vec3)>,
    velocity: Option<(Vec3, Vec3)>,
}

/// What a peer knows about an entity someone else is authority for.
#[derive(Debug, Default)]
struct Track {
    samples: VecDeque<Sample>,
    /// Who sends it.
    sender: PeerId,
}

/// A networked spawn the host made (for late joiners).
#[derive(Debug, Clone)]
struct Spawned {
    prefab: String,
}

/// Hooks and function calls the frame's network traffic asks for.
#[derive(Debug, Default)]
pub(crate) struct NetCalls {
    pub(crate) hooks: Vec<(Hook, Vec<Value>)>,
    pub(crate) functions: Vec<SignalCall>,
}

/// The game's multiplayer state ([`GameState::net`]).
#[derive(Debug)]
pub struct NetState {
    session: Option<NetSession>,
    transport: Transport,
    error: String,
    max_players: usize,
    conditions: Option<LinkConditions>,
    game_id: u64,
    game_version: String,
    /// Local clock (real seconds since the game started).
    clock: f64,
    /// The host's scene loads, as far as this peer knows.
    generation: u16,
    /// Networked entities of the running scene by rank, set when it loaded.
    scene_index: BTreeMap<EntityId, u64>,
    ids: BTreeMap<u64, EntityId>,
    net_of: HashMap<EntityId, u64>,
    owners: HashMap<u64, PeerId>,
    spawned: BTreeMap<u64, Spawned>,
    next_spawn: u64,
    remote: HashMap<u64, Track>,
    last_sent: HashMap<u64, f64>,
    /// Dynamic bodies made kinematic while someone else is authority.
    forced: HashMap<EntityId, BodyType>,
    /// A client: the generation of the host scene being loaded, and since when.
    awaiting_scene: Option<(u16, f64)>,
    /// A client: the next scene message is the one sent on joining.
    fresh: bool,
    deferred: VecDeque<(PeerId, Vec<u8>)>,
    /// Per sender: local clock minus sender clock (smallest seen, drifting).
    offsets: HashMap<PeerId, f64>,
    warned: BTreeSet<String>,
    /// Hooks raised outside the frame (a failed `net.join`).
    queued: Vec<(Hook, Vec<Value>)>,
    hub: Option<MemoryHub>,
    /// The Steam lobby as text ("" none).
    lobby: String,
    lobby_id: Option<u64>,
    /// A Steam lobby being entered, and since when.
    steam_join: Option<(u64, f64)>,
    /// When `net.find_lobbies` last asked Steam.
    lobbies_asked: f64,
    /// A Steam invite read by `net.pending_invite` and not yet returned.
    invite: Option<u64>,
}

impl Default for NetState {
    fn default() -> Self {
        Self {
            session: None,
            transport: Transport::Udp,
            error: String::new(),
            max_players: 8,
            conditions: None,
            game_id: 0,
            game_version: String::new(),
            clock: 0.0,
            generation: 0,
            scene_index: BTreeMap::new(),
            ids: BTreeMap::new(),
            net_of: HashMap::new(),
            owners: HashMap::new(),
            spawned: BTreeMap::new(),
            next_spawn: 1,
            remote: HashMap::new(),
            last_sent: HashMap::new(),
            forced: HashMap::new(),
            awaiting_scene: None,
            fresh: false,
            deferred: VecDeque::new(),
            offsets: HashMap::new(),
            warned: BTreeSet::new(),
            queued: Vec::new(),
            hub: None,
            lobby: String::new(),
            lobby_id: None,
            steam_join: None,
            lobbies_asked: 0.0,
            invite: None,
        }
    }
}

/// A snapshot of a session for tools (the editor's play toolbar, RPC).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct NetInfo {
    /// `offline`, `hosting`, `connecting` or `connected`.
    pub status: String,
    /// This peer's id (0 offline).
    pub id: u32,
    /// The other peers.
    pub peers: Vec<u32>,
    /// The hosting port (0 when not hosting over UDP).
    pub port: u16,
    /// Why the last session ended or failed (empty if it did not).
    pub error: String,
    /// Networked entities known.
    pub entities: usize,
}

impl NetState {
    /// Identifies the game: clients of other games or versions are refused.
    pub fn set_game(&mut self, name: &str, version: &str) {
        self.game_id = ember_net::stable_hash(name);
        self.game_version = version
            .chars()
            .take(ember_net::protocol::MAX_VERSION)
            .collect();
    }

    /// Bad network on purpose for the next sessions (the editor's "Play
    /// with N clients" option; `None` for a clean network).
    pub fn set_conditions(&mut self, conditions: Option<LinkConditions>) {
        self.conditions = conditions;
    }

    /// Most players in a hosted game, the host included (2..=64).
    pub fn set_max_players(&mut self, n: usize) {
        self.max_players = n.clamp(2, MAX_PEERS);
    }

    /// In a session (hosting, connecting or connected)?
    pub fn is_active(&self) -> bool {
        self.session.is_some() || self.steam_join.is_some()
    }

    /// Records why hosting or joining failed (`net.error()`).
    pub(crate) fn set_error(&mut self, error: String) {
        self.error = error;
    }

    /// Hosting?
    pub fn is_host(&self) -> bool {
        self.session.as_ref().is_some_and(NetSession::is_host)
    }

    /// A client (connecting or connected)?
    pub fn is_client(&self) -> bool {
        self.session.as_ref().is_some_and(|s| !s.is_host())
    }

    /// `offline`, `hosting`, `connecting` or `connected`.
    pub fn status(&self) -> &'static str {
        match self.session.as_ref().map(NetSession::state) {
            None if self.steam_join.is_some() => "connecting",
            None | Some(SessionState::Closed(_)) => "offline",
            Some(SessionState::Hosting) => "hosting",
            Some(SessionState::Connecting) => "connecting",
            Some(SessionState::Connected) => "connected",
        }
    }

    /// This peer's id: 1 hosting, 2 and up as a client, 0 offline or
    /// still connecting.
    pub fn id(&self) -> PeerId {
        self.session
            .as_ref()
            .and_then(NetSession::local_id)
            .unwrap_or(0)
    }

    /// The other peers, ascending.
    pub fn peers(&self) -> Vec<PeerId> {
        self.session
            .as_ref()
            .map(NetSession::peers)
            .unwrap_or_default()
    }

    /// The UDP port being hosted on (0 otherwise).
    pub fn port(&self) -> u16 {
        match self.session.as_ref().and_then(NetSession::local_addr) {
            Some(LinkAddr::Udp(a)) if self.is_host() => a.port(),
            _ => 0,
        }
    }

    /// Why the last session ended or failed.
    pub fn error(&self) -> &str {
        &self.error
    }

    /// The Steam lobby being hosted or joined ("" none).
    pub fn lobby(&self) -> &str {
        &self.lobby
    }

    /// How the session reaches its peers.
    pub fn transport(&self) -> Transport {
        self.transport
    }

    /// Round-trip time to `peer` in milliseconds (0 unknown).
    pub fn ping_ms(&self, peer: PeerId) -> f64 {
        self.session.as_ref().map_or(0.0, |s| s.rtt(peer) * 1000.0)
    }

    /// For tools.
    pub fn info(&self) -> NetInfo {
        NetInfo {
            status: self.status().to_string(),
            id: self.id(),
            peers: self.peers(),
            port: self.port(),
            error: self.error.clone(),
            entities: self.ids.len(),
        }
    }

    /// The owner of a networked entity (0 offline or not networked).
    pub fn owner_of(&self, id: EntityId) -> PeerId {
        if self.session.is_none() {
            return 0;
        }
        match self.net_of.get(&id) {
            Some(n) => self.owners.get(n).copied().unwrap_or(HOST_ID),
            None => 0,
        }
    }

    /// Does this peer decide about `id`? Always offline, and for entities
    /// that are not networked; otherwise when it owns it.
    pub fn is_authority(&self, id: EntityId) -> bool {
        match (&self.session, self.net_of.get(&id)) {
            (None, _) | (_, None) => true,
            (Some(_), Some(n)) => self.owners.get(n).copied().unwrap_or(HOST_ID) == self.id(),
        }
    }

    /// The network id of an entity (0 when not networked).
    pub fn net_id(&self, id: EntityId) -> u64 {
        self.net_of.get(&id).copied().unwrap_or(0)
    }

    /// The entity with network id `net_id`.
    pub fn entity(&self, net_id: u64) -> Option<EntityId> {
        self.ids.get(&net_id).copied()
    }

    fn config(&self) -> NetConfig {
        NetConfig {
            game_id: self.game_id,
            game_version: self.game_version.clone(),
            max_peers: self.max_players,
            ..NetConfig::default()
        }
    }

    fn max_value(&self) -> usize {
        NetConfig::default().max_message_bytes
    }
}

fn warn_once(state: &mut GameState, key: impl Into<String>, message: impl Into<String>) {
    let key = key.into();
    if state.net.warned.len() < 1024 && state.net.warned.insert(key) {
        state.log.warn("net", message);
    }
}

// ------------------------------------------------------------------ sessions

/// Hosts a game over UDP on `port` (0 picks a free one). Returns the port.
///
/// # Errors
/// Already in a session, or the port cannot be opened.
pub fn host(state: &mut GameState, port: u16) -> Result<u16, String> {
    if state.net.session.is_some() {
        return Err("already in an online game (call net.leave() first)".into());
    }
    let session = NetSession::host_udp(port, state.net.config(), state.net.conditions)
        .map_err(|e| format!("could not host on port {port}: {e}"))?;
    start(state, session, Transport::Udp);
    let port = state.net.port();
    state.log.info(
        "net",
        format!(
            "hosting on port {port} (up to {} players)",
            state.net.max_players
        ),
    );
    Ok(port)
}

/// Joins the game hosted at `address` (`host:port`; the port defaults to
/// [`DEFAULT_PORT`]). Connecting takes a moment: `on_connected` or
/// `on_disconnected` tells how it went.
///
/// # Errors
/// Already in a session, or the address is malformed or unknown.
pub fn join(state: &mut GameState, address: &str) -> Result<(), String> {
    if state.net.session.is_some() {
        return Err("already in an online game (call net.leave() first)".into());
    }
    let session = NetSession::join_udp(address, state.net.config(), state.net.conditions)
        .map_err(|e| format!("cannot join \"{address}\": {e}"))?;
    start(state, session, Transport::Udp);
    state.log.info("net", format!("joining {address}"));
    Ok(())
}

/// Hosts on a link of `hub` at `addr` (simulated Steam, tests).
pub fn host_memory(state: &mut GameState, hub: &MemoryHub, addr: Option<u64>) -> Option<u64> {
    if state.net.session.is_some() {
        return None;
    }
    let link = hub.open(addr);
    let at = link.addr();
    let config = state.net.config();
    let session = match state.net.conditions {
        Some(c) if c.is_active() => {
            NetSession::host(Box::new(ember_net::ConditionedLink::new(link, c)), config)
        }
        _ => NetSession::host(Box::new(link), config),
    };
    state.net.hub = Some(hub.clone());
    start(state, session, Transport::Memory);
    Some(at)
}

/// Joins the session hosted at `addr` of `hub`.
pub fn join_memory(state: &mut GameState, hub: &MemoryHub, addr: u64) -> bool {
    if state.net.session.is_some() {
        return false;
    }
    let link = hub.open(None);
    let config = state.net.config();
    let to = LinkAddr::Memory(addr);
    let session = match state.net.conditions {
        Some(c) if c.is_active() => NetSession::join(
            Box::new(ember_net::ConditionedLink::new(link, c)),
            to,
            config,
        ),
        _ => NetSession::join(Box::new(link), to, config),
    };
    state.net.hub = Some(hub.clone());
    start(state, session, Transport::Memory);
    true
}

/// What a player's command line asks for: `--host [port]` hosts on `port`
/// (default [`DEFAULT_PORT`], 0 for any free port), `--join <address>`
/// joins (`host:port`). The editor's "Play with N clients" starts its
/// client windows with `--join`; a dedicated test machine can use either.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetLaunch {
    /// Host on this port.
    Host(u16),
    /// Join this address.
    Join(String),
}

/// Reads `--host [port]` or `--join <address>` from `args` (the program
/// name included or not). `None` without either flag.
///
/// # Errors
/// Both flags, `--join` without an address, or a port that is not a number
/// up to 65535.
pub fn launch_from_args(args: &[String]) -> Result<Option<NetLaunch>, String> {
    let host = args.iter().position(|a| a == "--host");
    let join = args.iter().position(|a| a == "--join");
    match (host, join) {
        (Some(_), Some(_)) => Err("use either --host or --join, not both".into()),
        (Some(i), None) => match args.get(i + 1).filter(|a| !a.starts_with("--")) {
            None => Ok(Some(NetLaunch::Host(DEFAULT_PORT))),
            Some(p) => p
                .parse::<u16>()
                .map(|p| Some(NetLaunch::Host(p)))
                .map_err(|_| format!("--host {p}: the port must be a number from 0 to 65535")),
        },
        (None, Some(i)) => match args.get(i + 1).filter(|a| !a.starts_with("--")) {
            Some(addr) if !addr.trim().is_empty() => Ok(Some(NetLaunch::Join(addr.clone()))),
            _ => Err("--join needs an address (host:port)".into()),
        },
        (None, None) => Ok(None),
    }
}

/// Starts what [`launch_from_args`] read, before the game's first frame, so
/// scripts already see `net.is_server()` or a connecting client in
/// `on_start`.
///
/// # Errors
/// The port is taken, the address is malformed or unknown.
pub fn launch(state: &mut GameState, launch: &NetLaunch) -> Result<(), String> {
    match launch {
        NetLaunch::Host(port) => host(state, *port).map(|_| ()),
        NetLaunch::Join(address) => join(state, address),
    }
}

/// Starts a session made elsewhere (the Steam module's).
pub(crate) fn start(state: &mut GameState, session: NetSession, transport: Transport) {
    let hosting = session.is_host();
    let net = &mut state.net;
    net.session = Some(session);
    net.transport = transport;
    net.error.clear();
    net.owners.clear();
    net.spawned.clear();
    net.remote.clear();
    net.last_sent.clear();
    net.offsets.clear();
    net.deferred.clear();
    net.awaiting_scene = None;
    net.fresh = !hosting;
    remap_scene(state);
}

/// Leaves the game (a host ends it for everyone).
pub fn leave(state: &mut GameState) {
    steam::leave(state);
    if let Some(mut s) = state.net.session.take() {
        s.close();
        state.log.info("net", "left the online game");
    }
    end_session(state);
}

/// Cleans up after a session: bodies get their own physics back, and the
/// copies of other peers' spawns go away.
fn end_session(state: &mut GameState) {
    let was_host = state.net.is_host();
    steam::leave(state);
    state.net.session = None;
    state.net.hub = None;
    state.net.lobby.clear();
    for (id, body) in std::mem::take(&mut state.net.forced) {
        if let Some(mut rb) = state.world.get_mut::<RigidBody>(id) {
            rb.body_type = body;
        }
    }
    let spawned: Vec<u64> = state.net.spawned.keys().copied().collect();
    let owners = std::mem::take(&mut state.net.owners);
    for net_id in spawned {
        let owner = owners.get(&net_id).copied().unwrap_or(HOST_ID);
        // A host keeps its own spawns; everything else came over the network.
        if (!was_host || owner != HOST_ID)
            && let Some(&e) = state.net.ids.get(&net_id)
        {
            state.destroy(e);
        }
    }
    state.net.spawned.clear();
    state.net.remote.clear();
    state.net.deferred.clear();
    state.net.awaiting_scene = None;
    remap_scene(state);
}

/// Indexes the networked entities of a scene that just loaded (all
/// entities but `persistent`), and, hosting, tells the clients.
pub(crate) fn scene_loaded(state: &mut GameState, persistent: &BTreeSet<EntityId>) {
    let mut index = BTreeMap::new();
    let mut rank: u64 = 0;
    for id in state.world.entities() {
        if persistent.contains(&id) {
            continue;
        }
        rank += 1;
        if state.world.has::<NetworkSync>(id) && index.len() < MAX_NETWORKED {
            index.insert(id, SCENE_BIT | rank);
        }
    }
    state.net.scene_index = index;
    // Spawns belong to their scene.
    state.net.spawned.clear();
    state.net.remote.clear();
    state.net.last_sent.clear();
    state.net.owners.clear();
    state.net.forced.clear();
    if state.net.is_host() {
        state.net.generation = state.net.generation.wrapping_add(1);
        let msg = Msg::Scene {
            path: state.scene_path().to_string(),
            generation: state.net.generation,
        };
        broadcast(state, Channel::Reliable, &msg.encode());
    } else if let Some((g, _)) = state.net.awaiting_scene.take() {
        state.net.generation = g;
    }
    remap_scene(state);
}

/// Rebuilds the id maps from the scene index (spawns are added as they
/// come).
fn remap_scene(state: &mut GameState) {
    let net = &mut state.net;
    net.ids
        .retain(|id, _| id & SPAWN_BIT != 0 && net.spawned.contains_key(id));
    net.net_of.clear();
    for (&n, &e) in &net.ids {
        net.net_of.insert(e, n);
    }
    let index: Vec<(EntityId, u64)> = net.scene_index.iter().map(|(e, n)| (*e, *n)).collect();
    for (e, n) in index {
        if state.world.contains(e) {
            state.net.ids.insert(n, e);
            state.net.net_of.insert(e, n);
        }
    }
    let ids: Vec<u64> = state.net.ids.keys().copied().collect();
    for n in ids {
        refresh_authority(state, n);
    }
}

fn send(state: &mut GameState, peer: PeerId, channel: Channel, bytes: &[u8]) -> bool {
    let Some(s) = state.net.session.as_mut() else {
        return false;
    };
    match s.send(peer, channel, bytes) {
        Ok(()) => true,
        Err(e) => {
            let text = e.to_string();
            warn_once(state, format!("send:{text}"), text);
            false
        }
    }
}

fn broadcast(state: &mut GameState, channel: Channel, bytes: &[u8]) -> bool {
    let Some(s) = state.net.session.as_mut() else {
        return false;
    };
    match s.broadcast(channel, bytes) {
        Ok(()) => true,
        Err(e) => {
            let text = e.to_string();
            warn_once(state, format!("send:{text}"), text);
            false
        }
    }
}

/// Makes a dynamic body kinematic while another peer is authority for it,
/// and gives it back its own physics when this peer is.
fn refresh_authority(state: &mut GameState, net_id: u64) {
    let Some(&e) = state.net.ids.get(&net_id) else {
        return;
    };
    let authority = state.net.is_authority(e);
    let Some(mut rb) = state.world.get_mut::<RigidBody>(e) else {
        return;
    };
    if authority {
        if let Some(original) = state.net.forced.remove(&e) {
            rb.body_type = original;
        }
    } else if matches!(
        rb.body_type,
        BodyType::Dynamic | BodyType::KinematicVelocity
    ) {
        state.net.forced.insert(e, rb.body_type);
        rb.body_type = BodyType::KinematicPosition;
    }
}

// ------------------------------------------------------------------- scripts

/// The type text messages are matched by (`int`, `[vec3]`, `Hit`).
pub(crate) fn type_key(ty: &Type) -> String {
    ty.to_string()
}

/// Encodes a script value for the network.
pub(crate) fn encode_value(value: &Value, ty: &Type) -> Result<Vec<u8>, String> {
    let saved = crate::save_values::to_save(value, ty)?;
    serde_json::to_vec(&saved).map_err(|e| e.to_string())
}

/// Decodes a value received for type `ty`.
fn decode_value(bytes: &[u8], ty: &Type) -> Option<Value> {
    let saved: ember_core::save::SaveValue = serde_json::from_slice(bytes).ok()?;
    let default = ty.default_value();
    crate::save_values::from_save(&saved, ty, &default).map(|(v, _)| v)
}

/// `net.send` and friends: `to` 0 means everyone else.
pub(crate) fn send_value(
    state: &mut GameState,
    to: PeerId,
    reliable: bool,
    value: &Value,
    ty: &Type,
) -> Result<bool, String> {
    if state.net.session.is_none() {
        return Ok(false);
    }
    let payload = encode_value(value, ty)?;
    let msg = Msg::User {
        type_key: type_key(ty),
        payload,
    }
    .encode();
    let channel = if reliable {
        Channel::Reliable
    } else {
        Channel::Unreliable
    };
    Ok(if to == 0 {
        broadcast(state, channel, &msg)
    } else {
        send(state, to, channel, &msg)
    })
}

/// `net.rpc` (`to` 0: every other peer) and `net.rpc_to`.
pub(crate) fn send_rpc(
    state: &mut GameState,
    to: PeerId,
    target: EntityId,
    function: &str,
    value: &Value,
    ty: &Type,
) -> Result<bool, String> {
    if function.is_empty() || function.len() > wire::MAX_NAME {
        return Err(format!("\"{function}\" is not a function name"));
    }
    if state.net.session.is_none() {
        return Ok(false);
    }
    let Some(&net_id) = state.net.net_of.get(&target) else {
        return Err(format!(
            "entity {target} ({}) is not networked: give it a Network Sync component, or spawn it with net.spawn",
            state.world.name(target)
        ));
    };
    let msg = Msg::Rpc {
        generation: state.net.generation,
        net_id,
        function: function.to_string(),
        type_key: type_key(ty),
        payload: encode_value(value, ty)?,
    }
    .encode();
    Ok(if to == 0 {
        broadcast(state, Channel::Reliable, &msg)
    } else {
        send(state, to, Channel::Reliable, &msg)
    })
}

/// `net.spawn`: hosting, a networked prefab instance every peer gets;
/// offline, a plain instance (so single-player code paths stay the same).
///
/// # Errors
/// A client, a prefab that does not load, a bad owner, too many entities.
pub fn spawn(
    state: &mut GameState,
    prefab: &str,
    position: Vec3,
    owner: i64,
) -> Result<EntityId, String> {
    if state.net.is_client() {
        return Err(
            "only the host spawns networked entities (send it a message asking for one)".into(),
        );
    }
    if state.net.session.is_none() {
        return state.instantiate_prefab(prefab, position);
    }
    let owner = PeerId::try_from(owner)
        .ok()
        .filter(|&o| o == HOST_ID || state.net.peers().contains(&o))
        .ok_or_else(|| format!("{owner} is not a player in the game (see net.peers())"))?;
    if state.net.ids.len() >= MAX_NETWORKED {
        return Err(format!("more than {MAX_NETWORKED} networked entities"));
    }
    let e = state.instantiate_prefab(prefab, position)?;
    if !state.world.has::<NetworkSync>(e) {
        let _ = state.world.insert(e, NetworkSync::default());
    }
    let net_id = SPAWN_BIT | state.net.next_spawn;
    state.net.next_spawn += 1;
    state.net.ids.insert(net_id, e);
    state.net.net_of.insert(e, net_id);
    state.net.owners.insert(net_id, owner);
    state.net.spawned.insert(
        net_id,
        Spawned {
            prefab: prefab.to_string(),
        },
    );
    refresh_authority(state, net_id);
    let rotation = state
        .world
        .get::<Transform>(e)
        .map_or(Quat::IDENTITY, |t| t.rotation);
    let msg = Msg::Spawn {
        generation: state.net.generation,
        net_id,
        prefab: prefab.to_string(),
        owner,
        position,
        rotation,
    };
    broadcast(state, Channel::Reliable, &msg.encode());
    Ok(e)
}

/// `e.network_owner = peer` (host only).
///
/// # Errors
/// Offline, a client, an entity that is not networked, an unknown peer.
pub fn set_owner(state: &mut GameState, e: EntityId, owner: i64) -> Result<(), String> {
    if state.net.session.is_none() {
        return Err("not in an online game (net.host or net.join first)".into());
    }
    if state.net.is_client() {
        return Err("only the host hands out ownership".into());
    }
    let Some(&net_id) = state.net.net_of.get(&e) else {
        return Err(format!(
            "entity {e} ({}) is not networked (give it a Network Sync component)",
            state.world.name(e)
        ));
    };
    let owner = PeerId::try_from(owner)
        .ok()
        .filter(|&o| o == HOST_ID || state.net.peers().contains(&o))
        .ok_or_else(|| format!("{owner} is not a player in the game (see net.peers())"))?;
    if state.net.owners.get(&net_id).copied().unwrap_or(HOST_ID) == owner {
        return Ok(());
    }
    state.net.owners.insert(net_id, owner);
    state.net.remote.remove(&net_id);
    refresh_authority(state, net_id);
    let msg = Msg::Owner {
        generation: state.net.generation,
        net_id,
        owner,
    };
    broadcast(state, Channel::Reliable, &msg.encode());
    Ok(())
}

/// `net.kick(peer, reason)`.
///
/// # Errors
/// Not hosting, or no such peer.
pub fn kick(state: &mut GameState, peer: i64, reason: &str) -> Result<(), String> {
    let peer = PeerId::try_from(peer).map_err(|_| format!("{peer} is not a peer id"))?;
    let Some(s) = state.net.session.as_mut() else {
        return Err("not in an online game".into());
    };
    s.kick(peer, reason).map_err(|e| e.to_string())
}

// --------------------------------------------------------------------- frame

/// The top of a frame: receives, applies remote state, and returns the
/// hooks and calls scripts get.
pub(crate) fn begin_frame(state: &mut GameState, real_dt: f64) -> NetCalls {
    let mut calls = NetCalls {
        hooks: std::mem::take(&mut state.net.queued),
        functions: Vec::new(),
    };
    let dt = if real_dt.is_finite() {
        real_dt.clamp(0.0, 1.0)
    } else {
        0.0
    };
    state.net.clock += dt;
    if state.net.transport == Transport::Steam || state.net.steam_join.is_some() {
        steam::update(state);
        calls.hooks.append(&mut state.net.queued);
    }
    let Some(session) = state.net.session.as_mut() else {
        return calls;
    };
    let events = session.update(Duration::from_secs_f64(dt));
    // Messages held back while the host's scene loaded go first.
    if let Some((_, since)) = state.net.awaiting_scene
        && state.net.clock - since > SCENE_WAIT
    {
        warn_once(
            state,
            "scene-wait",
            "the host's scene did not load; continuing in the current one",
        );
        state.net.awaiting_scene = None;
    }
    if state.net.awaiting_scene.is_none() {
        while let Some((from, data)) = state.net.deferred.pop_front() {
            handle_message(state, from, &data, &mut calls);
            if state.net.awaiting_scene.is_some() {
                break;
            }
        }
    }
    for ev in events {
        match ev {
            NetEvent::Connected { id } => {
                state.log.info("net", format!("connected as player {id}"));
                calls.hooks.push((Hook::NetConnected, Vec::new()));
            }
            NetEvent::PeerJoined(p) => {
                state.log.info("net", format!("player {p} joined"));
                if state.net.is_host() {
                    send_world_to(state, p);
                }
                calls
                    .hooks
                    .push((Hook::PeerJoined, vec![Value::Int(i64::from(p))]));
            }
            NetEvent::PeerLeft { peer, reason } => {
                state
                    .log
                    .info("net", format!("player {peer} left ({reason})"));
                if state.net.is_host() {
                    release_owned(state, peer);
                }
                state.net.offsets.remove(&peer);
                calls
                    .hooks
                    .push((Hook::PeerLeft, vec![Value::Int(i64::from(peer))]));
            }
            NetEvent::Message { from, data, .. } => {
                if state.net.awaiting_scene.is_some() {
                    if state.net.deferred.len() < MAX_DEFERRED {
                        state.net.deferred.push_back((from, data));
                    }
                } else {
                    handle_message(state, from, &data, &mut calls);
                }
            }
            NetEvent::Closed { reason } => {
                state.log.warn("net", format!("disconnected: {reason}"));
                state.net.error = reason.clone();
                end_session(state);
                calls
                    .hooks
                    .push((Hook::NetDisconnected, vec![Value::str(&reason)]));
                return calls;
            }
            NetEvent::Warning(w) => {
                state.log.warn("net", w);
            }
        }
    }
    apply_remote(state);
    calls
}

/// A host gives a joining client the world: the scene, what was destroyed
/// in it, the spawns and who owns what.
fn send_world_to(state: &mut GameState, peer: PeerId) {
    let generation = state.net.generation;
    let mut msgs = vec![Msg::Scene {
        path: state.scene_path().to_string(),
        generation,
    }];
    for (&e, &net_id) in &state.net.scene_index {
        if !state.is_alive(e) {
            msgs.push(Msg::Despawn { generation, net_id });
        }
    }
    for (&net_id, s) in &state.net.spawned {
        let Some(&e) = state.net.ids.get(&net_id) else {
            continue;
        };
        let t = state
            .world
            .get::<Transform>(e)
            .map(|t| *t)
            .unwrap_or_default();
        msgs.push(Msg::Spawn {
            generation,
            net_id,
            prefab: s.prefab.clone(),
            owner: state.net.owners.get(&net_id).copied().unwrap_or(HOST_ID),
            position: t.translation,
            rotation: t.rotation,
        });
    }
    for (&net_id, &owner) in &state.net.owners {
        if owner != HOST_ID && net_id & SCENE_BIT != 0 {
            msgs.push(Msg::Owner {
                generation,
                net_id,
                owner,
            });
        }
    }
    for m in msgs {
        send(state, peer, Channel::Reliable, &m.encode());
    }
}

/// A client left: its spawns go (unless their Network Sync keeps them) and
/// the host takes over what it owned.
fn release_owned(state: &mut GameState, peer: PeerId) {
    let owned: Vec<u64> = state
        .net
        .owners
        .iter()
        .filter(|(_, o)| **o == peer)
        .map(|(n, _)| *n)
        .collect();
    for net_id in owned {
        let e = state.net.ids.get(&net_id).copied();
        let despawn = state.net.spawned.contains_key(&net_id)
            && e.is_some_and(|e| {
                state
                    .world
                    .get::<NetworkSync>(e)
                    .is_none_or(|n| n.despawn_with_owner)
            });
        if despawn {
            if let Some(e) = e {
                state.destroy(e);
            }
            // The despawn reaches the clients at the end of the frame.
        } else {
            state.net.owners.insert(net_id, HOST_ID);
            state.net.remote.remove(&net_id);
            refresh_authority(state, net_id);
            let msg = Msg::Owner {
                generation: state.net.generation,
                net_id,
                owner: HOST_ID,
            };
            broadcast(state, Channel::Reliable, &msg.encode());
        }
    }
}

fn handle_message(state: &mut GameState, from: PeerId, data: &[u8], calls: &mut NetCalls) {
    let msg = match Msg::decode(data, state.net.max_value()) {
        Ok(m) => m,
        Err(e) => {
            warn_once(
                state,
                format!("bad:{from}"),
                format!("ignored a malformed message from player {from}: {e}"),
            );
            return;
        }
    };
    let hosting = state.net.is_host();
    let from_host = from == HOST_ID;
    let generation = state.net.generation;
    match msg {
        Msg::Scene {
            path,
            generation: g,
        } if from_host && !hosting => {
            let same = ember_core::assets::normalize_path(&path).ok().as_deref()
                == Some(state.scene_path());
            if state.net.fresh && same {
                state.net.generation = g;
            } else if path.is_empty() {
                warn_once(
                    state,
                    "scene-none",
                    "the host runs a scene built in memory; staying in this one",
                );
                state.net.generation = g;
            } else {
                state.requested_scene = Some(path);
                state.net.awaiting_scene = Some((g, state.net.clock));
            }
            state.net.fresh = false;
        }
        Msg::Spawn {
            generation: g,
            net_id,
            prefab,
            owner,
            position,
            rotation,
        } if from_host && !hosting && g == generation => {
            if state.net.ids.contains_key(&net_id) || net_id & SPAWN_BIT == 0 {
                return;
            }
            if !position.is_finite() || position.abs().max_element() > MAX_COORD {
                return;
            }
            match state.instantiate_prefab(&prefab, position) {
                Ok(e) => {
                    if rotation.is_finite()
                        && rotation.length() > 0.1
                        && let Some(mut t) = state.world.get_mut::<Transform>(e)
                    {
                        t.rotation = rotation.normalize();
                    }
                    if !state.world.has::<NetworkSync>(e) {
                        let _ = state.world.insert(e, NetworkSync::default());
                    }
                    state.net.ids.insert(net_id, e);
                    state.net.net_of.insert(e, net_id);
                    state.net.owners.insert(net_id, owner);
                    state.net.spawned.insert(net_id, Spawned { prefab });
                    refresh_authority(state, net_id);
                }
                Err(e) => warn_once(
                    state,
                    format!("spawn:{prefab}"),
                    format!("could not spawn \"{prefab}\" for the host: {e}"),
                ),
            }
        }
        Msg::Despawn {
            generation: g,
            net_id,
        } if from_host && !hosting && g == generation => {
            if let Some(e) = state.net.ids.remove(&net_id) {
                state.net.net_of.remove(&e);
                state.net.remote.remove(&net_id);
                state.net.spawned.remove(&net_id);
                state.net.forced.remove(&e);
                state.destroy(e);
            }
        }
        Msg::Owner {
            generation: g,
            net_id,
            owner,
        } if from_host && !hosting && g == generation => {
            state.net.owners.insert(net_id, owner);
            state.net.remote.remove(&net_id);
            refresh_authority(state, net_id);
        }
        Msg::State {
            generation: g,
            time,
            entries,
        } if g == generation && (from_host || hosting) && time.is_finite() => {
            receive_state(state, from, time, entries);
        }
        Msg::User { type_key, payload } => {
            deliver_user(state, from, &type_key, &payload, calls);
        }
        Msg::Rpc {
            generation: g,
            net_id,
            function,
            type_key,
            payload,
        } if g == generation => {
            deliver_rpc(state, from, net_id, &function, &type_key, &payload, calls);
        }
        _ => {}
    }
}

fn valid_transform(p: Vec3, r: Quat, s: Vec3) -> Option<(Vec3, Quat, Vec3)> {
    let finite = p.is_finite() && r.is_finite() && s.is_finite();
    if !finite || p.abs().max_element() > MAX_COORD || s.abs().max_element() > 1.0e4 {
        return None;
    }
    if r.length_squared() < 0.01 {
        return None;
    }
    Some((p, r.normalize(), s))
}

fn receive_state(state: &mut GameState, from: PeerId, time: f64, entries: Vec<Entry>) {
    let me = state.net.id();
    // Clock offset: the smallest seen (the fastest packet) drifting slowly.
    let seen = state.net.clock - time;
    let offset = state.net.offsets.entry(from).or_insert(seen);
    if seen < *offset {
        *offset = seen;
    } else {
        *offset += (seen - *offset) * 0.02;
    }
    for entry in entries {
        let Some(&e) = state.net.ids.get(&entry.net_id) else {
            continue;
        };
        let owner = state
            .net
            .owners
            .get(&entry.net_id)
            .copied()
            .unwrap_or(HOST_ID);
        if owner == me {
            continue;
        }
        // A client may only speak for what it owns; the host for the rest.
        let sender_ok = if state.net.is_host() {
            owner == from
        } else {
            from == HOST_ID
        };
        if !sender_ok {
            warn_once(
                state,
                format!("owner:{from}:{}", entry.net_id),
                format!(
                    "player {from} sent the state of \"{}\", which it does not own; ignored",
                    state.world.name(e)
                ),
            );
            continue;
        }
        let transform = entry
            .transform
            .and_then(|(p, r, s)| valid_transform(p, r, s));
        let velocity = entry
            .velocity
            .filter(|(l, a)| l.is_finite() && a.is_finite())
            .map(|(l, a)| (l.clamp_length_max(1.0e4), a.clamp_length_max(1.0e4)));
        let track = state.net.remote.entry(entry.net_id).or_default();
        track.sender = from;
        if track.samples.back().is_some_and(|s| s.t >= time) {
            // Older than what we have (reordered): its fields are stale too.
            continue;
        }
        track.samples.push_back(Sample {
            t: time,
            transform,
            velocity,
        });
        while track.samples.len() > MAX_SAMPLES {
            track.samples.pop_front();
        }
        if !entry.fields.is_empty() {
            apply_fields(state, e, from, &entry.fields);
        }
    }
}

/// The type of script variable `name` of `e` and its value.
fn script_field(state: &GameState, e: EntityId, name: &str) -> Option<(Value, Type)> {
    state.instances.get(&e)?.iter().find_map(|slot| {
        let inst = slot.instance.as_ref()?;
        let g = inst.module().globals().iter().find(|g| g.name == name)?;
        Some((inst.get_global(name)?.clone(), g.ty.clone()))
    })
}

fn apply_fields(state: &mut GameState, e: EntityId, from: PeerId, fields: &[(String, Vec<u8>)]) {
    let allowed: Vec<String> = state
        .world
        .get::<NetworkSync>(e)
        .map(|n| n.fields.clone())
        .unwrap_or_default();
    for (name, bytes) in fields {
        if !allowed.iter().any(|a| a == name) {
            warn_once(
                state,
                format!("field:{from}:{name}"),
                format!(
                    "player {from} sent script variable `{name}` of \"{}\", which its Network Sync does not list; ignored",
                    state.world.name(e)
                ),
            );
            continue;
        }
        let Some((_, ty)) = script_field(state, e, name) else {
            continue;
        };
        match decode_value(bytes, &ty) {
            Some(v) => {
                let _ = state.set_script_global(e, name, v);
            }
            None => warn_once(
                state,
                format!("fieldtype:{from}:{name}"),
                format!("player {from} sent `{name}` with a value that is not a `{ty}`; ignored"),
            ),
        }
    }
}

fn deliver_user(
    state: &mut GameState,
    from: PeerId,
    key: &str,
    payload: &[u8],
    calls: &mut NetCalls,
) {
    let mut decoded: Option<Option<Value>> = None;
    let mut found = false;
    let targets: Vec<EntityId> = state.instances.keys().copied().collect();
    for id in targets {
        if !state.is_alive(id) || !state.world.is_active(id) {
            continue;
        }
        let Some(slots) = state.instances.get(&id) else {
            continue;
        };
        let mut matches = Vec::new();
        for slot in slots {
            let Some(inst) = slot.instance.as_ref() else {
                continue;
            };
            let Some(params) = inst.module().function_params(MESSAGE_FUNCTION) else {
                continue;
            };
            if let [Type::Int, ty] = params
                && type_key(ty) == key
            {
                matches.push((slot.serial, ty.clone()));
            }
        }
        for (serial, ty) in matches {
            found = true;
            let value = decoded
                .get_or_insert_with(|| decode_value(payload, &ty))
                .clone();
            let Some(value) = value else {
                warn_once(
                    state,
                    format!("value:{from}:{key}"),
                    format!("player {from} sent a `{key}` that does not decode; ignored"),
                );
                return;
            };
            calls.functions.push((
                id,
                serial,
                MESSAGE_FUNCTION.to_string(),
                vec![Value::Int(i64::from(from)), value],
            ));
        }
    }
    if !found {
        warn_once(
            state,
            format!("unhandled:{key}"),
            format!(
                "a network message of type `{key}` arrived, but no script has `fn {MESSAGE_FUNCTION}(from: int, msg: {key})`"
            ),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver_rpc(
    state: &mut GameState,
    from: PeerId,
    net_id: u64,
    function: &str,
    key: &str,
    payload: &[u8],
    calls: &mut NetCalls,
) {
    let Some(&e) = state.net.ids.get(&net_id) else {
        return;
    };
    if !state.is_alive(e) || !state.world.is_active(e) {
        return;
    }
    let target = state.instances.get(&e).and_then(|slots| {
        slots.iter().find_map(|slot| {
            let module = slot.instance.as_ref()?.module();
            if !module.is_public_function(function) {
                return None;
            }
            let params = module.function_params(function)?;
            match params {
                [ty] if type_key(ty) == key => Some((slot.serial, ty.clone(), false)),
                [ty, Type::Int] if type_key(ty) == key => Some((slot.serial, ty.clone(), true)),
                _ => None,
            }
        })
    });
    let Some((serial, ty, with_sender)) = target else {
        warn_once(
            state,
            format!("rpc:{function}:{key}"),
            format!(
                "player {from} called `{function}` on \"{}\", but its script has no `pub fn {function}(value: {key})` (or `(value: {key}, from: int)`)",
                state.world.name(e)
            ),
        );
        return;
    };
    let Some(value) = decode_value(payload, &ty) else {
        return;
    };
    let mut args = vec![value];
    if with_sender {
        args.push(Value::Int(i64::from(from)));
    }
    calls
        .functions
        .push((e, serial, function.to_string(), args));
}

/// Shows remote entities: interpolated a little in the past, or the newest
/// state when interpolation is off.
fn apply_remote(state: &mut GameState) {
    let clock = state.net.clock;
    let ids: Vec<(u64, EntityId)> = state
        .net
        .remote
        .keys()
        .filter_map(|n| state.net.ids.get(n).map(|e| (*n, *e)))
        .collect();
    for (net_id, e) in ids {
        if state.net.is_authority(e) || !state.world.contains(e) {
            continue;
        }
        let (interpolate, rate, sync_transform) = match state.world.get::<NetworkSync>(e) {
            Some(n) => (n.interpolate, f64::from(n.rate()), n.transform),
            None => continue,
        };
        if !sync_transform {
            continue;
        }
        let Some(track) = state.net.remote.get(&net_id) else {
            continue;
        };
        let offset = state.net.offsets.get(&track.sender).copied().unwrap_or(0.0);
        let pose = if interpolate {
            let render = clock - offset - (2.0 / rate + 0.03);
            sample_at(&track.samples, render)
        } else {
            track.samples.back().and_then(|s| s.transform)
        };
        let Some((p, r, s)) = pose else {
            continue;
        };
        if let Some(mut t) = state.world.get_mut::<Transform>(e) {
            t.translation = p;
            t.rotation = r;
            t.scale = s;
        }
    }
}

/// The pose at sender time `t`: between the samples around it, briefly
/// extrapolated past the newest with its velocity, else the nearest.
fn sample_at(samples: &VecDeque<Sample>, t: f64) -> Option<(Vec3, Quat, Vec3)> {
    let with: Vec<&Sample> = samples.iter().filter(|s| s.transform.is_some()).collect();
    let first = *with.first()?;
    let last = *with.last()?;
    let pose = |s: &Sample| s.transform;
    if t <= first.t {
        return pose(first);
    }
    if t >= last.t {
        let (p, r, sc) = pose(last)?;
        let ahead = (t - last.t).min(MAX_EXTRAPOLATION) as f32;
        return Some(match last.velocity {
            Some((lin, _)) => (p + lin * ahead, r, sc),
            None => (p, r, sc),
        });
    }
    let i = with.windows(2).position(|w| w[0].t <= t && t <= w[1].t)?;
    let (a, b) = (with[i], with[i + 1]);
    let (pa, ra, sa) = pose(a)?;
    let (pb, rb, sb) = pose(b)?;
    let span = b.t - a.t;
    let k = if span > 1e-9 {
        ((t - a.t) / span) as f32
    } else {
        1.0
    };
    Some((pa.lerp(pb, k), ra.slerp(rb, k), sa.lerp(sb, k)))
}

/// The end of a frame: despawns, this peer's authoritative state, and the
/// flush of everything scripts sent.
pub(crate) fn end_frame(state: &mut GameState) {
    if state.net.session.is_none() {
        return;
    }
    let hosting = state.net.is_host();
    let me = state.net.id();
    // Networked entities that are gone.
    let gone: Vec<(u64, EntityId)> = state
        .net
        .ids
        .iter()
        .filter(|(_, e)| !state.is_alive(**e))
        .map(|(n, e)| (*n, *e))
        .collect();
    for (net_id, e) in gone {
        state.net.ids.remove(&net_id);
        state.net.net_of.remove(&e);
        state.net.remote.remove(&net_id);
        state.net.forced.remove(&e);
        state.net.last_sent.remove(&net_id);
        let spawned = state.net.spawned.remove(&net_id).is_some();
        if hosting && (spawned || net_id & SCENE_BIT != 0) {
            let msg = Msg::Despawn {
                generation: state.net.generation,
                net_id,
            };
            broadcast(state, Channel::Reliable, &msg.encode());
        }
    }
    if me != 0 && state.net.awaiting_scene.is_none() {
        send_state(state, hosting, me);
    }
    if let Some(s) = state.net.session.as_mut() {
        // Sends what this frame queued now instead of a frame later.
        s.flush();
    }
}

/// Builds and sends the state this peer is authority for (hosting, also
/// the newest state of what clients own, for the other clients).
fn send_state(state: &mut GameState, hosting: bool, me: PeerId) {
    let clock = state.net.clock;
    let mut own: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut relayed: Vec<(u64, PeerId, Vec<u8>)> = Vec::new();
    let ids: Vec<(u64, EntityId)> = state.net.ids.iter().map(|(n, e)| (*n, *e)).collect();
    for (net_id, e) in ids {
        if !state.world.is_active(e) {
            continue;
        }
        let Some(sync) = state.world.get::<NetworkSync>(e).map(|n| (*n).clone()) else {
            continue;
        };
        let owner = state.net.owners.get(&net_id).copied().unwrap_or(HOST_ID);
        let due = state
            .net
            .last_sent
            .get(&net_id)
            .is_none_or(|&t| clock - t >= 1.0 / f64::from(sync.rate()) - 1e-4);
        if !due {
            continue;
        }
        if owner == me {
            let entry = authority_entry(state, net_id, e, &sync);
            state.net.last_sent.insert(net_id, clock);
            own.push((net_id, wire::encode_entry(&entry)));
        } else if hosting {
            // The newest state the owner sent, passed on unchanged.
            let Some(track) = state.net.remote.get(&net_id) else {
                continue;
            };
            let Some(last) = track.samples.back() else {
                continue;
            };
            let mut entry = Entry {
                net_id,
                transform: last.transform,
                velocity: last.velocity,
                fields: Vec::new(),
            };
            entry.fields = field_values(state, e, &sync);
            state.net.last_sent.insert(net_id, clock);
            relayed.push((net_id, owner, wire::encode_entry(&entry)));
        }
    }
    if own.is_empty() && relayed.is_empty() {
        return;
    }
    let generation = state.net.generation;
    if !hosting {
        let refs: Vec<&[u8]> = own.iter().map(|(_, b)| b.as_slice()).collect();
        for m in wire::pack_state(generation, clock, &refs) {
            send(state, HOST_ID, Channel::Unreliable, &m);
        }
        return;
    }
    // Relayed entries are the owners' newest states, stamped with the
    // host's clock as they leave (receivers time everything by its sender).
    for peer in state.net.peers() {
        let refs: Vec<&[u8]> = own
            .iter()
            .map(|(_, b)| b.as_slice())
            .chain(
                relayed
                    .iter()
                    .filter(|(_, owner, _)| *owner != peer)
                    .map(|(_, _, b)| b.as_slice()),
            )
            .collect();
        for m in wire::pack_state(generation, clock, &refs) {
            send(state, peer, Channel::Unreliable, &m);
        }
    }
}

fn field_values(state: &mut GameState, e: EntityId, sync: &NetworkSync) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for name in sync
        .fields
        .iter()
        .take(ember_core::network::MAX_SYNCED_FIELDS)
    {
        match script_field(state, e, name) {
            Some((v, ty)) => match encode_value(&v, &ty) {
                Ok(bytes) => out.push((name.clone(), bytes)),
                Err(err) => warn_once(
                    state,
                    format!("enc:{e}:{name}"),
                    format!(
                        "Network Sync of \"{}\": `{name}` cannot be sent: {err}",
                        state.world.name(e)
                    ),
                ),
            },
            None => {
                if state.instances.contains_key(&e) {
                    warn_once(
                        state,
                        format!("nofield:{e}:{name}"),
                        format!(
                            "Network Sync of \"{}\" lists `{name}`, but its scripts have no such variable",
                            state.world.name(e)
                        ),
                    );
                }
            }
        }
    }
    out
}

fn authority_entry(state: &mut GameState, net_id: u64, e: EntityId, sync: &NetworkSync) -> Entry {
    let transform = sync.transform.then(|| {
        let t = state
            .world
            .get::<Transform>(e)
            .map(|t| *t)
            .unwrap_or_default();
        (t.translation, t.rotation, t.scale)
    });
    let velocity = sync.velocity.then(|| {
        (
            state.physics.linear_velocity(e).unwrap_or(Vec3::ZERO),
            state.physics.angular_velocity(e).unwrap_or(Vec3::ZERO),
        )
    });
    Entry {
        net_id,
        transform,
        velocity,
        fields: field_values(state, e, sync),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn command_line_hosts_or_joins() {
        assert_eq!(launch_from_args(&args(&["player"])), Ok(None));
        assert_eq!(
            launch_from_args(&args(&["player", "--host"])),
            Ok(Some(NetLaunch::Host(DEFAULT_PORT)))
        );
        assert_eq!(
            launch_from_args(&args(&["player", "--host", "0", "--project", "x"])),
            Ok(Some(NetLaunch::Host(0)))
        );
        assert_eq!(
            launch_from_args(&args(&["player", "--host", "--project", "x"])),
            Ok(Some(NetLaunch::Host(DEFAULT_PORT)))
        );
        assert_eq!(
            launch_from_args(&args(&["--join", "127.0.0.1:4000"])),
            Ok(Some(NetLaunch::Join("127.0.0.1:4000".into())))
        );
        assert!(launch_from_args(&args(&["--host", "70000"])).is_err());
        assert!(launch_from_args(&args(&["--host", "x"])).is_err());
        assert!(launch_from_args(&args(&["--join"])).is_err());
        assert!(launch_from_args(&args(&["--join", "--host"])).is_err());
        assert!(launch_from_args(&args(&["--host", "1", "--join", "a:1"])).is_err());
    }

    fn s(t: f64, x: f32) -> Sample {
        Sample {
            t,
            transform: Some((Vec3::new(x, 0.0, 0.0), Quat::IDENTITY, Vec3::ONE)),
            velocity: Some((Vec3::X, Vec3::ZERO)),
        }
    }

    #[test]
    fn interpolates_between_samples_and_extrapolates_briefly() {
        let samples: VecDeque<Sample> = [s(1.0, 0.0), s(2.0, 10.0)].into();
        let x = |t| sample_at(&samples, t).unwrap().0.x;
        assert_eq!(x(0.5), 0.0, "before the first: the first");
        assert!((x(1.5) - 5.0).abs() < 1e-4, "halfway");
        assert!(
            (x(2.1) - 10.1).abs() < 1e-4,
            "a little ahead with the velocity"
        );
        assert!((x(9.0) - 10.25).abs() < 1e-4, "but not far");
        assert!(sample_at(&VecDeque::new(), 1.0).is_none());
    }

    #[test]
    fn hostile_transforms_are_refused() {
        assert!(valid_transform(Vec3::NAN, Quat::IDENTITY, Vec3::ONE).is_none());
        assert!(valid_transform(Vec3::splat(1e9), Quat::IDENTITY, Vec3::ONE).is_none());
        assert!(
            valid_transform(Vec3::ZERO, Quat::from_xyzw(0.0, 0.0, 0.0, 0.0), Vec3::ONE).is_none()
        );
        assert!(valid_transform(Vec3::ZERO, Quat::IDENTITY, Vec3::splat(1e6)).is_none());
        let (_, r, _) =
            valid_transform(Vec3::ZERO, Quat::from_xyzw(0.0, 0.0, 0.0, 2.0), Vec3::ONE).unwrap();
        assert!((r.length() - 1.0).abs() < 1e-5, "normalized");
    }

    #[test]
    fn values_round_trip_through_the_network_encoding() {
        let v = Value::Vec3(Vec3::new(1.0, 2.0, 3.0));
        let bytes = encode_value(&v, &Type::Vec3).unwrap();
        assert_eq!(decode_value(&bytes, &Type::Vec3), Some(v));
        assert_eq!(decode_value(&bytes, &Type::Int), None, "the wrong type");
        assert_eq!(decode_value(b"not json", &Type::Int), None);
        // Deep nesting stops at the parser's limit instead of the stack's.
        let deep = "[".repeat(100_000);
        assert_eq!(decode_value(deep.as_bytes(), &Type::Int), None);
    }
}
