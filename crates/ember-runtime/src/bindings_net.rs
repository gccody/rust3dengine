//! Spark bindings for online multiplayer (`net.*`, `e.network_owner`,
//! `e.is_network_owner`, `e.network_id`; see [`crate::net`] and
//! `docs/multiplayer.md`).
//!
//! Network trouble is never a script error: a game cannot prevent a friend's
//! Wi-Fi dropping. Hosting on a taken port or joining an address that does
//! not parse returns `false` (with the reason in `net.error()`), sending
//! while offline returns `false`, and a session that ends calls
//! `on_disconnected(reason)`. Script errors are kept for programming
//! mistakes: a negative peer id, a function name that cannot exist, a value
//! that cannot be sent (entities: send `e.network_id` instead).

use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, ent_value, entity, finite3, int, string, unit, vec3};
use crate::save_values::savable;
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

fn peer_arg(a: &[Value], i: usize) -> Result<u32, String> {
    let v = int(a, i)?;
    u32::try_from(v).map_err(|_| format!("{v} is not a peer id (they are 1 and up)"))
}

fn ints(v: Vec<u32>) -> Value {
    Value::array(v.into_iter().map(|p| Value::Int(i64::from(p))).collect())
}

/// Registers the bindings and the network hooks.
#[allow(clippy::too_many_lines)]
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    use crate::net;
    reg!(r.hook(net::PEER_JOINED_HOOK, &[Type::Int]));
    reg!(r.hook(net::PEER_LEFT_HOOK, &[Type::Int]));
    reg!(r.hook(net::CONNECTED_HOOK, &[]));
    reg!(r.hook(net::DISCONNECTED_HOOK, &[Type::Str]));
    // Its message type is each script's own: checked when a message arrives.
    reg!(r.callback_function(net::MESSAGE_FUNCTION));

    reg!(r.function(
        "net",
        "host",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let port = int(a, 0)?;
            let port = u16::try_from(port)
                .map_err(|_| format!("{port} is not a port (0 to 65535; 0 picks a free one)"))?;
            Ok(Value::Bool(match net::host(s, port) {
                Ok(_) => true,
                Err(e) => {
                    s.log.warn("net", e.clone());
                    s.net.set_error(e);
                    false
                }
            }))
        }
    ));
    reg!(r.function(
        "net",
        "join",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let address = string(a, 0)?.to_string();
            Ok(Value::Bool(match net::join(s, &address) {
                Ok(()) => true,
                Err(e) => {
                    s.log.warn("net", e.clone());
                    s.net.set_error(e);
                    false
                }
            }))
        }
    ));
    reg!(r.function(
        "net",
        "leave",
        &[],
        Type::Unit,
        |s: &mut GameState, _a: &[Value]| {
            net::leave(s);
            unit()
        }
    ));
    reg!(r.function(
        "net",
        "is_server",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Bool(!s.net.is_client()))
    ));
    reg!(r.function(
        "net",
        "is_client",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Bool(s.net.is_client()))
    ));
    reg!(r.function(
        "net",
        "is_online",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Bool(matches!(
                s.net.status(),
                "hosting" | "connected"
            )))
        }
    ));
    reg!(r.function(
        "net",
        "status",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| Ok(Value::str(s.net.status()))
    ));
    reg!(r.function(
        "net",
        "error",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| Ok(Value::str(s.net.error()))
    ));
    reg!(r.function(
        "net",
        "id",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Int(i64::from(s.net.id())))
    ));
    reg!(r.function(
        "net",
        "peers",
        &[],
        Type::Array(Box::new(Type::Int)),
        |s: &mut GameState, _a: &[Value]| Ok(ints(s.net.peers()))
    ));
    reg!(r.function(
        "net",
        "port",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Int(i64::from(s.net.port())))
    ));
    reg!(r.function(
        "net",
        "lan_address",
        &[],
        Type::Str,
        |_s: &mut GameState, _a: &[Value]| Ok(Value::str(&lan_address()))
    ));
    reg!(r.function(
        "net",
        "ping",
        &[Type::Int],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let p = peer_arg(a, 0)?;
            Ok(Value::Float(s.net.ping_ms(p)))
        }
    ));
    reg!(r.function(
        "net",
        "set_max_players",
        &[Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let n = int(a, 0)?;
            if !(2..=net::MAX_PEERS as i64).contains(&n) {
                return Err(format!(
                    "{n} players: a game has 2 to {} (the host included)",
                    net::MAX_PEERS
                ));
            }
            s.net.set_max_players(n as usize);
            unit()
        }
    ));
    reg!(r.function(
        "net",
        "kick",
        &[Type::Int, Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let p = int(a, 0)?;
            let reason = string(a, 1)?.to_string();
            Ok(Value::Bool(net::kick(s, p, &reason).is_ok()))
        }
    ));

    // Messages: any savable value, typed on both ends.
    for (name, to_one, reliable) in [
        ("send", true, true),
        ("send_unreliable", true, false),
        ("broadcast", false, true),
        ("broadcast_unreliable", false, false),
    ] {
        let params: &[Option<Type>] = if to_one {
            &[Some(Type::Int), None]
        } else {
            &[None]
        };
        reg!(r.generic_function(
            "net",
            name,
            params,
            Some(Type::Bool),
            savable,
            move |s: &mut GameState, a: &[Value], ty: &Type| {
                let (to, value) = if to_one {
                    (peer_arg(a, 0)?, a.get(1))
                } else {
                    (0, a.first())
                };
                if to_one && to == 0 {
                    return Err("peer 0 does not exist (players are 1 and up)".into());
                }
                let value = value.ok_or("missing value")?;
                let sent = net::send_value(s, to, reliable, value, ty)
                    .map_err(|e| format!("net.{name}: {e}"))?;
                Ok(Value::Bool(sent))
            }
        ));
    }
    reg!(r.generic_function(
        "net",
        "rpc",
        &[Some(Type::Entity), Some(Type::Str), None],
        Some(Type::Bool),
        savable,
        |s: &mut GameState, a: &[Value], ty: &Type| {
            let e = entity(a, 0)?;
            alive(s, e)?;
            let function = string(a, 1)?.to_string();
            let value = a.get(2).ok_or("missing value")?;
            Ok(Value::Bool(
                net::send_rpc(s, 0, e, &function, value, ty)
                    .map_err(|e| format!("net.rpc: {e}"))?,
            ))
        }
    ));
    reg!(r.generic_function(
        "net",
        "rpc_to",
        &[Some(Type::Int), Some(Type::Entity), Some(Type::Str), None],
        Some(Type::Bool),
        savable,
        |s: &mut GameState, a: &[Value], ty: &Type| {
            let to = peer_arg(a, 0)?;
            if to == 0 {
                return Err("peer 0 does not exist (players are 1 and up)".into());
            }
            let e = entity(a, 1)?;
            alive(s, e)?;
            let function = string(a, 2)?.to_string();
            let value = a.get(3).ok_or("missing value")?;
            Ok(Value::Bool(
                net::send_rpc(s, to, e, &function, value, ty)
                    .map_err(|e| format!("net.rpc_to: {e}"))?,
            ))
        }
    ));

    // Entities.
    reg!(r.function(
        "net",
        "spawn",
        &[Type::Str, Type::Vec3, Type::Int],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| {
            let prefab = string(a, 0)?.to_string();
            let pos = finite3(vec3(a, 1)?, "position")?;
            let owner = int(a, 2)?;
            Ok(ent_value(net::spawn(s, &prefab, pos, owner)?))
        }
    ));
    reg!(r.function(
        "net",
        "entity",
        &[Type::Int],
        Type::Entity,
        |s: &mut GameState, a: &[Value]| {
            let id = int(a, 0)?;
            let found = u64::try_from(id).ok().and_then(|n| s.net.entity(n));
            Ok(ent_value(found.unwrap_or(ember_core::EntityId::INVALID)))
        }
    ));
    let e = Type::Entity;
    reg!(r.property(
        e.clone(),
        "network_owner",
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Int(i64::from(s.net.owner_of(id))))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let owner = int(a, 1)?;
            net::set_owner(s, id, owner)?;
            unit()
        }
    ));
    reg!(r.readonly_property(
        e.clone(),
        "is_network_owner",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(s.net.is_authority(id)))
        }
    ));
    reg!(r.readonly_property(
        e,
        "network_id",
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Int(s.net.net_id(id) as i64))
        }
    ));

    // Steam lobbies.
    reg!(r.function(
        "net",
        "host_steam",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let n = int(a, 0)?;
            if !(2..=net::MAX_PEERS as i64).contains(&n) {
                return Err(format!(
                    "{n} players: a game has 2 to {} (the host included)",
                    net::MAX_PEERS
                ));
            }
            s.net.set_max_players(n as usize);
            Ok(Value::Bool(match net::steam::host(s) {
                Ok(()) => true,
                Err(e) => {
                    s.log.warn("net", e.clone());
                    s.net.set_error(e);
                    false
                }
            }))
        }
    ));
    reg!(r.function(
        "net",
        "join_steam",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let lobby = string(a, 0)?.to_string();
            Ok(Value::Bool(match net::steam::join(s, &lobby) {
                Ok(()) => true,
                Err(e) => {
                    s.log.warn("net", e.clone());
                    s.net.set_error(e);
                    false
                }
            }))
        }
    ));
    reg!(r.function(
        "net",
        "lobby",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| Ok(Value::str(s.net.lobby()))
    ));
    reg!(r.function(
        "net",
        "find_lobbies",
        &[],
        Type::Array(Box::new(Type::Str)),
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                net::steam::lobbies(s)
                    .iter()
                    .map(|l| Value::str(l))
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        "net",
        "invite_friends",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Bool(net::steam::invite(s)))
    ));
    reg!(r.function(
        "net",
        "pending_invite",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| Ok(Value::str(&net::steam::pending_invite(s)))
    ));
    Ok(())
}

/// This machine's address on its local network (what friends on the same
/// Wi-Fi type into Join), or "" when there is none. Opening a UDP socket
/// "towards" a public address sends nothing; it only asks the system which
/// interface it would use.
pub(crate) fn lan_address() -> String {
    let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") else {
        return String::new();
    };
    if socket.connect("192.0.2.1:9").is_err() {
        return String::new();
    }
    match socket.local_addr() {
        Ok(a) if !a.ip().is_unspecified() => a.ip().to_string(),
        _ => String::new(),
    }
}
