//! Spark bindings for building controls menus: action interactions
//! (`input.action_triggered`, `input.action_hold_time`), contexts
//! (`input.set_context_enabled`, ...), the rebinding toolkit (conflict
//! detection, capture with excluded inputs, saving and restoring the
//! player's bindings) and display labels for bindings and controllers.
//!
//! These live apart from the basic action queries in `bindings_input`
//! because they serve a different audience: gameplay code reads actions
//! every frame, menu code edits and presents them.

use ember_core::actions::{Binding, pressed_binding_excluding};
use ember_core::input_labels::{ControllerFamily, binding_label};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{boolean, int, string, unit};
use crate::state::GameState;

/// Most bindings `input.pressed_binding_except` accepts in its list.
const MAX_EXCLUDED: usize = 64;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

fn binding(args: &[Value], i: usize) -> Result<Binding, String> {
    Binding::parse(string(args, i)?).map_err(|e| e.to_string())
}

fn family(args: &[Value], i: usize) -> Result<ControllerFamily, String> {
    let name = string(args, i)?;
    ControllerFamily::from_name(name).ok_or_else(|| {
        format!(
            "unknown controller family `{name}` (expected xbox, playstation, nintendo or generic)"
        )
    })
}

fn names(list: impl IntoIterator<Item = String>) -> Value {
    Value::array(list.into_iter().map(|n| Value::str(&n)).collect())
}

fn sample(s: &GameState, args: &[Value]) -> Result<ember_core::actions::ActionSample, String> {
    s.actions
        .sample(string(args, 0)?, s.input.in_fixed_context())
        .map_err(|e| e.to_string())
}

/// Registers the bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    register_interactions(r)?;
    register_contexts(r)?;
    register_rebinding(r)?;
    register_labels(r)?;
    Ok(())
}

fn register_interactions(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "actions",
        &[],
        Type::array(Type::Str),
        |s: &mut GameState, _a: &[Value]| { Ok(names(s.actions.map().names())) }
    ));
    reg!(r.function(
        "input",
        "action_context",
        &[Type::Str],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let name = string(a, 0)?;
            let def = s
                .actions
                .map()
                .get(name)
                .ok_or_else(|| format!("unknown action `{name}`"))?;
            Ok(Value::str(&def.context))
        }
    ));
    reg!(r.function(
        "input",
        "action_triggered",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(sample(s, a)?.triggered)) }
    ));
    reg!(r.function(
        "input",
        "action_hold_time",
        &[Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Float(f64::from(sample(s, a)?.hold_time))) }
    ));
    Ok(())
}

fn register_contexts(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "contexts",
        &[],
        Type::array(Type::Str),
        |s: &mut GameState, _a: &[Value]| { Ok(names(s.actions.map().context_names())) }
    ));
    reg!(r.function(
        "input",
        "set_context_enabled",
        &[Type::Str, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let enabled = boolean(a, 1)?;
            s.actions
                .set_context_enabled(string(a, 0)?, enabled)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "context_enabled",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(
                s.actions
                    .context_enabled(string(a, 0)?)
                    .map_err(|e| e.to_string())?,
            ))
        }
    ));
    reg!(r.function(
        "input",
        "set_context_priority",
        &[Type::Str, Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let priority = int(a, 1)?;
            let priority = i32::try_from(priority)
                .map_err(|_| format!("context priority out of range: {priority}"))?;
            s.actions
                .set_context_priority(string(a, 0)?, priority)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "context_priority",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Int(i64::from(
                s.actions
                    .context_priority(string(a, 0)?)
                    .map_err(|e| e.to_string())?,
            )))
        }
    ));
    Ok(())
}

fn register_rebinding(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "binding_conflicts",
        &[Type::Str],
        Type::array(Type::Str),
        |s: &mut GameState, a: &[Value]| {
            let b = binding(a, 0)?;
            let mut actions: Vec<String> = s
                .actions
                .conflicts(&b)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            actions.dedup();
            Ok(names(actions))
        }
    ));
    reg!(r.function(
        "input",
        "pressed_binding_except",
        &[Type::array(Type::Str)],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let list = a
                .first()
                .and_then(Value::as_array)
                .ok_or("argument 0 must be a [str]")?;
            let list = list
                .try_borrow()
                .map_err(|_| "the binding array is in use".to_string())?;
            if list.len() > MAX_EXCLUDED {
                return Err(format!(
                    "at most {MAX_EXCLUDED} excluded bindings, got {}",
                    list.len()
                ));
            }
            let exclude = list
                .iter()
                .enumerate()
                .map(|(i, v)| match &v {
                    Value::Str(text) => Binding::parse(text).map_err(|e| e.to_string()),
                    _ => Err(format!("element {i} is not a binding string")),
                })
                .collect::<Result<Vec<Binding>, String>>()?;
            Ok(Value::str(
                &pressed_binding_excluding(&s.input, &exclude)
                    .map(|b| b.to_string())
                    .unwrap_or_default(),
            ))
        }
    ));
    reg!(r.function(
        "input",
        "export_bindings",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::str(&s.actions.export_overrides())) }
    ));
    reg!(r.function(
        "input",
        "import_bindings",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            // The document comes from the player's preferences: a damaged one
            // is reported, not a script error.
            match s.actions.import_overrides(string(a, 0)?) {
                Ok(warnings) => {
                    for w in warnings {
                        s.log.warn("input", format!("input.import_bindings: {w}"));
                    }
                    Ok(Value::Bool(true))
                }
                Err(e) => {
                    s.log
                        .error("input", format!("input.import_bindings failed: {e}"));
                    Ok(Value::Bool(false))
                }
            }
        }
    ));
    Ok(())
}

fn register_labels(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "binding_label",
        &[Type::Str, Type::Str],
        Type::Str,
        |_s: &mut GameState, a: &[Value]| {
            Ok(Value::str(&binding_label(&binding(a, 0)?, family(a, 1)?)))
        }
    ));
    reg!(r.function(
        "gamepad",
        "family",
        &[Type::Int],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let pad = int(a, 0)?;
            let name = u32::try_from(pad)
                .ok()
                .and_then(|p| s.input.gamepad_name(p))
                .unwrap_or("");
            Ok(Value::str(ControllerFamily::from_device_name(name).name()))
        }
    ));
    Ok(())
}
