//! Datagram links: where packets go and come from.
//!
//! A session does not care whether a packet travels over UDP, Steam's
//! relay network or a queue inside the process; it talks to a [`Link`].
//! Links are unreliable by contract (packets may be lost, duplicated or
//! reordered); the session's channels deal with that.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Where a packet goes or came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LinkAddr {
    /// A UDP endpoint.
    Udp(SocketAddr),
    /// A link of a [`MemoryHub`] in this process.
    Memory(u64),
    /// A Steam user (SteamID64), reached through Steam's P2P relays.
    Steam(u64),
}

impl fmt::Display for LinkAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinkAddr::Udp(a) => write!(f, "{a}"),
            LinkAddr::Memory(n) => write!(f, "local #{n}"),
            LinkAddr::Steam(id) => write!(f, "Steam user {id}"),
        }
    }
}

/// Sends and receives datagrams. Never blocks.
pub trait Link: Send + fmt::Debug {
    /// Sends one packet (best effort: a full buffer or an unreachable peer
    /// may drop it silently, like UDP).
    ///
    /// # Errors
    /// A local failure that will not go away (the socket closed).
    fn send(&mut self, to: &LinkAddr, packet: &[u8]) -> io::Result<()>;

    /// The next received packet, copied into `buf`, with its sender and
    /// length; `None` when nothing is waiting. Packets longer than `buf`
    /// are dropped.
    ///
    /// # Errors
    /// A local failure that will not go away.
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<Option<(LinkAddr, usize)>>;

    /// The address others reach this link at, if it has one.
    fn local_addr(&self) -> Option<LinkAddr>;

    /// Called with the session's clock at every update (links that delay
    /// packets release them here).
    fn advance(&mut self, _now: Duration) {}
}

/// A non-blocking UDP socket.
#[derive(Debug)]
pub struct UdpLink {
    socket: UdpSocket,
}

impl UdpLink {
    /// Binds `addr` (port 0 picks a free port).
    ///
    /// # Errors
    /// The port is taken or the address is not local.
    pub fn bind(addr: SocketAddr) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        Ok(Self { socket })
    }

    /// The bound socket address.
    ///
    /// # Errors
    /// The socket is closed.
    pub fn socket_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }
}

