//! Ember's online multiplayer transport: peers, a handshake, reliable and
//! unreliable channels, relayed messages and the limits a server needs
//! against hostile clients.
//!
//! The crate knows nothing about entities, scenes or scripts (the runtime's
//! `net` module builds replication on top of it), so it depends on no other
//! Ember crate, and everything here can be tested over loopback in
//! milliseconds.
//!
//! Layers, bottom up:
//!
//! * [`Link`]: moves datagrams to [`LinkAddr`]s. [`UdpLink`] is a
//!   non-blocking UDP socket; [`MemoryHub`] connects links inside one
//!   process (the editor's simulated Steam P2P, tests); the runtime adds a
//!   Steam P2P link. [`ConditionedLink`] wraps any link and loses,
//!   duplicates, delays and reorders packets on purpose, so games (and our
//!   tests) see what the internet does to them.
//! * [`protocol`]: the handshake (`Hello` → `Welcome`/`Reject`) and the
//!   framing of data, keep-alive and goodbye packets. Every data packet
//!   carries the session token the server handed out, so packets spoofed
//!   from another address are ignored.
//! * [`NetSession`]: a host (server and player, peer id [`HOST_ID`]) or a
//!   client. Reliability, ordering, fragmentation, acks and RTT come from
//!   [renet](https://crates.io/crates/renet)'s transport-agnostic core; the
//!   session adds peer ids, the peer list every client knows, client-to-
//!   client messages relayed by the host, time-outs, and per-peer size and
//!   rate limits.
//!
//! The session is polled: [`NetSession::update`] receives, advances time
//! (given by the caller, so tests are deterministic), sends and returns
//! [`NetEvent`]s. It never blocks and never spawns threads.

mod codec;
mod conditioner;
mod limits;
mod link;
pub mod protocol;
mod session;

pub use codec::{CodecError, Reader, Writer};
pub use conditioner::{ConditionedLink, LinkConditions};
pub use limits::RateLimiter;
pub use link::{Link, LinkAddr, MemoryHub, MemoryLink, UdpLink};
pub use session::{
    Channel, HOST_ID, MAX_PEERS, NetConfig, NetError, NetEvent, NetSession, NetStats, PeerId,
    SessionState,
};

/// The default port games host on (`net.host(0)` picks a free one).
pub const DEFAULT_PORT: u16 = 7777;

/// Parses `host:port`, `host` (the [`DEFAULT_PORT`]), `[v6]:port` or a bare
/// IPv6 address into socket addresses, resolving names (`localhost`,
/// `game.example.com`) through the system resolver.
///
/// # Errors
/// An empty or malformed address, a port that is not a number in
/// 1..=65535, or a name that does not resolve.
pub fn resolve(address: &str) -> Result<Vec<std::net::SocketAddr>, NetError> {
    use std::net::{SocketAddr, ToSocketAddrs};
    let text = address.trim();
    if text.is_empty() {
        return Err(NetError::Address("the address is empty".into()));
    }
    if text.len() > 255 {
        return Err(NetError::Address("the address is too long".into()));
    }
    if let Ok(a) = text.parse::<SocketAddr>() {
        return check_port(vec![a], text);
    }
    if let Ok(ip) = text.parse::<std::net::IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, DEFAULT_PORT)]);
    }
    let with_port = match text.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            let port: u16 = port.parse().map_err(|_| {
                NetError::Address(format!("\"{port}\" is not a port (a number up to 65535)"))
            })?;
            (host.to_string(), port)
        }
        _ => (text.to_string(), DEFAULT_PORT),
    };
    let found: Vec<SocketAddr> = with_port
        .to_socket_addrs()
        .map_err(|e| NetError::Address(format!("could not find \"{}\": {e}", with_port.0)))?
        .collect();
    if found.is_empty() {
        return Err(NetError::Address(format!(
            "could not find \"{}\"",
            with_port.0
        )));
    }
    check_port(found, text)
}

fn check_port(
    addrs: Vec<std::net::SocketAddr>,
    text: &str,
) -> Result<Vec<std::net::SocketAddr>, NetError> {
    if addrs.iter().any(|a| a.port() == 0) {
        return Err(NetError::Address(format!(
            "\"{text}\" has port 0; give the port the host is listening on"
        )));
    }
    Ok(addrs)
}

/// A stable 64-bit FNV-1a hash, for game ids derived from names (two
/// different games never join each other's sessions).
pub fn stable_hash(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_addresses_with_and_without_ports() {
        let a = resolve("127.0.0.1:4000").unwrap();
        assert_eq!(a[0].port(), 4000);
        let a = resolve("127.0.0.1").unwrap();
        assert_eq!(a[0].port(), DEFAULT_PORT);
        let a = resolve("[::1]:5000").unwrap();
        assert_eq!(a[0].port(), 5000);
        let a = resolve("::1").unwrap();
        assert_eq!(a[0].port(), DEFAULT_PORT);
        let a = resolve("localhost:6000").unwrap();
        assert!(a.iter().all(|a| a.port() == 6000));
        assert!(resolve("").is_err());
        assert!(resolve("127.0.0.1:0").is_err());
        assert!(resolve("127.0.0.1:99999").is_err());
        assert!(resolve("localhost:abc").is_err());
    }

    #[test]
    fn stable_hash_is_stable() {
        assert_eq!(stable_hash(""), 0xcbf2_9ce4_8422_2325);
        assert_ne!(stable_hash("a"), stable_hash("b"));
        assert_eq!(stable_hash("Seedfall"), stable_hash("Seedfall"));
    }
}
