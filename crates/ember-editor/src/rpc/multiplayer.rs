//! JSON-RPC methods for trying online games in the editor: Play with N
//! clients (see [`crate::core::net_play`]) and a look into each headless
//! client. Kept separate from [`super::methods`] so the subsystem owns its
//! table; `rpc.methods` and `docs/rpc.md` list every table.

use std::time::Duration;

use ember_runtime::net::LinkConditions;
use serde_json::{Value, json};

use super::methods::{MethodDoc, script_value_json};
use super::server::RpcError;
use crate::core::net_play::{MAX_PLAY_CLIENTS, PlayClientSettings};
use crate::core::{EditorCore, EditorError};

/// The multiplayer methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "play.set_clients",
        params: "count: int (0-7), windows?: bool (false), loss?: float, latency_ms?: float, jitter_ms?: float, duplicate?: float, reorder?: float",
        doc: "Play with N clients: from the next play.start, the game hosts on a free UDP port before any script starts and `count` clients join it over loopback: headless games inside the editor (stepped with the game, inspected with play.clients / play.client_call), or with `windows` ember-player windows (they load the saved project). The optional bad network (loss, duplicate and reorder are fractions 0..1, latency and jitter at most 2000 ms) applies to every session. 0 clients: a normal Play. Returns the settings.",
    },
    MethodDoc {
        name: "play.clients",
        params: "",
        doc: "The play session's network: {settings: {count, windows, conditions?}, host: {status, port, peers}, clients: [{index, kind: \"headless\", id, status, peers, networked, errors} | {index, kind: \"window\", pid, running}]} (host and clients only while playing).",
    },
    MethodDoc {
        name: "play.client_call",
        params: "client: int, entity: string, function: string, args?: [bool|int|float|string]",
        doc: "Call a script function on the entity named `entity` in headless client `client` (its index in play.clients). Returns {value}.",
    },
    MethodDoc {
        name: "play.client_entities",
        params: "client: int",
        doc: "The networked entities headless client `client` sees: [{id, name, net_id, owner, mine, position}] (owner 1 is the host).",
    },
];

fn param<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|v| !v.is_null())
}

fn from_editor(e: EditorError) -> RpcError {
    match e {
        EditorError::Invalid(m) => RpcError::invalid_params(m),
        other => RpcError::app(other.to_string()),
    }
}

fn req_str<'a>(p: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    param(p, name)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("missing string parameter `{name}`")))
}

fn req_client(p: &Value) -> Result<usize, RpcError> {
    param(p, "client")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| RpcError::invalid_params("missing client index `client`"))
}

fn opt_fraction(p: &Value, name: &str) -> Result<Option<f32>, RpcError> {
    match param(p, name) {
        None => Ok(None),
        Some(v) => v
            .as_f64()
            .map(|f| f as f32)
            .filter(|f| f.is_finite() && (0.0..=1.0).contains(f))
            .map(Some)
            .ok_or_else(|| {
                RpcError::invalid_params(format!("`{name}` must be a number from 0 to 1"))
            }),
    }
}

fn opt_ms(p: &Value, name: &str) -> Result<Option<Duration>, RpcError> {
    match param(p, name) {
        None => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|f| f.is_finite() && (0.0..=2000.0).contains(f))
            .map(|ms| Some(Duration::from_secs_f64(ms / 1000.0)))
            .ok_or_else(|| {
                RpcError::invalid_params(format!("`{name}` must be 0 to 2000 milliseconds"))
            }),
    }
}

fn settings_json(s: &PlayClientSettings) -> Value {
    let mut v = json!({"count": s.count, "windows": s.windows});
    if let Some(c) = &s.conditions {
        v["conditions"] = json!({
            "loss": c.loss,
            "duplicate": c.duplicate,
            "reorder": c.reorder,
            "latency_ms": c.latency.as_secs_f64() * 1000.0,
            "jitter_ms": c.jitter.as_secs_f64() * 1000.0,
        });
    }
    v
}

