//! The messages of Ember's replication protocol, inside session messages.
//!
//! Everything decoded here came from another machine: lengths are capped,
//! counts are bounded and floats are checked by the caller before they
//! touch the world.

use ember_core::glam::{Quat, Vec3};
use ember_net::{CodecError, Reader, Writer};

const SCENE: u8 = 1;
const SPAWN: u8 = 2;
const DESPAWN: u8 = 3;
const OWNER: u8 = 4;
const STATE: u8 = 5;
const USER: u8 = 6;
const RPC: u8 = 7;

/// Longest asset path in a message.
pub(crate) const MAX_PATH: usize = 512;
/// Longest function or field name.
pub(crate) const MAX_NAME: usize = 128;
/// Longest type name.
pub(crate) const MAX_TYPE: usize = 256;
/// Most entities in one state message.
const MAX_ENTRIES: usize = 512;
/// Size state messages are packed up to (one unfragmented packet).
pub(crate) const STATE_PACK: usize = 1000;

/// Entry flag: transform follows.
const HAS_TRANSFORM: u8 = 1;
/// Entry flag: velocities follow.
const HAS_VELOCITY: u8 = 2;
/// Entry flag: script fields follow.
const HAS_FIELDS: u8 = 4;

/// One entity's state.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub(crate) net_id: u64,
    pub(crate) transform: Option<(Vec3, Quat, Vec3)>,
    pub(crate) velocity: Option<(Vec3, Vec3)>,
    /// Script variables: name and save-value JSON.
    pub(crate) fields: Vec<(String, Vec<u8>)>,
}

/// A replication message.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Msg {
    /// The host runs this scene (generation counts the host's scene loads).
    Scene { path: String, generation: u16 },
    /// A networked prefab instance appeared.
    Spawn {
        generation: u16,
        net_id: u64,
        prefab: String,
        owner: u32,
        position: Vec3,
        rotation: Quat,
    },
    /// A networked entity is gone.
    Despawn { generation: u16, net_id: u64 },
    /// A networked entity changed hands.
    Owner {
        generation: u16,
        net_id: u64,
        owner: u32,
    },
    /// Entity states at the sender's clock `time`.
    State {
        generation: u16,
        time: f64,
        entries: Vec<Entry>,
    },
    /// `net.send`: a script value of type `type_key`.
    User { type_key: String, payload: Vec<u8> },
    /// `net.rpc`: call `function` on the entity with a value.
    Rpc {
        generation: u16,
        net_id: u64,
        function: String,
        type_key: String,
        payload: Vec<u8>,
    },
}

fn vec3(w: &mut Writer, v: Vec3) {
    w.f32(v.x).f32(v.y).f32(v.z);
}

fn read_vec3(r: &mut Reader<'_>) -> Result<Vec3, CodecError> {
    Ok(Vec3::new(r.f32()?, r.f32()?, r.f32()?))
}

fn read_quat(r: &mut Reader<'_>) -> Result<Quat, CodecError> {
    Ok(Quat::from_xyzw(r.f32()?, r.f32()?, r.f32()?, r.f32()?))
}

/// One entry's bytes (state messages are packs of these).
pub(crate) fn encode_entry(e: &Entry) -> Vec<u8> {
    let mut w = Writer::with_capacity(64);
    let mut flags = 0;
    if e.transform.is_some() {
        flags |= HAS_TRANSFORM;
    }
    if e.velocity.is_some() {
        flags |= HAS_VELOCITY;
    }
    if !e.fields.is_empty() {
        flags |= HAS_FIELDS;
    }
    w.u64(e.net_id).u8(flags);
    if let Some((p, r, s)) = e.transform {
        vec3(&mut w, p);
        w.f32(r.x).f32(r.y).f32(r.z).f32(r.w);
        vec3(&mut w, s);
    }
    if let Some((l, a)) = e.velocity {
        vec3(&mut w, l);
        vec3(&mut w, a);
    }
    if !e.fields.is_empty() {
        let n = e.fields.len().min(ember_core::network::MAX_SYNCED_FIELDS);
        w.u8(n as u8);
        for (name, value) in &e.fields[..n] {
            w.str(name).bytes(value);
        }
    }
    w.into_bytes()
}

