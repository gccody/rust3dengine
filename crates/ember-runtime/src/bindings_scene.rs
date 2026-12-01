//! Spark bindings for scene management: asynchronous and additive loading,
//! load progress and persistent entities.
//!
//! Kept apart from `bindings.rs` because they form one feature area built on
//! [`crate::scene_manager`]. `scene.load` itself stays in `bindings.rs`.
//! Every binding validates its arguments (existing scene files, valid
//! handles, alive entities) and reports problems as script errors.

use ember_core::Persistent;
use spark::{HostRegistry, Type, Value};

use crate::bindings::{R, alive, boolean, entity, int, string, unit};
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// An additive scene handle argument.
fn handle(args: &[Value], i: usize) -> Result<u32, String> {
    let h = int(args, i)?;
    u32::try_from(h)
        .ok()
        .filter(|h| *h > 0)
        .ok_or_else(|| format!("invalid scene handle {h}"))
}

/// Registers every binding of this module.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "scene",
        "load_async",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| -> R {
            s.load_scene_async(string(a, 0)?)?;
            unit()
        }
    ));
    reg!(r.function(
        "scene",
        "cancel_load",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| -> R { Ok(Value::Bool(s.cancel_scene_load_request())) }
    ));
    reg!(r.function(
        "scene",
        "is_loading",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| -> R { Ok(Value::Bool(s.is_loading_scene())) }
    ));
    reg!(r.function(
        "scene",
        "progress",
        &[],
        Type::Float,
        |s: &mut GameState, _a: &[Value]| -> R {
            Ok(Value::Float(f64::from(s.scene_load_progress())))
        }
    ));
    reg!(r.function(
        "scene",
        "current",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| -> R { Ok(Value::str(s.scene_path())) }
    ));
    reg!(r.function(
        "scene",
        "load_additive",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| -> R {
            let h = s.load_additive(string(a, 0)?)?;
            Ok(Value::Int(i64::from(h)))
        }
    ));
    reg!(r.function(
        "scene",
        "unload",
        &[Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| -> R {
            s.unload_scene(handle(a, 0)?)?;
            unit()
        }
    ));
    reg!(r.function(
        "scene",
        "is_loaded",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| -> R {
            let h = handle(a, 0)?;
            Ok(Value::Bool(s.scenes().additive().contains_key(&h)))
        }
    ));
    reg!(r.property(
        Type::Entity,
        "persistent",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| -> R {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Bool(s.world.has::<Persistent>(id)))
        },
        |s: &mut GameState, a: &[Value]| -> R {
            let id = entity(a, 0)?;
            alive(s, id)?;
            if boolean(a, 1)? {
                s.world
                    .insert(id, Persistent {})
                    .map_err(|e| e.to_string())?;
            } else {
                s.world.remove::<Persistent>(id);
            }
            unit()
        }
    ));
    Ok(())
}
