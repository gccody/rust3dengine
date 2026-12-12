//! Spark bindings for Steam (`steam.*`): achievements, stats, leaderboards,
//! rich presence, the overlay and DLC (see [`crate::steam`]).
//!
//! Steam is not always there: the game may run outside Steam (itch.io, a
//! friend's copy), without the Steam client running, or in the editor. So
//! nothing here is a script error except a programming mistake (a
//! non-finite stat value); every call works everywhere and returns "nothing
//! happened" (false, 0, "") when Steam is off. `steam.available()` tells a
//! game whether to show Steam-only things like a leaderboard button. In the
//! editor the simulated Steam answers, and an achievement, stat or
//! leaderboard the project does not declare (Project Settings → Steam) is
//! a warning in the console.

use spark::{HostRegistry, Type, Value};

use crate::bindings::{float, int, string, unit};
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

fn app_id_arg(a: &[Value], i: usize) -> Result<u32, String> {
    let v = int(a, i)?;
    u32::try_from(v)
        .map_err(|_| format!("argument {i} must be an App ID (0 to 4294967295), got {v}"))
}

/// Registers the bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "steam",
        "available",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Bool(s.steam.available()))
    ));
    reg!(r.function(
        "steam",
        "is_simulated",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Bool(
                s.steam.mode() == crate::steam::SteamMode::Simulated,
            ))
        }
    ));
    reg!(r.function(
        "steam",
        "status",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| Ok(Value::str(&s.steam.status()))
    ));
    reg!(r.function(
        "steam",
        "user_name",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| Ok(Value::str(&s.steam.user_name()))
    ));
    reg!(r.function(
        "steam",
        "user_id",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| {
            let id = s.steam.user_id();
            Ok(Value::str(&if id == 0 {
                String::new()
            } else {
                id.to_string()
            }))
        }
    ));
    reg!(r.function(
        "steam",
        "app_id",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Int(i64::from(s.steam.app_id())))
    ));
    reg!(r.function(
        "steam",
        "language",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| Ok(Value::str(&s.steam.language()))
    ));
    // Achievements.
    reg!(r.function(
        "steam",
        "unlock_achievement",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = string(a, 0)?.to_string();
            Ok(Value::Bool(s.steam.unlock_achievement(&id)))
        }
    ));
    reg!(r.function(
        "steam",
        "clear_achievement",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = string(a, 0)?.to_string();
            Ok(Value::Bool(s.steam.clear_achievement(&id)))
        }
    ));
    reg!(r.function(
        "steam",
        "is_achievement_unlocked",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = string(a, 0)?.to_string();
            Ok(Value::Bool(s.steam.achievement_unlocked(&id)))
        }
    ));
    // Stats.
    reg!(r.function(
        "steam",
        "set_stat_int",
        &[Type::Str, Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = string(a, 0)?.to_string();
            Ok(Value::Bool(s.steam.set_stat(&id, int(a, 1)? as f64)))
        }
    ));
    reg!(r.function(
        "steam",
        "set_stat_float",
        &[Type::Str, Type::Float],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = string(a, 0)?.to_string();
            let v = float(a, 1)?;
            if !v.is_finite() {
                return Err(format!(
                    "steam.set_stat_float: `{id}` must be a finite number"
                ));
            }
            Ok(Value::Bool(s.steam.set_stat(&id, v)))
        }
    ));
    reg!(r.function(
        "steam",
        "get_stat_int",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = string(a, 0)?.to_string();
            Ok(Value::Int(s.steam.stat(&id) as i64))
        }
    ));
    reg!(r.function(
        "steam",
        "get_stat_float",
        &[Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = string(a, 0)?.to_string();
            Ok(Value::Float(s.steam.stat(&id)))
        }
    ));
    reg!(r.function(
        "steam",
        "store_stats",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Bool(s.steam.store_stats()))
    ));
    // Leaderboards.
    reg!(r.function(
        "steam",
        "upload_score",
        &[Type::Str, Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let board = string(a, 0)?.to_string();
            Ok(Value::Bool(s.steam.upload_score(&board, int(a, 1)?)))
        }
    ));
    reg!(r.function(
        "steam",
        "request_scores",
        &[Type::Str, Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let board = string(a, 0)?.to_string();
            let count = int(a, 1)?.max(1) as usize;
            Ok(Value::Bool(s.steam.request_scores(&board, count)))
        }
    ));
    reg!(r.function(
        "steam",
        "scores_ready",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| Ok(Value::Bool(s.steam.scores_ready(string(a, 0)?)))
    ));
    reg!(r.function(
        "steam",
        "score_names",
        &[Type::Str],
        Type::Array(Box::new(Type::Str)),
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::array(
                s.steam
                    .scores(string(a, 0)?)
                    .iter()
                    .map(|e| Value::str(&e.name))
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        "steam",
        "score_values",
        &[Type::Str],
        Type::Array(Box::new(Type::Int)),
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::array(
                s.steam
                    .scores(string(a, 0)?)
                    .iter()
                    .map(|e| Value::Int(e.score))
                    .collect(),
            ))
        }
    ));
    // Rich presence.
    reg!(r.function(
        "steam",
        "set_rich_presence",
        &[Type::Str, Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let (k, v) = (string(a, 0)?.to_string(), string(a, 1)?.to_string());
            Ok(Value::Bool(s.steam.set_rich_presence(&k, &v)))
        }
    ));
    reg!(r.function(
        "steam",
        "clear_rich_presence",
        &[],
        Type::Unit,
        |s: &mut GameState, _a: &[Value]| {
            s.steam.clear_rich_presence();
            unit()
        }
    ));
    // The overlay.
    reg!(r.function(
        "steam",
        "open_overlay",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let dialog = string(a, 0)?.to_string();
            Ok(Value::Bool(s.steam.open_overlay(&dialog)))
        }
    ));
    reg!(r.function(
        "steam",
        "open_store",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = app_id_arg(a, 0)?;
            Ok(Value::Bool(s.steam.open_store(id)))
        }
    ));
    reg!(r.function(
        "steam",
        "open_url",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let url = string(a, 0)?.to_string();
            Ok(Value::Bool(s.steam.open_url(&url)))
        }
    ));
    reg!(r.function(
        "steam",
        "overlay_active",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Bool(s.steam.overlay_active()))
    ));
    // DLC and the cloud.
    reg!(r.function(
        "steam",
        "owns_dlc",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| Ok(Value::Bool(s.steam.owns_dlc(app_id_arg(a, 0)?)))
    ));
    reg!(r.function(
        "steam",
        "cloud_enabled",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| Ok(Value::Bool(s.steam.cloud_enabled()))
    ));
    Ok(())
}