/// Script arguments from JSON scalars.
fn script_args(p: &Value) -> Result<Vec<spark::Value>, RpcError> {
    let Some(args) = param(p, "args") else {
        return Ok(Vec::new());
    };
    let args = args
        .as_array()
        .ok_or_else(|| RpcError::invalid_params("`args` must be an array"))?;
    args.iter()
        .map(|a| match a {
            Value::Bool(b) => Ok(spark::Value::Bool(*b)),
            Value::Number(n) => match n.as_i64() {
                Some(i) => Ok(spark::Value::Int(i)),
                None => n
                    .as_f64()
                    .filter(|f| f.is_finite())
                    .map(spark::Value::Float)
                    .ok_or_else(|| RpcError::invalid_params("arguments must be finite")),
            },
            Value::String(s) => Ok(spark::Value::str(s)),
            _ => Err(RpcError::invalid_params(
                "arguments are booleans, numbers or strings",
            )),
        })
        .collect()
}

/// Handles a multiplayer method; `None` if `method` is not one.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "play.set_clients" => (|| {
            let count = param(p, "count")
                .and_then(Value::as_u64)
                .and_then(|c| u8::try_from(c).ok())
                .filter(|c| *c <= MAX_PLAY_CLIENTS)
                .ok_or_else(|| {
                    RpcError::invalid_params(format!(
                        "`count` must be a number of clients from 0 to {MAX_PLAY_CLIENTS}"
                    ))
                })?;
            let windows = match param(p, "windows") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| RpcError::invalid_params("`windows` must be a bool"))?,
            };
            let loss = opt_fraction(p, "loss")?;
            let duplicate = opt_fraction(p, "duplicate")?;
            let reorder = opt_fraction(p, "reorder")?;
            let latency = opt_ms(p, "latency_ms")?;
            let jitter = opt_ms(p, "jitter_ms")?;
            let any = loss.is_some()
                || duplicate.is_some()
                || reorder.is_some()
                || latency.is_some()
                || jitter.is_some();
            let conditions = any.then(|| LinkConditions {
                loss: loss.unwrap_or(0.0),
                duplicate: duplicate.unwrap_or(0.0),
                reorder: reorder.unwrap_or(0.0),
                latency: latency.unwrap_or_default(),
                jitter: jitter.unwrap_or_default(),
                ..LinkConditions::default()
            });
            let settings = PlayClientSettings {
                count,
                windows,
                conditions,
            };
            core.set_play_clients(settings).map_err(from_editor)?;
            Ok(settings_json(&settings))
        })(),
        "play.clients" => {
            let settings = settings_json(&core.play_clients());
            let mut v = core.play_clients_json();
            if v.is_object() {
                v["settings"] = settings;
                Ok(v)
            } else {
                Ok(json!({"settings": settings, "clients": []}))
            }
        }
        "play.client_call" => (|| {
            let client = req_client(p)?;
            let entity = req_str(p, "entity")?;
            let function = req_str(p, "function")?;
            let args = script_args(p)?;
            let value = core
                .call_on_play_client(client, entity, function, &args)
                .map_err(from_editor)?;
            Ok(json!({"value": script_value_json(&value)}))
        })(),
        "play.client_entities" => (|| {
            let client = req_client(p)?;
            let sim = core.headless_client_mut(client).map_err(from_editor)?;
            let net = &sim.state.net;
            let world = &sim.state.world;
            let list: Vec<Value> = world
                .entities()
                .into_iter()
                .filter(|&e| net.net_id(e) != 0)
                .map(|e| {
                    let at = world.live_global_transform(e).translation();
                    json!({
                        "id": e,
                        "name": world.name(e),
                        "net_id": net.net_id(e),
                        "owner": net.owner_of(e),
                        "mine": net.is_authority(e),
                        "position": [at.x, at.y, at.z],
                    })
                })
                .collect();
            Ok(Value::Array(list))
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
#[path = "multiplayer_tests.rs"]
mod tests;
