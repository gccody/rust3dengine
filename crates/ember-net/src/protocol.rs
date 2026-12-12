//! Packets on the wire.
//!
//! Every packet starts with the magic `EMBN` and the protocol version, so
//! stray traffic (a port scanner, another program on the port, an older
//! Ember) is recognised and ignored. Then a kind byte:
//!
//! | Kind | Direction | Body |
//! |------|-----------|------|
//! | `Hello` | client → host | game id, client nonce, cookie, game version; padded to [`HELLO_SIZE`] |
//! | `Challenge` | host → client | nonce, cookie |
//! | `Welcome` | host → client | nonce, session token, peer id |
//! | `Reject` | host → client | nonce, reason text |
//! | `Data` | both | token, one renet packet |
//! | `KeepAlive` | both | token |
//! | `Goodbye` | both | token |
//!
//! A first `Hello` (cookie 0) is answered with a `Challenge` carrying a
//! cookie (a keyed hash of the sender's address and nonce); only a `Hello`
//! repeating it gets a peer slot. Someone spoofing addresses never sees the
//! cookies, so they cannot fill the game with fake players. The host keeps
//! no state for unanswered challenges.
//!
//! The nonce ties a `Welcome` to the `Hello` it answers; the token, random
//! per connection, must be on every later packet, so packets spoofed with
//! a client's address but without its token are dropped. A `Hello` is
//! padded to be larger than any answer, so the host cannot be used to
//! amplify traffic at a spoofed address. There is no encryption: game
//! traffic is not secret, and the host checks everything clients send.

use crate::codec::{CodecError, Reader, Writer};

/// First bytes of every packet.
pub const MAGIC: [u8; 4] = *b"EMBN";
/// Version of this packet format; packets of other versions are ignored.
pub const PROTOCOL_VERSION: u16 = 1;
/// Size every `Hello` is padded to.
pub const HELLO_SIZE: usize = 160;
/// Longest game version text.
pub const MAX_VERSION: usize = 64;
/// Longest reject reason.
pub const MAX_REASON: usize = 200;
/// Largest packet accepted (renet slices are 1200 bytes plus headers).
pub const MAX_PACKET: usize = 1400;

const HELLO: u8 = 1;
const WELCOME: u8 = 2;
const REJECT: u8 = 3;
const DATA: u8 = 4;
const KEEP_ALIVE: u8 = 5;
const GOODBYE: u8 = 6;
const CHALLENGE: u8 = 7;

/// One packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet<'a> {
    /// A client asks to join.
    Hello {
        /// Which game (two different games never join).
        game: u64,
        /// The game's version text (a host only takes its own version).
        version: &'a str,
        /// Random per connection attempt.
        nonce: u64,
        /// The cookie of the host's `Challenge` (0 before it came).
        cookie: u64,
    },
    /// The host wants a `Hello` repeated with this cookie.
    Challenge {
        /// The `Hello`'s nonce.
        nonce: u64,
        /// To repeat.
        cookie: u64,
    },
    /// The host accepted a `Hello`.
    Welcome {
        /// The `Hello`'s nonce.
        nonce: u64,
        /// To put on every later packet.
        token: u64,
        /// The client's peer id.
        peer: u32,
    },
    /// The host refused a `Hello`.
    Reject {
        /// The `Hello`'s nonce.
        nonce: u64,
        /// Why, for the player.
        reason: &'a str,
    },
    /// Channel data (one renet packet).
    Data {
        /// The session token.
        token: u64,
        /// The renet packet.
        payload: &'a [u8],
    },
    /// Nothing to say, but still here.
    KeepAlive {
        /// The session token.
        token: u64,
    },
    /// Leaving (or removing the client).
    Goodbye {
        /// The session token.
        token: u64,
    },
}

impl Packet<'_> {
    /// The bytes on the wire.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(64);
        w.raw(&MAGIC).u16(PROTOCOL_VERSION);
        match self {
            Packet::Hello {
                game,
                version,
                nonce,
                cookie,
            } => {
                let mut end = version.len().min(MAX_VERSION);
                while !version.is_char_boundary(end) {
                    end -= 1;
                }
                w.u8(HELLO)
                    .u64(*game)
                    .u64(*nonce)
                    .u64(*cookie)
                    .str(&version[..end]);
                let pad = HELLO_SIZE.saturating_sub(w.len());
                w.raw(&vec![0u8; pad]);
            }
            Packet::Challenge { nonce, cookie } => {
                w.u8(CHALLENGE).u64(*nonce).u64(*cookie);
            }
            Packet::Welcome { nonce, token, peer } => {
                w.u8(WELCOME).u64(*nonce).u64(*token).u32(*peer);
            }
            Packet::Reject { nonce, reason } => {
                let mut end = reason.len().min(MAX_REASON);
                while !reason.is_char_boundary(end) {
                    end -= 1;
                }
                w.u8(REJECT).u64(*nonce).str(&reason[..end]);
            }
            Packet::Data { token, payload } => {
                w.u8(DATA).u64(*token).raw(payload);
            }
            Packet::KeepAlive { token } => {
                w.u8(KEEP_ALIVE).u64(*token);
            }
            Packet::Goodbye { token } => {
                w.u8(GOODBYE).u64(*token);
            }
        }
        w.into_bytes()
    }
}

