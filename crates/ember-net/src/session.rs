//! Host and client sessions: peers, channels, relays, time-outs and limits.
//!
//! Godot's high-level multiplayer and Unity's Netcode work the same way:
//! one player hosts (is the server *and* plays), the others join, every
//! participant has a peer id (the host is [`HOST_ID`], clients get 2, 3,
//! ... in joining order, never reused in a session), and anyone can send a
//! message to one peer or to everyone. Clients only ever talk to the host;
//! a message from one client to another is relayed by the host, which
//! stamps the true sender on it, so a client cannot pretend to be someone
//! else.
//!
//! The host trusts nothing a client sends: messages over
//! [`NetConfig::max_message_bytes`] and clients that break the protocol are
//! removed, and per-client token buckets
//! ([`NetConfig::messages_per_second`], [`NetConfig::bytes_per_second`])
//! drop what a client sends beyond its share, removing clients that keep
//! flooding.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::BuildHasher;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use renet::{ChannelConfig, ConnectionConfig, RenetClient, RenetServer, SendType};

use crate::codec::{Reader, Writer};
use crate::conditioner::{ConditionedLink, LinkConditions};
use crate::limits::RateLimiter;
use crate::link::{Link, LinkAddr, UdpLink};
use crate::protocol::{self, MAX_PACKET, Packet};

/// A participant of a session.
pub type PeerId = u32;

/// The host's peer id.
pub const HOST_ID: PeerId = 1;

/// "Every peer" in relayed message envelopes.
const EVERYONE: PeerId = 0;

const CH_UNRELIABLE: u8 = 0;
const CH_RELIABLE: u8 = 1;

/// Envelope tags of channel messages.
const APP: u8 = 0;
const PEER_JOINED: u8 = 1;
const PEER_LEFT: u8 = 2;
const PEER_LIST: u8 = 3;

/// How a message travels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    /// Arrives exactly once, in the order sent (resent until acknowledged).
    Reliable,
    /// May be lost; newer state replaces it anyway (positions, aim).
    Unreliable,
}

impl Channel {
    fn id(self) -> u8 {
        match self {
            Channel::Reliable => CH_RELIABLE,
            Channel::Unreliable => CH_UNRELIABLE,
        }
    }
}

/// Session settings. Host and clients must agree on
/// [`NetConfig::game_id`] and [`NetConfig::game_version`].
#[derive(Debug, Clone)]
pub struct NetConfig {
    /// Identifies the game (see [`crate::stable_hash`]); a host refuses
    /// clients of other games.
    pub game_id: u64,
    /// The game's version text; a host refuses clients of other versions.
    pub game_version: String,
    /// Most participants, the host included (2..=64).
    pub max_peers: usize,
    /// Silence after which a peer counts as gone.
    pub timeout: Duration,
    /// How long a client tries to reach the host.
    pub connect_timeout: Duration,
    /// Silence after which an idle connection sends a keep-alive.
    pub keepalive: Duration,
    /// Largest message a peer may send (bytes).
    pub max_message_bytes: usize,
    /// Messages per second a client may send to the host (bursts of twice
    /// that are allowed).
    pub messages_per_second: f64,
    /// Bytes per second a client may send to the host.
    pub bytes_per_second: f64,
    /// Does the host relay messages between clients?
    pub allow_relay: bool,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            game_id: 0,
            game_version: String::new(),
            max_peers: 8,
            timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(8),
            keepalive: Duration::from_millis(250),
            max_message_bytes: 64 * 1024,
            messages_per_second: 600.0,
            bytes_per_second: 512.0 * 1024.0,
            allow_relay: true,
        }
    }
}

/// Most participants a session can have.
pub const MAX_PEERS: usize = 64;

/// What happened in a session since the last update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetEvent {
    /// A client's join was accepted; `id` is its peer id.
    Connected {
        /// This client's peer id.
        id: PeerId,
    },
    /// A peer joined (for a client: also the host and everyone already
    /// there, right after [`NetEvent::Connected`]).
    PeerJoined(PeerId),
    /// A peer left, timed out or was removed.
    PeerLeft {
        /// Who.
        peer: PeerId,
        /// Why, for the player.
        reason: String,
    },
    /// A message arrived.
    Message {
        /// The sender.
        from: PeerId,
        /// How it travelled.
        channel: Channel,
        /// Its bytes.
        data: Vec<u8>,
    },
    /// The session ended: the join failed or was refused, the host left or
    /// went silent, or this client was removed.
    Closed {
        /// Why, for the player.
        reason: String,
    },
    /// Something the developer should know (a client was throttled).
    Warning(String),
}

/// Where a session is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    /// Hosting: others can join.
    Hosting,
    /// A client waiting for the host's answer.
    Connecting,
    /// A client in the game.
    Connected,
    /// Over (why).
    Closed(String),
}

