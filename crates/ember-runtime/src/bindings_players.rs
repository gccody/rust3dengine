//! Spark bindings for local multiplayer (`input.add_player`,
//! `input.assign_device`, `input.set_joining`, `input.player_action_*`,
//! per-player contexts with `input.set_player_context`),
//! the input buffer (`input.buffered`, `input.consume`) and analog binding
//! modifiers (`input.set_invert`, `input.set_sensitivity`,
//! `input.set_response_curve`).
//!
//! The merged `input.action_*` queries read every device, which is what a
//! single-player game wants and stays unchanged. Local co-op needs one
//! instance of each action per player, reading only that player's devices;
//! these bindings expose [`ember_core::actions::ActionSet`]'s players. Like
//! every action query they answer from the layer of the running hook
//! (frame in `on_update`, fixed step in `on_fixed_update`).

use ember_core::actions::{ActionSample, Device, MAX_BUFFER_TIME, MAX_PLAYERS, ModifierChange};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{boolean, float, int, string, unit};
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// A player id argument (whether the player exists is checked by the
/// action set, which reports `unknown player N`).
fn player(args: &[Value], i: usize) -> Result<u32, String> {
    let v = int(args, i)?;
    u32::try_from(v)
        .ok()
        .filter(|p| *p < MAX_PLAYERS)
        .ok_or_else(|| format!("player id must be 0-{}, got {v}", MAX_PLAYERS - 1))
}

fn device(args: &[Value], i: usize) -> Result<Device, String> {
    Device::parse(string(args, i)?).map_err(|e| e.to_string())
}

fn player_sample(s: &GameState, a: &[Value]) -> Result<ActionSample, String> {
    let p = player(a, 0)?;
    s.actions
        .player_sample(p, string(a, 1)?, s.input.in_fixed_context())
        .map_err(|e| e.to_string())
}

fn id(v: Option<u32>) -> Value {
    Value::Int(v.map_or(-1, i64::from))
}

fn seconds(a: &[Value], i: usize) -> Result<f64, String> {
    let t = float(a, i)?;
    if t.is_finite() && (0.0..=MAX_BUFFER_TIME).contains(&t) {
        Ok(t)
    } else {
        Err(format!(
            "buffer time must be 0-{MAX_BUFFER_TIME} seconds, got {t}"
        ))
    }
}

/// Registers the bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    register_players(r)?;
    register_player_actions(r)?;
    register_buffer(r)?;
    register_modifiers(r)?;
    Ok(())
}

fn register_players(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "set_player_context",
        &[Type::Int, Type::Str, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let p = player(a, 0)?;
            let enabled = boolean(a, 2)?;
            s.actions
                .set_player_context(p, string(a, 1)?, enabled)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "player_context_enabled",
        &[Type::Int, Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let p = player(a, 0)?;
            Ok(Value::Bool(
                s.actions
                    .player_context_enabled(p, string(a, 1)?)
                    .map_err(|e| e.to_string())?,
            ))
        }
    ));
    reg!(r.function(
        "input",
        "reset_player_contexts",
        &[Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let p = player(a, 0)?;
            s.actions
                .reset_player_contexts(p)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "add_player",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| { Ok(id(s.actions.add_player().ok())) }
    ));
    reg!(r.function(
        "input",
        "remove_player",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let p = int(a, 0)?;
            Ok(Value::Bool(
                u32::try_from(p).is_ok_and(|p| s.actions.remove_player(p)),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "players",
        &[],
        Type::array(Type::Int),
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                s.actions
                    .players()
                    .into_iter()
                    .map(|p| Value::Int(i64::from(p)))
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "devices",
        &[],
        Type::array(Type::Str),
        |s: &mut GameState, _a: &[Value]| {
            let mut out = vec![Value::str(&Device::KeyboardMouse.to_string())];
            out.extend(
                s.input
                    .gamepad_ids()
                    .map(|p| Value::str(&Device::Gamepad(p).to_string())),
            );
            Ok(Value::array(out))
        }
    ));
    reg!(r.function(
        "input",
        "player_devices",
        &[Type::Int],
        Type::array(Type::Str),
        |s: &mut GameState, a: &[Value]| {
            let p = player(a, 0)?;
            let devices = s.actions.player_devices(p).map_err(|e| e.to_string())?;
            Ok(Value::array(
                devices.iter().map(|d| Value::str(&d.to_string())).collect(),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "assign_device",
        &[Type::Int, Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let p = player(a, 0)?;
            let d = device(a, 1)?;
            s.actions.assign_device(p, d).map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "unassign_device",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let d = device(a, 0)?;
            Ok(id(s.actions.unassign_device(d)))
        }
    ));
    reg!(r.function(
        "input",
        "device_player",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| { Ok(id(s.actions.device_player(device(a, 0)?))) }
    ));
    reg!(r.function(
        "input",
        "set_joining",
        &[Type::Int, Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let max = int(a, 0)?;
            let max = u32::try_from(max)
                .ok()
                .filter(|m| *m <= MAX_PLAYERS)
                .ok_or_else(|| format!("max_players must be 0-{MAX_PLAYERS}, got {max}"))?;
            let action = string(a, 1)?;
            let action = (!action.is_empty()).then_some(action);
            s.actions
                .set_joining(max, action)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "player_joined",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let p = player(a, 0)?;
            s.actions.player_devices(p).map_err(|e| e.to_string())?;
            Ok(Value::Bool(
                s.actions.player_joined(p, s.input.in_fixed_context()),
            ))
        }
    ));
    Ok(())
}

fn register_player_actions(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let args = [Type::Int, Type::Str];
    reg!(r.function(
        "input",
        "player_action_down",
        &args,
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(player_sample(s, a)?.down)) }
    ));
    reg!(r.function(
        "input",
        "player_action_pressed",
        &args,
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(player_sample(s, a)?.pressed)) }
    ));
    reg!(r.function(
        "input",
        "player_action_released",
        &args,
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(player_sample(s, a)?.released)) }
    ));
    reg!(r.function(
        "input",
        "player_action_triggered",
        &args,
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(player_sample(s, a)?.triggered)) }
    ));
    reg!(r.function(
        "input",
        "player_action_value",
        &args,
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Float(f64::from(player_sample(s, a)?.value)))
        }
    ));
    reg!(r.function(
        "input",
        "player_action_vector",
        &args,
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Vec2(player_sample(s, a)?.vector)) }
    ));
    Ok(())
}