fn decode_entry(r: &mut Reader<'_>, max_value: usize) -> Result<Entry, CodecError> {
    let net_id = r.u64()?;
    let flags = r.u8()?;
    let transform = if flags & HAS_TRANSFORM != 0 {
        Some((read_vec3(r)?, read_quat(r)?, read_vec3(r)?))
    } else {
        None
    };
    let velocity = if flags & HAS_VELOCITY != 0 {
        Some((read_vec3(r)?, read_vec3(r)?))
    } else {
        None
    };
    let mut fields = Vec::new();
    if flags & HAS_FIELDS != 0 {
        let n = usize::from(r.u8()?);
        if n > ember_core::network::MAX_SYNCED_FIELDS {
            return Err(CodecError::TooLong(n));
        }
        for _ in 0..n {
            let name = r.str(MAX_NAME)?.to_string();
            let value = r.bytes(max_value)?.to_vec();
            fields.push((name, value));
        }
    }
    Ok(Entry {
        net_id,
        transform,
        velocity,
        fields,
    })
}

/// State messages for `entries` (already encoded), each at most about
/// [`STATE_PACK`] bytes unless one entry alone is larger.
pub(crate) fn pack_state(generation: u16, time: f64, entries: &[&[u8]]) -> Vec<Vec<u8>> {
    let header = |count_at: &mut usize| {
        let mut w = Writer::with_capacity(STATE_PACK + 64);
        w.u8(STATE).u16(generation).f64(time);
        *count_at = w.len();
        w.u16(0);
        w
    };
    let mut out = Vec::new();
    let mut count_at = 0;
    let mut w = header(&mut count_at);
    let mut n: u16 = 0;
    for e in entries {
        if n > 0 && (w.len() + e.len() > STATE_PACK || usize::from(n) >= MAX_ENTRIES) {
            out.push(finish(w, count_at, n));
            w = header(&mut count_at);
            n = 0;
        }
        w.raw(e);
        n += 1;
    }
    if n > 0 {
        out.push(finish(w, count_at, n));
    }
    out
}

fn finish(w: Writer, count_at: usize, n: u16) -> Vec<u8> {
    let mut bytes = w.into_bytes();
    bytes[count_at..count_at + 2].copy_from_slice(&n.to_le_bytes());
    bytes
}

