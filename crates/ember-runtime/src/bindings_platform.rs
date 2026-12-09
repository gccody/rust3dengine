//! Spark bindings for the platform around the game: window settings,
//! monitors, render scale and frame caps (`display.*`), the player's settings as a whole
//! (`prefs.save_settings` / `prefs.apply_settings`, see
//! [`crate::settings`]), real time (`time.unscaled_*`), the display scale
//! (`ui.scale_factor`) and entity activation (`e.active`).

use ember_core::glam::Vec2;
use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, boolean, entity, float, int, string, unit};
use crate::frame_pacing::validate_fps;
use crate::state::GameState;
use crate::window_settings::FullscreenMode;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// Registers the bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    register_window(r)?;
    register_pacing(r)?;
    register_settings(r)?;
    register_time(r)?;
    register_activation(r)?;
    Ok(())
}

fn register_window(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "display",
        "fullscreen",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::str(s.window.fullscreen.name())) }
    ));
    reg!(r.function(
        "display",
        "set_fullscreen",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let mode = FullscreenMode::from_name(string(a, 0)?)?;
            s.window.request_fullscreen(mode);
            unit()
        }
    ));
    reg!(r.function(
        "display",
        "size",
        &[],
        Type::Vec2,
        |s: &mut GameState, _a: &[Value]| {
            let (w, h) = s.window.size;
            Ok(Value::Vec2(Vec2::new(w as f32, h as f32)))
        }
    ));
    reg!(r.function(
        "display",
        "set_size",
        &[Type::Int, Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            s.window.request_size(int(a, 0)?, int(a, 1)?)?;
            unit()
        }
    ));
    reg!(r.function(
        "display",
        "vsync",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Bool(s.window.vsync)) }
    ));
    reg!(r.function(
        "display",
        "set_vsync",
        &[Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            s.window.request_vsync(boolean(a, 0)?);
            unit()
        }
    ));
    reg!(r.function(
        "display",
        "cursor_visible",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Bool(s.window.cursor_visible)) }
    ));
    reg!(r.function(
        "display",
        "set_cursor_visible",
        &[Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            s.window.request_cursor_visible(boolean(a, 0)?);
            unit()
        }
    ));
    reg!(r.function(
        "display",
        "resolutions",
        &[],
        Type::array(Type::Vec2),
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                s.window
                    .resolutions
                    .iter()
                    .map(|(w, h)| Value::Vec2(Vec2::new(*w as f32, *h as f32)))
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        "display",
        "monitors",
        &[],
        Type::array(Type::Str),
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                s.window
                    .monitors
                    .iter()
                    .map(|m| Value::str(&m.name))
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        "display",
        "monitor",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Int(
                s.window
                    .monitor
                    .and_then(|i| i64::try_from(i).ok())
                    .unwrap_or(-1),
            ))
        }
    ));
    reg!(r.function(
        "display",
        "set_monitor",
        &[Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            s.window.request_monitor(int(a, 0)?)?;
            unit()
        }
    ));
    reg!(r.function(
        "display",
        "render_scale",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(f64::from(s.window.render_scale))) }
    ));
    reg!(r.function(
        "display",
        "set_render_scale",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            s.window.request_render_scale(float(a, 0)?)?;
            unit()
        }
    ));
    reg!(r.function(
        "ui",
        "scale_factor",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(f64::from(s.scale_factor))) }
    ));
    Ok(())
}

fn register_pacing(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "display",
        "max_fps",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Int(i64::from(s.window.pacing.max_fps))) }
    ));
    reg!(r.function(
        "display",
        "set_max_fps",
        &[Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            s.window.pacing.max_fps = validate_fps(int(a, 0)?)?;
            unit()
        }
    ));
    reg!(r.function(
        "display",
        "background_fps",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Int(i64::from(s.window.pacing.background_fps)))
        }
    ));
    reg!(r.function(
        "display",
        "set_background_fps",
        &[Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            s.window.pacing.background_fps = validate_fps(int(a, 0)?)?;
            unit()
        }
    ));
    reg!(r.function(
        "display",
        "refresh_rates",
        &[],
        Type::array(Type::Int),
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                s.window
                    .refresh_rates
                    .iter()
                    .map(|r| Value::Int(i64::from(*r)))
                    .collect(),
            ))
        }
    ));
    Ok(())
}

fn register_settings(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "prefs",
        "save_settings",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| {
            match crate::settings::save(s) {
                Ok(()) => Ok(Value::Bool(true)),
                Err(e) => {
                    s.log
                        .error("save", format!("prefs.save_settings() failed: {e}"));
                    Ok(Value::Bool(false))
                }
            }
        }
    ));
    reg!(r.function(
        "prefs",
        "apply_settings",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| {
            let applied = crate::settings::apply(s);
            for w in applied.warnings {
                s.log
                    .warn("save", format!("prefs.apply_settings: skipped {w}"));
            }
            Ok(Value::Int(
                i64::try_from(applied.applied).unwrap_or(i64::MAX),
            ))
        }
    ));
    reg!(r.function(
        "prefs",
        "forget_settings",
        &[],
        Type::Int,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Int(
                i64::try_from(crate::settings::forget(s)).unwrap_or(i64::MAX),
            ))
        }
    ));
    Ok(())
}

/// Seconds on a monotonic, high-resolution clock that starts at the first
/// call (`time.clock()`). Unlike the frame times it advances during a hook,
/// so scripts can time their own work, like Godot's `Time.get_ticks_usec()`.
/// Wall-clock time is never deterministic: it is for measuring, not for
/// gameplay.
fn clock_seconds() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

fn register_time(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "time",
        "unscaled_delta",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.time.unscaled_delta)) }
    ));
    reg!(r.function(
        "time",
        "fixed_update_ms",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.fixed_hooks_seconds * 1000.0)) }
    ));
    reg!(r.function(
        "time",
        "unscaled_elapsed",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.time.unscaled_elapsed)) }
    ));
    reg!(r.function(
        "time",
        "clock",
        &[],
        Type::Float,
        |_s: &mut GameState, _a: &[Value]| { Ok(Value::Float(clock_seconds())) }
    ));
    Ok(())
}

fn register_activation(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.property(
        Type::Entity,
        "active",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(!s.world.is_inactive_self(id)))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            s.world
                .set_active(id, boolean(a, 1)?)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.readonly_property(
        Type::Entity,
        "active_in_hierarchy",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(s.world.is_active(id)))
        }
    ));
    Ok(())
}