fn register_buffer(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "buffered",
        &[Type::Str, Type::Float],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let t = seconds(a, 1)?;
            let fixed = s.input.in_fixed_context();
            Ok(Value::Bool(
                s.actions
                    .buffered(None, string(a, 0)?, fixed, t)
                    .map_err(|e| e.to_string())?,
            ))
        }
    ));
    reg!(r.function(
        "input",
        "consume",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let fixed = s.input.in_fixed_context();
            Ok(Value::Bool(
                s.actions
                    .consume(None, string(a, 0)?, fixed)
                    .map_err(|e| e.to_string())?,
            ))
        }
    ));
    reg!(r.function(
        "input",
        "player_buffered",
        &[Type::Int, Type::Str, Type::Float],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let p = player(a, 0)?;
            let t = seconds(a, 2)?;
            let fixed = s.input.in_fixed_context();
            Ok(Value::Bool(
                s.actions
                    .buffered(Some(p), string(a, 1)?, fixed, t)
                    .map_err(|e| e.to_string())?,
            ))
        }
    ));
    reg!(r.function(
        "input",
        "player_consume",
        &[Type::Int, Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let p = player(a, 0)?;
            let fixed = s.input.in_fixed_context();
            Ok(Value::Bool(
                s.actions
                    .consume(Some(p), string(a, 1)?, fixed)
                    .map_err(|e| e.to_string())?,
            ))
        }
    ));
    Ok(())
}

/// Applies a modifier change; returns the number of bindings changed.
fn modify(s: &mut GameState, name: &str, change: ModifierChange) -> Result<Value, String> {
    let n = s
        .actions
        .set_modifiers(name, change)
        .map_err(|e| e.to_string())?;
    Ok(Value::Int(i64::try_from(n).unwrap_or(i64::MAX)))
}

fn finite_f32(a: &[Value], i: usize, what: &str) -> Result<f32, String> {
    let v = float(a, i)?;
    if v.is_finite() && v.abs() <= 1e6 {
        Ok(v as f32)
    } else {
        Err(format!("{what} must be a finite number, got {v}"))
    }
}

fn register_modifiers(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "set_invert",
        &[Type::Str, Type::Bool, Type::Bool],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let change = ModifierChange {
                invert_x: Some(boolean(a, 1)?),
                invert_y: Some(boolean(a, 2)?),
                ..ModifierChange::default()
            };
            modify(s, string(a, 0)?, change)
        }
    ));
    reg!(r.function(
        "input",
        "set_sensitivity",
        &[Type::Str, Type::Float],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let change = ModifierChange {
                sensitivity: Some(finite_f32(a, 1, "sensitivity")?),
                ..ModifierChange::default()
            };
            modify(s, string(a, 0)?, change)
        }
    ));
    reg!(r.function(
        "input",
        "set_response_curve",
        &[Type::Str, Type::Float],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let change = ModifierChange {
                curve: Some(finite_f32(a, 1, "curve")?),
                ..ModifierChange::default()
            };
            modify(s, string(a, 0)?, change)
        }
    ));
    Ok(())
}