/// A session error.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    /// The address cannot be used.
    #[error("{0}")]
    Address(String),
    /// The socket could not be opened.
    #[error("could not open the network port: {0}")]
    Io(#[from] std::io::Error),
    /// A message over the size limit.
    #[error("a message of {size} bytes is larger than the limit of {max} bytes")]
    TooLarge {
        /// Its size.
        size: usize,
        /// The limit.
        max: usize,
    },
    /// No such peer in the session.
    #[error("peer {0} is not in the game")]
    NoPeer(PeerId),
    /// Not connected (yet, or any more).
    #[error("not connected to a game")]
    NotConnected,
    /// The reliable channel to the peer holds too much unacknowledged data.
    #[error("too much is waiting to be sent to peer {0}; the message was not sent")]
    Busy(PeerId),
    /// Only the host can do this.
    #[error("only the host can do that")]
    NotHost,
}

/// Traffic counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NetStats {
    /// Packets sent.
    pub packets_sent: u64,
    /// Packets received (ours, well-formed).
    pub packets_received: u64,
    /// Bytes sent.
    pub bytes_sent: u64,
    /// Bytes received.
    pub bytes_received: u64,
    /// Malformed packets ignored.
    pub malformed: u64,
    /// Client messages dropped by the size and rate limits.
    pub limited: u64,
}

#[derive(Debug)]
struct Remote {
    addr: LinkAddr,
    token: u64,
    nonce: u64,
    heard: Duration,
    sent: Duration,
    messages: RateLimiter,
    bytes: RateLimiter,
    /// Messages dropped by the limits in the current window.
    dropped: u32,
    window: Duration,
    warned: bool,
}

#[derive(Debug)]
struct Host {
    server: RenetServer,
    peers: BTreeMap<PeerId, Remote>,
    by_addr: HashMap<LinkAddr, PeerId>,
    next_id: PeerId,
    secret: RandomState,
}

#[derive(Debug)]
struct Client {
    server: LinkAddr,
    conn: RenetClient,
    nonce: u64,
    cookie: u64,
    token: Option<u64>,
    id: Option<PeerId>,
    started: Duration,
    hello_at: Option<Duration>,
    heard: Duration,
    sent: Duration,
    others: BTreeSet<PeerId>,
}

#[derive(Debug)]
enum Role {
    Host(Box<Host>),
    Client(Box<Client>),
    Closed(String),
}

/// A host or client session (see the module docs).
#[derive(Debug)]
pub struct NetSession {
    config: NetConfig,
    link: Box<dyn Link>,
    now: Duration,
    role: Role,
    /// Events produced between updates (messages a peer sent itself).
    pending: Vec<NetEvent>,
    stats: NetStats,
    buf: Vec<u8>,
}

fn random_u64() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    // A randomly keyed SipHash of a counter and the time.
    RandomState::new().hash_one((n, t)).max(1)
}

fn connection_config() -> ConnectionConfig {
    let channels = vec![
        ChannelConfig {
            channel_id: CH_UNRELIABLE,
            max_memory_usage_bytes: 4 * 1024 * 1024,
            send_type: SendType::Unreliable,
        },
        ChannelConfig {
            channel_id: CH_RELIABLE,
            max_memory_usage_bytes: 8 * 1024 * 1024,
            send_type: SendType::ReliableOrdered {
                resend_time: Duration::from_millis(150),
            },
        },
    ];
    ConnectionConfig {
        available_bytes_per_tick: 120_000,
        server_channels_config: channels.clone(),
        client_channels_config: channels,
    }
}

fn envelope(tag: u8, peer: PeerId, data: &[u8]) -> Vec<u8> {
    let mut w = Writer::with_capacity(data.len() + 5);
    w.u8(tag).u32(peer).raw(data);
    w.into_bytes()
}

fn sanitize(mut config: NetConfig) -> NetConfig {
    config.max_peers = config.max_peers.clamp(2, MAX_PEERS);
    config.max_message_bytes = config.max_message_bytes.clamp(64, 1024 * 1024);
    if !config.messages_per_second.is_finite() || config.messages_per_second < 1.0 {
        config.messages_per_second = NetConfig::default().messages_per_second;
    }
    if !config.bytes_per_second.is_finite() || config.bytes_per_second < 1024.0 {
        config.bytes_per_second = NetConfig::default().bytes_per_second;
    }
    config.timeout = config
        .timeout
        .clamp(Duration::from_millis(500), Duration::from_secs(600));
    config.connect_timeout = config
        .connect_timeout
        .clamp(Duration::from_millis(500), Duration::from_secs(600));
    config.keepalive = config
        .keepalive
        .clamp(Duration::from_millis(10), config.timeout / 2);
    config
}

/// Boxes `link`, wrapped in a conditioner when `conditions` do anything.
fn conditioned<L: Link + 'static>(link: L, conditions: Option<LinkConditions>) -> Box<dyn Link> {
    match conditions {
        Some(c) if c.is_active() => Box::new(ConditionedLink::new(link, c)),
        _ => Box::new(link),
    }
}