impl Link for UdpLink {
    fn send(&mut self, to: &LinkAddr, packet: &[u8]) -> io::Result<()> {
        let LinkAddr::Udp(addr) = to else {
            return Ok(());
        };
        match self.socket.send_to(packet, addr) {
            Ok(_) => Ok(()),
            // A full send buffer or an unreachable host is packet loss.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::HostUnreachable
                        | io::ErrorKind::NetworkUnreachable
                        | io::ErrorKind::AddrNotAvailable
                        | io::ErrorKind::PermissionDenied
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn recv(&mut self, buf: &mut [u8]) -> io::Result<Option<(LinkAddr, usize)>> {
        // Windows reports an ICMP "port unreachable" for an earlier send as
        // a failed receive; skip those (bounded, so a storm cannot spin).
        for _ in 0..64 {
            match self.socket.recv_from(buf) {
                Ok((n, from)) => return Ok(Some((LinkAddr::Udp(from), n))),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::Interrupted
                    ) => {}
                // A datagram larger than the buffer (Windows: WSAEMSGSIZE).
                Err(e) if e.raw_os_error() == Some(10040) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    fn local_addr(&self) -> Option<LinkAddr> {
        self.socket.local_addr().ok().map(LinkAddr::Udp)
    }
}

/// Most packets waiting for one memory link; more are dropped (like a full
/// socket buffer).
const MEMORY_QUEUE: usize = 8192;

#[derive(Debug, Default)]
struct Hub {
    queues: HashMap<u64, VecDeque<(u64, Vec<u8>)>>,
    next: u64,
}

/// Connects [`MemoryLink`]s inside one process: the editor's simulated
/// Steam P2P and tests. Cloning shares the hub.
#[derive(Debug, Clone, Default)]
pub struct MemoryHub {
    hub: Arc<Mutex<Hub>>,
}

impl MemoryHub {
    /// An empty hub.
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a link at `addr`, or at a fresh address when `None` (or when
    /// `addr` is taken).
    pub fn open(&self, addr: Option<u64>) -> MemoryLink {
        let mut hub = self.hub.lock().unwrap_or_else(PoisonError::into_inner);
        let addr = match addr {
            Some(a) if !hub.queues.contains_key(&a) => a,
            _ => loop {
                hub.next += 1;
                let a = hub.next;
                if !hub.queues.contains_key(&a) {
                    break a;
                }
            },
        };
        hub.queues.insert(addr, VecDeque::new());
        MemoryLink {
            hub: self.hub.clone(),
            addr,
        }
    }

    /// Is a link open at `addr`?
    pub fn is_open(&self, addr: u64) -> bool {
        self.hub
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .queues
            .contains_key(&addr)
    }
}

/// One end of a [`MemoryHub`]; closed when dropped.
#[derive(Debug)]
pub struct MemoryLink {
    hub: Arc<Mutex<Hub>>,
    addr: u64,
}

impl MemoryLink {
    /// This link's address in its hub.
    pub fn addr(&self) -> u64 {
        self.addr
    }
}

impl Link for MemoryLink {
    fn send(&mut self, to: &LinkAddr, packet: &[u8]) -> io::Result<()> {
        let (LinkAddr::Memory(to) | LinkAddr::Steam(to)) = *to else {
            return Ok(());
        };
        let mut hub = self.hub.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(q) = hub.queues.get_mut(&to)
            && q.len() < MEMORY_QUEUE
        {
            q.push_back((self.addr, packet.to_vec()));
        }
        Ok(())
    }

    fn recv(&mut self, buf: &mut [u8]) -> io::Result<Option<(LinkAddr, usize)>> {
        let mut hub = self.hub.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(q) = hub.queues.get_mut(&self.addr) else {
            return Ok(None);
        };
        while let Some((from, p)) = q.pop_front() {
            if p.len() <= buf.len() {
                buf[..p.len()].copy_from_slice(&p);
                return Ok(Some((LinkAddr::Memory(from), p.len())));
            }
        }
        Ok(None)
    }

    fn local_addr(&self) -> Option<LinkAddr> {
        Some(LinkAddr::Memory(self.addr))
    }
}

impl Drop for MemoryLink {
    fn drop(&mut self) {
        self.hub
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .queues
            .remove(&self.addr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_links_deliver_between_each_other() {
        let hub = MemoryHub::new();
        let mut a = hub.open(None);
        let mut b = hub.open(Some(77));
        assert_eq!(b.addr(), 77);
        assert_ne!(a.addr(), b.addr());
        a.send(&LinkAddr::Memory(77), b"hi").unwrap();
        let mut buf = [0u8; 16];
        let (from, n) = b.recv(&mut buf).unwrap().unwrap();
        assert_eq!(from, LinkAddr::Memory(a.addr()));
        assert_eq!(&buf[..n], b"hi");
        assert!(b.recv(&mut buf).unwrap().is_none());
        // A taken address gets a fresh one.
        let c = hub.open(Some(77));
        assert_ne!(c.addr(), 77);
        drop(b);
        assert!(!hub.is_open(77));
        // Sending to a closed link is loss, not an error.
        a.send(&LinkAddr::Memory(77), b"x").unwrap();
    }

    #[test]
    fn udp_links_talk_over_loopback() {
        let local = "127.0.0.1:0".parse().unwrap();
        let mut a = UdpLink::bind(local).unwrap();
        let mut b = UdpLink::bind(local).unwrap();
        let to = b.local_addr().unwrap();
        a.send(&to, b"ping").unwrap();
        let mut buf = [0u8; 64];
        // Loopback delivery is not instant; poll without sleeping.
        let got = (0..1_000_000).find_map(|_| b.recv(&mut buf).unwrap());
        let (from, n) = got.expect("a packet arrives");
        assert_eq!(from, a.local_addr().unwrap());
        assert_eq!(&buf[..n], b"ping");
    }
}