impl Msg {
    /// The bytes (state messages: see [`pack_state`]).
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(64);
        match self {
            Msg::Scene { path, generation } => {
                w.u8(SCENE).u16(*generation).str(path);
            }
            Msg::Spawn {
                generation,
                net_id,
                prefab,
                owner,
                position,
                rotation,
            } => {
                w.u8(SPAWN)
                    .u16(*generation)
                    .u64(*net_id)
                    .str(prefab)
                    .u32(*owner);
                vec3(&mut w, *position);
                w.f32(rotation.x)
                    .f32(rotation.y)
                    .f32(rotation.z)
                    .f32(rotation.w);
            }
            Msg::Despawn { generation, net_id } => {
                w.u8(DESPAWN).u16(*generation).u64(*net_id);
            }
            Msg::Owner {
                generation,
                net_id,
                owner,
            } => {
                w.u8(OWNER).u16(*generation).u64(*net_id).u32(*owner);
            }
            Msg::State {
                generation,
                time,
                entries,
            } => {
                let bytes: Vec<Vec<u8>> = entries.iter().map(encode_entry).collect();
                let refs: Vec<&[u8]> = bytes.iter().map(Vec::as_slice).collect();
                return pack_state(*generation, *time, &refs)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| {
                        let mut w = Writer::new();
                        w.u8(STATE).u16(*generation).f64(*time).u16(0);
                        w.into_bytes()
                    });
            }
            Msg::User { type_key, payload } => {
                w.u8(USER).str(type_key).bytes(payload);
            }
            Msg::Rpc {
                generation,
                net_id,
                function,
                type_key,
                payload,
            } => {
                w.u8(RPC)
                    .u16(*generation)
                    .u64(*net_id)
                    .str(function)
                    .str(type_key)
                    .bytes(payload);
            }
        }
        w.into_bytes()
    }

    /// Parses a message whose values are at most `max_value` bytes.
    pub(crate) fn decode(bytes: &[u8], max_value: usize) -> Result<Msg, CodecError> {
        let mut r = Reader::new(bytes);
        let msg = match r.u8()? {
            SCENE => {
                let generation = r.u16()?;
                Msg::Scene {
                    path: r.str(MAX_PATH)?.to_string(),
                    generation,
                }
            }
            SPAWN => Msg::Spawn {
                generation: r.u16()?,
                net_id: r.u64()?,
                prefab: r.str(MAX_PATH)?.to_string(),
                owner: r.u32()?,
                position: read_vec3(&mut r)?,
                rotation: read_quat(&mut r)?,
            },
            DESPAWN => Msg::Despawn {
                generation: r.u16()?,
                net_id: r.u64()?,
            },
            OWNER => Msg::Owner {
                generation: r.u16()?,
                net_id: r.u64()?,
                owner: r.u32()?,
            },
            STATE => {
                let generation = r.u16()?;
                let time = r.f64()?;
                let n = usize::from(r.u16()?);
                if n > MAX_ENTRIES {
                    return Err(CodecError::TooLong(n));
                }
                let mut entries = Vec::with_capacity(n);
                for _ in 0..n {
                    entries.push(decode_entry(&mut r, max_value)?);
                }
                Msg::State {
                    generation,
                    time,
                    entries,
                }
            }
            USER => Msg::User {
                type_key: r.str(MAX_TYPE)?.to_string(),
                payload: r.bytes(max_value)?.to_vec(),
            },
            RPC => Msg::Rpc {
                generation: r.u16()?,
                net_id: r.u64()?,
                function: r.str(MAX_NAME)?.to_string(),
                type_key: r.str(MAX_TYPE)?.to_string(),
                payload: r.bytes(max_value)?.to_vec(),
            },
            k => return Err(CodecError::Invalid(format!("unknown message kind {k}"))),
        };
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, fields: usize) -> Entry {
        Entry {
            net_id: id,
            transform: Some((Vec3::new(1.0, 2.0, 3.0), Quat::IDENTITY, Vec3::ONE)),
            velocity: id.is_multiple_of(2).then_some((Vec3::X, Vec3::Y)),
            fields: (0..fields)
                .map(|i| (format!("f{i}"), br#"{"t":"int","v":3}"#.to_vec()))
                .collect(),
        }
    }

    #[test]
    fn every_message_round_trips() {
        let msgs = [
            Msg::Scene {
                path: "scenes/a.scene.ron".into(),
                generation: 3,
            },
            Msg::Spawn {
                generation: 3,
                net_id: 9,
                prefab: "prefabs/p.prefab.ron".into(),
                owner: 2,
                position: Vec3::new(1.0, 0.0, -1.0),
                rotation: Quat::from_rotation_y(1.0),
            },
            Msg::Despawn {
                generation: 3,
                net_id: 9,
            },
            Msg::Owner {
                generation: 3,
                net_id: 9,
                owner: 4,
            },
            Msg::State {
                generation: 3,
                time: 1.5,
                entries: vec![entry(1, 0), entry(2, 2)],
            },
            Msg::User {
                type_key: "Hit".into(),
                payload: b"{}".to_vec(),
            },
            Msg::Rpc {
                generation: 3,
                net_id: 9,
                function: "open".into(),
                type_key: "int".into(),
                payload: b"1".to_vec(),
            },
        ];
        for m in msgs {
            assert_eq!(Msg::decode(&m.encode(), 1024).unwrap(), m);
        }
    }

    #[test]
    fn state_is_packed_into_small_messages() {
        let entries: Vec<Vec<u8>> = (0..100).map(|i| encode_entry(&entry(i, 1))).collect();
        let refs: Vec<&[u8]> = entries.iter().map(Vec::as_slice).collect();
        let packs = pack_state(1, 2.0, &refs);
        assert!(packs.len() > 1);
        let mut ids = Vec::new();
        for p in &packs {
            assert!(p.len() <= STATE_PACK + 120, "{}", p.len());
            let Msg::State { entries, .. } = Msg::decode(p, 1024).unwrap() else {
                panic!("a state message");
            };
            ids.extend(entries.iter().map(|e| e.net_id));
        }
        assert_eq!(ids, (0..100).collect::<Vec<_>>());
        assert!(pack_state(1, 2.0, &[]).is_empty());
    }

    #[test]
    fn hostile_messages_fail_cleanly() {
        assert!(Msg::decode(&[], 64).is_err());
        assert!(Msg::decode(&[99], 64).is_err());
        let big = Msg::User {
            type_key: "str".into(),
            payload: vec![b'x'; 100],
        }
        .encode();
        assert!(Msg::decode(&big, 64).is_err(), "a value over the limit");
        let mut lying = Writer::new();
        lying.u8(STATE).u16(0).f64(0.0).u16(60_000);
        assert!(
            Msg::decode(lying.as_bytes(), 64).is_err(),
            "too many entries"
        );
        let m = Msg::State {
            generation: 1,
            time: 0.0,
            entries: vec![entry(1, 3)],
        }
        .encode();
        for n in 0..m.len() {
            let _ = Msg::decode(&m[..n], 1024);
        }
    }
}