impl NetSession {
    /// Hosts a game on `link`.
    pub fn host(link: Box<dyn Link>, config: NetConfig) -> Self {
        Self {
            config: sanitize(config),
            link,
            now: Duration::ZERO,
            role: Role::Host(Box::new(Host {
                server: RenetServer::new(connection_config()),
                peers: BTreeMap::new(),
                by_addr: HashMap::new(),
                next_id: HOST_ID + 1,
                secret: RandomState::new(),
            })),
            pending: Vec::new(),
            stats: NetStats::default(),
            buf: vec![0; 2048],
        }
    }

    /// Joins the game hosted at `server` over `link`.
    pub fn join(link: Box<dyn Link>, server: LinkAddr, config: NetConfig) -> Self {
        let mut conn = RenetClient::new(connection_config());
        conn.set_connecting();
        Self {
            config: sanitize(config),
            link,
            now: Duration::ZERO,
            role: Role::Client(Box::new(Client {
                server,
                conn,
                nonce: random_u64(),
                cookie: 0,
                token: None,
                id: None,
                started: Duration::ZERO,
                hello_at: None,
                heard: Duration::ZERO,
                sent: Duration::ZERO,
                others: BTreeSet::new(),
            })),
            pending: Vec::new(),
            stats: NetStats::default(),
            buf: vec![0; 2048],
        }
    }