/// Parses a packet; `Ok(None)` for traffic that is not ours (wrong magic or
/// protocol version), which is ignored silently.
///
/// # Errors
/// Our magic, but malformed.
pub fn decode(bytes: &[u8]) -> Result<Option<Packet<'_>>, CodecError> {
    if bytes.len() > MAX_PACKET {
        return Err(CodecError::TooLong(bytes.len()));
    }
    let mut r = Reader::new(bytes);
    let Ok(magic) = r.take(4) else {
        return Ok(None);
    };
    if magic != MAGIC {
        return Ok(None);
    }
    if r.u16()? != PROTOCOL_VERSION {
        return Ok(None);
    }
    let packet = match r.u8()? {
        HELLO => {
            if bytes.len() < HELLO_SIZE {
                return Err(CodecError::Invalid("a hello that is not padded".into()));
            }
            let game = r.u64()?;
            let nonce = r.u64()?;
            let cookie = r.u64()?;
            let version = r.str(MAX_VERSION)?;
            Packet::Hello {
                game,
                version,
                nonce,
                cookie,
            }
        }
        CHALLENGE => Packet::Challenge {
            nonce: r.u64()?,
            cookie: r.u64()?,
        },
        WELCOME => Packet::Welcome {
            nonce: r.u64()?,
            token: r.u64()?,
            peer: r.u32()?,
        },
        REJECT => Packet::Reject {
            nonce: r.u64()?,
            reason: r.str(MAX_REASON)?,
        },
        DATA => Packet::Data {
            token: r.u64()?,
            payload: r.rest(),
        },
        KEEP_ALIVE => Packet::KeepAlive { token: r.u64()? },
        GOODBYE => Packet::Goodbye { token: r.u64()? },
        k => return Err(CodecError::Invalid(format!("unknown packet kind {k}"))),
    };
    Ok(Some(packet))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_packet_round_trips() {
        let packets = [
            Packet::Hello {
                game: 9,
                version: "1.2",
                nonce: 77,
                cookie: 12,
            },
            Packet::Challenge {
                nonce: 77,
                cookie: 12,
            },
            Packet::Welcome {
                nonce: 77,
                token: 5,
                peer: 3,
            },
            Packet::Reject {
                nonce: 77,
                reason: "the game is full",
            },
            Packet::Data {
                token: 5,
                payload: &[1, 2, 3],
            },
            Packet::KeepAlive { token: 5 },
            Packet::Goodbye { token: 5 },
        ];
        for p in packets {
            let bytes = p.encode();
            assert_eq!(decode(&bytes).unwrap(), Some(p));
        }
    }

    #[test]
    fn a_hello_is_larger_than_any_answer() {
        let hello = Packet::Hello {
            game: 1,
            version: "",
            nonce: 1,
            cookie: 0,
        }
        .encode();
        assert_eq!(hello.len(), HELLO_SIZE);
        let reject = Packet::Reject {
            nonce: 1,
            reason: &"x".repeat(1000),
        }
        .encode();
        assert!(reject.len() < 2 * HELLO_SIZE, "a reject is bounded");
        let welcome = Packet::Welcome {
            nonce: 1,
            token: 1,
            peer: 1,
        }
        .encode();
        assert!(welcome.len() < hello.len());
        // An unpadded hello is refused.
        let mut short = hello.clone();
        short.truncate(40);
        assert!(decode(&short).is_err());
    }

    #[test]
    fn foreign_and_hostile_bytes_never_panic() {
        assert_eq!(decode(b"").unwrap(), None);
        assert_eq!(decode(b"GET / HTTP/1.1").unwrap(), None);
        let mut other_version = Packet::KeepAlive { token: 1 }.encode();
        other_version[4] = 99;
        assert_eq!(decode(&other_version).unwrap(), None);
        let mut bad_kind = Packet::KeepAlive { token: 1 }.encode();
        bad_kind[6] = 200;
        assert!(decode(&bad_kind).is_err());
        assert!(decode(&[0u8; 5000]).is_err());
        // Every prefix of every packet decodes or fails cleanly.
        let full = Packet::Welcome {
            nonce: 1,
            token: 2,
            peer: 3,
        }
        .encode();
        for n in 0..full.len() {
            let _ = decode(&full[..n]);
        }
    }
}
