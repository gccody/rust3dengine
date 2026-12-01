//! Spark bindings for the platform around the game: window settings
//! (`display.*`), real time (`time.unscaled_*`), the display scale
//! (`ui.scale_factor`) and entity activation (`e.active`).

use ember_core::glam::Vec2;
use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, boolean, entity, int, string, unit};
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
        "ui",
        "scale_factor",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(f64::from(s.scale_factor))) }
    ));
    Ok(())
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
        "unscaled_elapsed",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(s.time.unscaled_elapsed)) }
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