    /// Hosts over UDP on `port` of every IPv4 interface (0 picks a free
    /// port; see [`NetSession::local_addr`]).
    ///
    /// # Errors
    /// The port is taken.
    pub fn host_udp(
        port: u16,
        config: NetConfig,
        conditions: Option<LinkConditions>,
    ) -> Result<Self, NetError> {
        let link = UdpLink::bind(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port))?;
        Ok(Self::host(conditioned(link, conditions), config))
    }

    /// Joins over UDP: `address` is `host:port` (see [`crate::resolve`]).
    ///
    /// # Errors
    /// The address does not resolve, or no socket could be opened.
    pub fn join_udp(
        address: &str,
        config: NetConfig,
        conditions: Option<LinkConditions>,
    ) -> Result<Self, NetError> {
        let addrs = crate::resolve(address)?;
        // IPv4 first: hosts listen on IPv4.
        let server = addrs
            .iter()
            .find(|a| a.is_ipv4())
            .or_else(|| addrs.first())
            .copied()
            .ok_or_else(|| NetError::Address(format!("could not find \"{address}\"")))?;
        let local = if server.is_ipv4() {
            SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)
        } else {
            SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0)
        };
        let link = UdpLink::bind(local)?;
        Ok(Self::join(
            conditioned(link, conditions),
            LinkAddr::Udp(server),
            config,
        ))
    }

    /// The settings in use (after clamping).
    pub fn config(&self) -> &NetConfig {
        &self.config
    }

    /// Where the session is.
    pub fn state(&self) -> SessionState {
        match &self.role {
            Role::Host(_) => SessionState::Hosting,
            Role::Client(c) if c.id.is_some() => SessionState::Connected,
            Role::Client(_) => SessionState::Connecting,
            Role::Closed(r) => SessionState::Closed(r.clone()),
        }
    }

    /// Is this the host?
    pub fn is_host(&self) -> bool {
        matches!(self.role, Role::Host(_))
    }

    /// This participant's peer id (`None` while connecting or closed).
    pub fn local_id(&self) -> Option<PeerId> {
        match &self.role {
            Role::Host(_) => Some(HOST_ID),
            Role::Client(c) => c.id,
            Role::Closed(_) => None,
        }
    }

    /// The other participants, ascending (for a client: the host and the
    /// clients the host told it about).
    pub fn peers(&self) -> Vec<PeerId> {
        match &self.role {
            Role::Host(h) => h.peers.keys().copied().collect(),
            Role::Client(c) if c.id.is_some() => std::iter::once(HOST_ID)
                .chain(c.others.iter().copied())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Is `peer` in the session (this participant included)?
    pub fn has_peer(&self, peer: PeerId) -> bool {
        self.local_id() == Some(peer) || self.peers().contains(&peer)
    }

    /// Round-trip time to `peer` in seconds (a client measures everything
    /// through the host); 0 when unknown.
    pub fn rtt(&self, peer: PeerId) -> f64 {
        match &self.role {
            Role::Host(h) if h.peers.contains_key(&peer) => h.server.rtt(u64::from(peer)),
            Role::Client(c) if c.id.is_some() && peer != c.id.unwrap_or(0) => c.conn.rtt(),
            _ => 0.0,
        }
    }

    /// The address this session's link is reached at (a host's port).
    pub fn local_addr(&self) -> Option<LinkAddr> {
        self.link.local_addr()
    }

    /// The link address of `peer` (host only).
    pub fn peer_addr(&self, peer: PeerId) -> Option<LinkAddr> {
        match &self.role {
            Role::Host(h) => h.peers.get(&peer).map(|r| r.addr),
            _ => None,
        }
    }

    /// Traffic counters.
    pub fn stats(&self) -> NetStats {
        self.stats
    }

    /// Session time: the sum of the `dt`s given to [`NetSession::update`].
    pub fn time(&self) -> Duration {
        self.now
    }

    fn check_size(&self, data: &[u8]) -> Result<(), NetError> {
        if data.len() > self.config.max_message_bytes {
            return Err(NetError::TooLarge {
                size: data.len(),
                max: self.config.max_message_bytes,
            });
        }
        Ok(())
    }

    /// Sends `data` to `peer` (this participant's own id delivers it to
    /// itself at the next update).
    ///
    /// # Errors
    /// Too large, not connected, an unknown peer, or a reliable channel
    /// that is full.
    pub fn send(&mut self, peer: PeerId, channel: Channel, data: &[u8]) -> Result<(), NetError> {
        self.check_size(data)?;
        if self.local_id() == Some(peer) {
            self.pending.push(NetEvent::Message {
                from: peer,
                channel,
                data: data.to_vec(),
            });
            return Ok(());
        }
        match &mut self.role {
            Role::Host(h) => {
                if !h.peers.contains_key(&peer) {
                    return Err(NetError::NoPeer(peer));
                }
                let msg = envelope(APP, HOST_ID, data);
                host_send(h, peer, channel, msg)
            }
            Role::Client(c) => {
                if c.id.is_none() {
                    return Err(NetError::NotConnected);
                }
                if peer != HOST_ID && !c.others.contains(&peer) {
                    return Err(NetError::NoPeer(peer));
                }
                let msg = envelope(APP, peer, data);
                client_send(c, channel, msg)
            }
            Role::Closed(_) => Err(NetError::NotConnected),
        }
    }

    /// Sends `data` to every other participant.
    ///
    /// # Errors
    /// Too large, not connected, or a reliable channel that is full.
    pub fn broadcast(&mut self, channel: Channel, data: &[u8]) -> Result<(), NetError> {
        self.check_size(data)?;
        match &mut self.role {
            Role::Host(h) => {
                let msg = envelope(APP, HOST_ID, data);
                let ids: Vec<PeerId> = h.peers.keys().copied().collect();
                let mut result = Ok(());
                for id in ids {
                    if let Err(e) = host_send(h, id, channel, msg.clone()) {
                        result = Err(e);
                    }
                }
                result
            }
            Role::Client(c) => {
                if c.id.is_none() {
                    return Err(NetError::NotConnected);
                }
                client_send(c, channel, envelope(APP, EVERYONE, data))
            }
            Role::Closed(_) => Err(NetError::NotConnected),
        }
    }

    /// Removes a client (host only): it sees the host say goodbye, the
    /// others see it leave, and [`NetEvent::PeerLeft`] carries `reason`.
    ///
    /// # Errors
    /// Not the host, or no such client.
    pub fn kick(&mut self, peer: PeerId, reason: &str) -> Result<(), NetError> {
        let Role::Host(h) = &mut self.role else {
            return Err(NetError::NotHost);
        };
        if !h.peers.contains_key(&peer) {
            return Err(NetError::NoPeer(peer));
        }
        let mut events = Vec::new();
        remove_peer(
            h,
            &mut *self.link,
            &mut self.stats,
            peer,
            reason,
            true,
            &mut events,
        );
        self.pending.extend(events);
        Ok(())
    }

    /// Leaves the game (a host ends it for everyone). Peers are told right
    /// away; nothing more is sent or received.
    pub fn close(&mut self) {
        let role = std::mem::replace(&mut self.role, Role::Closed("left the game".into()));
        match role {
            Role::Host(h) => {
                for r in h.peers.values() {
                    for _ in 0..3 {
                        send_packet(
                            &mut *self.link,
                            &mut self.stats,
                            &r.addr,
                            &Packet::Goodbye { token: r.token },
                        );
                    }
                }
            }
            Role::Client(c) => {
                if let Some(token) = c.token {
                    for _ in 0..3 {
                        send_packet(
                            &mut *self.link,
                            &mut self.stats,
                            &c.server,
                            &Packet::Goodbye { token },
                        );
                    }
                }
            }
            Role::Closed(r) => self.role = Role::Closed(r),
        }
        // Held packets (a conditioner's latency) still go out.
        self.link.advance(self.now + Duration::from_secs(10));
        self.pending.clear();
    }

    /// Receives, advances the clock by `dt` (at most a second, so a hitch
    /// or a breakpoint does not time everyone out at once), sends, and
    /// returns what happened.
    pub fn update(&mut self, dt: Duration) -> Vec<NetEvent> {
        self.now += dt.min(Duration::from_secs(1));
        self.link.advance(self.now);
        let mut events = std::mem::take(&mut self.pending);
        let packets = self.receive();
        let config = self.config.clone();
        let now = self.now;
        let closed = match &mut self.role {
            Role::Host(h) => {
                update_host(
                    h,
                    &config,
                    &mut *self.link,
                    &mut self.stats,
                    now,
                    dt,
                    packets,
                    &mut events,
                );
                None
            }
            Role::Client(c) => update_client(
                c,
                &config,
                &mut *self.link,
                &mut self.stats,
                now,
                dt,
                packets,
                &mut events,
            ),
            Role::Closed(_) => None,
        };
        if let Some(reason) = closed {
            self.role = Role::Closed(reason.clone());
            events.push(NetEvent::Closed { reason });
        }
        self.link.advance(self.now);
        events
    }

    /// Sends what is queued right away, without receiving or advancing the
    /// clock (a game calls it at the end of its frame, so messages scripts
    /// sent leave now rather than at the next [`NetSession::update`]).
    pub fn flush(&mut self) {
        let now = self.now;
        match &mut self.role {
            Role::Host(h) => {
                let ids: Vec<PeerId> = h.peers.keys().copied().collect();
                for id in ids {
                    let packets = h
                        .server
                        .get_packets_to_send(u64::from(id))
                        .unwrap_or_default();
                    let Some(r) = h.peers.get_mut(&id) else {
                        continue;
                    };
                    if packets.is_empty() {
                        continue;
                    }
                    r.sent = now;
                    let (addr, token) = (r.addr, r.token);
                    for p in packets {
                        send_packet(
                            &mut *self.link,
                            &mut self.stats,
                            &addr,
                            &Packet::Data { token, payload: &p },
                        );
                    }
                }
            }
            Role::Client(c) => {
                let Some(token) = c.token else {
                    return;
                };
                let packets = c.conn.get_packets_to_send();
                if !packets.is_empty() {
                    c.sent = now;
                }
                for p in packets {
                    send_packet(
                        &mut *self.link,
                        &mut self.stats,
                        &c.server,
                        &Packet::Data { token, payload: &p },
                    );
                }
            }
            Role::Closed(_) => {}
        }
        self.link.advance(self.now);
    }

    /// Everything waiting on the link (bounded per update).
    fn receive(&mut self) -> Vec<(LinkAddr, Vec<u8>)> {
        let mut out = Vec::new();
        for _ in 0..16_384 {
            match self.link.recv(&mut self.buf) {
                Ok(Some((from, n))) => {
                    if n > MAX_PACKET {
                        self.stats.malformed += 1;
                        continue;
                    }
                    out.push((from, self.buf[..n].to_vec()));
                }
                Ok(None) => break,
                Err(e) => {
                    log::warn!("network: receiving failed: {e}");
                    break;
                }
            }
        }
        out
    }
}

impl Drop for NetSession {
    /// Says goodbye, so peers see this one leave at once instead of timing
    /// it out (a game closing, the editor stopping play).
    fn drop(&mut self) {
        if !matches!(self.role, Role::Closed(_)) {
            self.close();
        }
    }
}

fn send_packet(link: &mut dyn Link, stats: &mut NetStats, to: &LinkAddr, packet: &Packet<'_>) {
    let bytes = packet.encode();
    stats.packets_sent += 1;
    stats.bytes_sent += bytes.len() as u64;
    if let Err(e) = link.send(to, &bytes) {
        log::warn!("network: sending to {to} failed: {e}");
    }
}

fn host_send(h: &mut Host, peer: PeerId, channel: Channel, msg: Vec<u8>) -> Result<(), NetError> {
    let id = u64::from(peer);
    if channel == Channel::Reliable && !h.server.can_send_message(id, CH_RELIABLE, msg.len()) {
        return Err(NetError::Busy(peer));
    }
    h.server.send_message(id, channel.id(), msg);
    Ok(())
}

fn client_send(c: &mut Client, channel: Channel, msg: Vec<u8>) -> Result<(), NetError> {
    if channel == Channel::Reliable && !c.conn.can_send_message(CH_RELIABLE, msg.len()) {
        return Err(NetError::Busy(HOST_ID));
    }
    c.conn.send_message(channel.id(), msg);
    Ok(())
}

/// Removes a client: tells the others, and the client itself when `notify`.
fn remove_peer(
    h: &mut Host,
    link: &mut dyn Link,
    stats: &mut NetStats,
    peer: PeerId,
    reason: &str,
    notify: bool,
    events: &mut Vec<NetEvent>,
) {
    let Some(r) = h.peers.remove(&peer) else {
        return;
    };
    h.by_addr.remove(&r.addr);
    h.server.remove_connection(u64::from(peer));
    if notify {
        for _ in 0..2 {
            send_packet(link, stats, &r.addr, &Packet::Goodbye { token: r.token });
        }
    }
    let note = envelope(PEER_LEFT, peer, &[]);
    for &other in h.peers.keys() {
        h.server
            .send_message(u64::from(other), CH_RELIABLE, note.clone());
    }
    events.push(NetEvent::PeerLeft {
        peer,
        reason: reason.to_string(),
    });
}

/// The cookie a `Hello` from `addr` with `nonce` must carry in time window
/// `epoch` (10 s windows; the previous one is accepted too).
fn cookie(secret: &RandomState, addr: &LinkAddr, nonce: u64, epoch: u64) -> u64 {
    secret.hash_one((addr, nonce, epoch)).max(1)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn update_host(
    h: &mut Host,
    config: &NetConfig,
    link: &mut dyn Link,
    stats: &mut NetStats,
    now: Duration,
    dt: Duration,
    packets: Vec<(LinkAddr, Vec<u8>)>,
    events: &mut Vec<NetEvent>,
) {
    let epoch = now.as_secs() / 10;
    for (from, bytes) in packets {
        let packet = match protocol::decode(&bytes) {
            Ok(Some(p)) => p,
            Ok(None) => continue,
            Err(_) => {
                stats.malformed += 1;
                continue;
            }
        };
        stats.packets_received += 1;
        stats.bytes_received += bytes.len() as u64;
        match packet {
            Packet::Hello {
                game,
                version,
                nonce,
                cookie: got,
            } => {
                if let Some(&id) = h.by_addr.get(&from) {
                    let Some(r) = h.peers.get(&id) else {
                        continue;
                    };
                    if r.nonce == nonce {
                        // Our welcome was lost: send it again.
                        let (token, peer) = (r.token, id);
                        send_packet(link, stats, &from, &Packet::Welcome { nonce, token, peer });
                        continue;
                    }
                }
                let reject = |reason: String, link: &mut dyn Link, stats: &mut NetStats| {
                    send_packet(
                        link,
                        stats,
                        &from,
                        &Packet::Reject {
                            nonce,
                            reason: &reason,
                        },
                    );
                };
                if game != config.game_id {
                    reject("the host is running a different game".into(), link, stats);
                    continue;
                }
                if version != config.game_version {
                    reject(
                        format!(
                            "the host runs version \"{}\" of the game and you run \"{version}\"",
                            config.game_version
                        ),
                        link,
                        stats,
                    );
                    continue;
                }
                let valid = got != 0
                    && (got == cookie(&h.secret, &from, nonce, epoch)
                        || (epoch > 0 && got == cookie(&h.secret, &from, nonce, epoch - 1)));
                if !valid {
                    let c = cookie(&h.secret, &from, nonce, epoch);
                    send_packet(link, stats, &from, &Packet::Challenge { nonce, cookie: c });
                    continue;
                }
                // A new attempt from an address in the game (the client
                // restarted): the old connection is gone.
                if let Some(&old) = h.by_addr.get(&from) {
                    remove_peer(h, link, stats, old, "reconnected", false, events);
                }
                if h.peers.len() + 1 >= config.max_peers {
                    reject(
                        format!("the game is full ({} players)", config.max_peers),
                        link,
                        stats,
                    );
                    continue;
                }
                let id = h.next_id;
                h.next_id = h.next_id.saturating_add(1);
                let token = random_u64();
                h.server.add_connection(u64::from(id));
                // Tell the newcomer who is here, and the others about it.
                let mut list = Writer::new();
                list.u16(h.peers.len() as u16);
                for &p in h.peers.keys() {
                    list.u32(p);
                }
                h.server.send_message(
                    u64::from(id),
                    CH_RELIABLE,
                    envelope(PEER_LIST, 0, list.as_bytes()),
                );
                let note = envelope(PEER_JOINED, id, &[]);
                for &other in h.peers.keys() {
                    h.server
                        .send_message(u64::from(other), CH_RELIABLE, note.clone());
                }
                h.peers.insert(
                    id,
                    Remote {
                        addr: from,
                        token,
                        nonce,
                        heard: now,
                        sent: now,
                        messages: RateLimiter::new(
                            config.messages_per_second,
                            config.messages_per_second * 2.0,
                        ),
                        bytes: RateLimiter::new(
                            config.bytes_per_second,
                            config.bytes_per_second * 2.0,
                        ),
                        dropped: 0,
                        window: now,
                        warned: false,
                    },
                );
                h.by_addr.insert(from, id);
                send_packet(
                    link,
                    stats,
                    &from,
                    &Packet::Welcome {
                        nonce,
                        token,
                        peer: id,
                    },
                );
                events.push(NetEvent::PeerJoined(id));
            }
            Packet::Data { token, payload } => {
                if let Some(id) = known(h, &from, token) {
                    if let Some(r) = h.peers.get_mut(&id) {
                        r.heard = now;
                    }
                    if h.server
                        .process_packet_from(payload, u64::from(id))
                        .is_err()
                    {
                        stats.malformed += 1;
                    }
                }
            }
            Packet::KeepAlive { token } => {
                if let Some(id) = known(h, &from, token)
                    && let Some(r) = h.peers.get_mut(&id)
                {
                    r.heard = now;
                }
            }
            Packet::Goodbye { token } => {
                if let Some(id) = known(h, &from, token) {
                    remove_peer(h, link, stats, id, "left the game", false, events);
                }
            }
            Packet::Welcome { .. } | Packet::Reject { .. } | Packet::Challenge { .. } => {}
        }
    }

    h.server.update(dt);
    while h.server.get_event().is_some() {}
    // Connections renet gave up on (a client overflowed a channel).
    let broken: Vec<PeerId> = h
        .peers
        .keys()
        .copied()
        .filter(|&id| !h.server.is_connected(u64::from(id)))
        .collect();
    for id in broken {
        let why = h
            .server
            .disconnect_reason(u64::from(id))
            .map_or_else(|| "connection error".to_string(), |r| r.to_string());
        remove_peer(h, link, stats, id, &why, true, events);
    }

    // Messages from clients, checked against the limits.
    let ids: Vec<PeerId> = h.peers.keys().copied().collect();
    for id in ids {
        let mut kick: Option<String> = None;
        'channels: for ch in [CH_RELIABLE, CH_UNRELIABLE] {
            while let Some(msg) = h.server.receive_message(u64::from(id), ch) {
                let Some(r) = h.peers.get_mut(&id) else {
                    break 'channels;
                };
                if msg.len() > config.max_message_bytes + 5 {
                    stats.limited += 1;
                    kick = Some(format!(
                        "sent a message of {} bytes (the limit is {})",
                        msg.len(),
                        config.max_message_bytes
                    ));
                    break 'channels;
                }
                if now.saturating_sub(r.window) >= Duration::from_secs(1) {
                    r.window = now;
                    r.dropped = 0;
                }
                if !r.messages.take(now, 1.0) || !r.bytes.take(now, msg.len() as f64) {
                    stats.limited += 1;
                    r.dropped += 1;
                    if f64::from(r.dropped) > config.messages_per_second * 2.0 {
                        kick = Some("sent far more messages than allowed".into());
                        break 'channels;
                    }
                    if !r.warned {
                        r.warned = true;
                        events.push(NetEvent::Warning(format!(
                            "peer {id} sends more than {} messages or {} KB per second; the rest are dropped",
                            config.messages_per_second,
                            (config.bytes_per_second / 1024.0).round()
                        )));
                    }
                    continue;
                }
                let mut rd = Reader::new(&msg);
                let (Ok(tag), Ok(to)) = (rd.u8(), rd.u32()) else {
                    kick = Some("broke the network protocol".into());
                    break 'channels;
                };
                if tag != APP {
                    kick = Some("broke the network protocol".into());
                    break 'channels;
                }
                let data = rd.rest();
                let channel = if ch == CH_RELIABLE {
                    Channel::Reliable
                } else {
                    Channel::Unreliable
                };
                if to == HOST_ID || to == EVERYONE {
                    events.push(NetEvent::Message {
                        from: id,
                        channel,
                        data: data.to_vec(),
                    });
                }
                if !config.allow_relay || to == HOST_ID {
                    continue;
                }
                let relayed = envelope(APP, id, data);
                let targets: Vec<PeerId> = if to == EVERYONE {
                    h.peers.keys().copied().filter(|&p| p != id).collect()
                } else if h.peers.contains_key(&to) {
                    vec![to]
                } else {
                    Vec::new()
                };
                for t in targets {
                    // A full channel to one client must not cost the others.
                    let _ = host_send(h, t, channel, relayed.clone());
                }
            }
        }
        if let Some(reason) = kick {
            events.push(NetEvent::Warning(format!("removed peer {id}: it {reason}")));
            remove_peer(h, link, stats, id, &reason, true, events);
        }
    }

    // Time-outs.
    let silent: Vec<PeerId> = h
        .peers
        .iter()
        .filter(|(_, r)| now.saturating_sub(r.heard) > config.timeout)
        .map(|(&id, _)| id)
        .collect();
    for id in silent {
        remove_peer(h, link, stats, id, "timed out", true, events);
    }

    // Send.
    let ids: Vec<PeerId> = h.peers.keys().copied().collect();
    for id in ids {
        let packets = h
            .server
            .get_packets_to_send(u64::from(id))
            .unwrap_or_default();
        let Some(r) = h.peers.get_mut(&id) else {
            continue;
        };
        let (addr, token) = (r.addr, r.token);
        if packets.is_empty() {
            if now.saturating_sub(r.sent) >= config.keepalive {
                r.sent = now;
                send_packet(link, stats, &addr, &Packet::KeepAlive { token });
            }
            continue;
        }
        r.sent = now;
        for p in packets {
            send_packet(link, stats, &addr, &Packet::Data { token, payload: &p });
        }
    }
}

fn known(h: &Host, from: &LinkAddr, token: u64) -> Option<PeerId> {
    let id = *h.by_addr.get(from)?;
    (h.peers.get(&id)?.token == token).then_some(id)
}

/// Returns why the session closed, if it did.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn update_client(
    c: &mut Client,
    config: &NetConfig,
    link: &mut dyn Link,
    stats: &mut NetStats,
    now: Duration,
    dt: Duration,
    packets: Vec<(LinkAddr, Vec<u8>)>,
    events: &mut Vec<NetEvent>,
) -> Option<String> {
    let hello = |c: &mut Client, link: &mut dyn Link, stats: &mut NetStats| {
        c.hello_at = Some(now);
        send_packet(
            link,
            stats,
            &c.server,
            &Packet::Hello {
                game: config.game_id,
                version: &config.game_version,
                nonce: c.nonce,
                cookie: c.cookie,
            },
        );
    };
    for (from, bytes) in packets {
        if from != c.server {
            continue;
        }
        let packet = match protocol::decode(&bytes) {
            Ok(Some(p)) => p,
            Ok(None) => continue,
            Err(_) => {
                stats.malformed += 1;
                continue;
            }
        };
        stats.packets_received += 1;
        stats.bytes_received += bytes.len() as u64;
        match packet {
            Packet::Challenge { nonce, cookie } if nonce == c.nonce && c.token.is_none() => {
                c.cookie = cookie;
                hello(c, link, stats);
            }
            Packet::Welcome { nonce, token, peer } if nonce == c.nonce && c.token.is_none() => {
                if peer <= HOST_ID {
                    return Some("the host sent an invalid answer".into());
                }
                c.token = Some(token);
                c.id = Some(peer);
                c.heard = now;
                c.sent = now;
                c.conn.set_connected();
                events.push(NetEvent::Connected { id: peer });
                events.push(NetEvent::PeerJoined(HOST_ID));
            }
            Packet::Reject { nonce, reason } if nonce == c.nonce && c.token.is_none() => {
                return Some(format!("the host refused to let you in: {reason}"));
            }
            Packet::Data { token, payload } if Some(token) == c.token => {
                c.heard = now;
                c.conn.process_packet(payload);
            }
            Packet::KeepAlive { token } if Some(token) == c.token => c.heard = now,
            Packet::Goodbye { token } if Some(token) == c.token => {
                return Some("the host ended the game or removed you".into());
            }
            _ => {}
        }
    }

    if c.token.is_none() {
        if now.saturating_sub(c.started) > config.connect_timeout {
            return Some(format!(
                "no answer from {} (is the game hosted there, and is the port open?)",
                c.server
            ));
        }
        if c.hello_at
            .is_none_or(|t| now.saturating_sub(t) >= Duration::from_millis(250))
        {
            hello(c, link, stats);
        }
        return None;
    }

    c.conn.update(dt);
    if c.conn.is_disconnected() {
        let why = c
            .conn
            .disconnect_reason()
            .map_or_else(|| "connection error".to_string(), |r| r.to_string());
        return Some(format!("lost the connection to the host: {why}"));
    }
    for ch in [CH_RELIABLE, CH_UNRELIABLE] {
        while let Some(msg) = c.conn.receive_message(ch) {
            let mut rd = Reader::new(&msg);
            let (Ok(tag), Ok(peer)) = (rd.u8(), rd.u32()) else {
                continue;
            };
            match tag {
                APP => events.push(NetEvent::Message {
                    from: peer,
                    channel: if ch == CH_RELIABLE {
                        Channel::Reliable
                    } else {
                        Channel::Unreliable
                    },
                    data: rd.rest().to_vec(),
                }),
                PEER_JOINED if peer > HOST_ID && Some(peer) != c.id => {
                    if c.others.insert(peer) {
                        events.push(NetEvent::PeerJoined(peer));
                    }
                }
                PEER_LEFT => {
                    if c.others.remove(&peer) {
                        events.push(NetEvent::PeerLeft {
                            peer,
                            reason: "left the game".into(),
                        });
                    }
                }
                PEER_LIST => {
                    let n = rd.u16().unwrap_or(0).min(MAX_PEERS as u16);
                    for _ in 0..n {
                        let Ok(p) = rd.u32() else { break };
                        if p > HOST_ID && Some(p) != c.id && c.others.insert(p) {
                            events.push(NetEvent::PeerJoined(p));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if now.saturating_sub(c.heard) > config.timeout {
        return Some(format!(
            "lost the connection to the host (no answer for {} seconds)",
            config.timeout.as_secs()
        ));
    }
    let token = c.token?;
    let packets = c.conn.get_packets_to_send();
    if packets.is_empty() {
        if now.saturating_sub(c.sent) >= config.keepalive {
            c.sent = now;
            send_packet(link, stats, &c.server, &Packet::KeepAlive { token });
        }
    } else {
        c.sent = now;
        for p in packets {
            send_packet(link, stats, &c.server, &Packet::Data { token, payload: &p });
        }
    }
    None
}
