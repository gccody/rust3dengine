//! Spark bindings for gamepads (`gamepad.*`), input actions
//! (`input.action_*`, rebinding) and typed text (`input.text`,
//! `input.begin_text_input`).
//!
//! Edge queries (`*_pressed`, `*_released`, actions) answer from the layer
//! of the running hook: the frame layer in `on_update`, the fixed-step
//! layer in `on_fixed_update` and collision hooks (see
//! [`ember_core::input`]). Typed text belongs to the frame: in the fixed
//! layer `input.text()` is empty, because a frame runs zero to several
//! fixed steps and each would otherwise see (and append) the same text.

use ember_core::actions::{ActionSample, Binding, MAX_DEADZONE, four_way_vector, pressed_binding};
use ember_core::glam::Vec2;
use ember_core::input::{GamepadAxis, GamepadButton, InputState, MAX_GAMEPADS, apply_text_edits};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{float, int, string, unit};
use crate::gamepad::{MAX_RUMBLE_REQUESTS, MAX_RUMBLE_SECONDS, RumbleRequest};
use crate::state::GameState;
use crate::text_input::TextInputArea;

/// Longest string `input.edit_text` produces.
pub const MAX_EDIT_CHARS: i64 = 4096;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

fn pad(args: &[Value], i: usize) -> Result<u32, String> {
    let v = int(args, i)?;
    u32::try_from(v)
        .ok()
        .filter(|p| *p < MAX_GAMEPADS)
        .ok_or_else(|| {
            format!(
                "gamepad id must be 0-{}, got {v}",
                MAX_GAMEPADS.saturating_sub(1)
            )
        })
}

fn button(args: &[Value], i: usize) -> Result<GamepadButton, String> {
    let name = string(args, i)?;
    GamepadButton::from_name(name).ok_or_else(|| {
        let names: Vec<&str> = GamepadButton::ALL.iter().map(|b| b.name()).collect();
        format!(
            "unknown gamepad button `{name}` (expected one of {})",
            names.join(", ")
        )
    })
}

fn axis(args: &[Value], i: usize) -> Result<GamepadAxis, String> {
    let name = string(args, i)?;
    GamepadAxis::from_name(name).ok_or_else(|| {
        let names: Vec<&str> = GamepadAxis::ALL.iter().map(|a| a.name()).collect();
        format!(
            "unknown gamepad axis `{name}` (expected one of {})",
            names.join(", ")
        )
    })
}

fn action(s: &GameState, args: &[Value]) -> Result<ActionSample, String> {
    let name = string(args, 0)?;
    s.actions
        .sample(name, s.input.in_fixed_context())
        .map_err(|e| e.to_string())
}

/// `input.vector(neg_x, pos_x, neg_y, pos_y)`: the four actions named by
/// the first four arguments combined like Godot's `Input.get_vector`.
fn four_way(s: &GameState, args: &[Value], deadzone: f32) -> Result<Vec2, String> {
    let mut strength = [0.0; 4];
    for (i, v) in strength.iter_mut().enumerate() {
        *v = s
            .actions
            .sample(string(args, i)?, s.input.in_fixed_context())
            .map_err(|e| e.to_string())?
            .value;
    }
    let [neg_x, pos_x, neg_y, pos_y] = strength;
    Ok(four_way_vector(neg_x, pos_x, neg_y, pos_y, deadzone))
}

fn binding_list(bindings: &[Binding]) -> Value {
    Value::array(
        bindings
            .iter()
            .map(|b| Value::str(&b.to_string()))
            .collect(),
    )
}

fn stick(input: &InputState, pad: u32, which: &str) -> Result<Vec2, String> {
    let (x, y) = match which.to_ascii_lowercase().as_str() {
        "left" => (GamepadAxis::LeftX, GamepadAxis::LeftY),
        "right" => (GamepadAxis::RightX, GamepadAxis::RightY),
        other => {
            return Err(format!("unknown stick `{other}` (expected left or right)"));
        }
    };
    Ok(Vec2::new(
        input.gamepad_axis(pad, x),
        input.gamepad_axis(pad, y),
    ))
}

/// Registers the bindings.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    register_gamepad(r)?;
    register_actions(r)?;
    register_text(r)?;
    Ok(())
}

fn register_gamepad(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "gamepad",
        "connected",
        &[],
        Type::array(Type::Int),
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                s.input
                    .gamepads()
                    .into_iter()
                    .map(|p| Value::Int(i64::from(p)))
                    .collect(),
            ))
        }
    ));
    reg!(r.function(
        "gamepad",
        "is_connected",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(s.input.gamepad_connected(pad(a, 0)?))) }
    ));
    reg!(r.function(
        "gamepad",
        "just_connected",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(s.input.gamepad_just_connected(pad(a, 0)?)))
        }
    ));
    reg!(r.function(
        "gamepad",
        "just_disconnected",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(s.input.gamepad_just_disconnected(pad(a, 0)?)))
        }
    ));
    reg!(r.function(
        "gamepad",
        "name",
        &[Type::Int],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::str(s.input.gamepad_name(pad(a, 0)?).unwrap_or("")))
        }
    ));
    reg!(r.function(
        "gamepad",
        "button_down",
        &[Type::Int, Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(
                s.input.gamepad_button_down(pad(a, 0)?, button(a, 1)?),
            ))
        }
    ));
    reg!(r.function(
        "gamepad",
        "button_pressed",
        &[Type::Int, Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(
                s.input.gamepad_button_pressed(pad(a, 0)?, button(a, 1)?),
            ))
        }
    ));
    reg!(r.function(
        "gamepad",
        "button_released",
        &[Type::Int, Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(
                s.input.gamepad_button_released(pad(a, 0)?, button(a, 1)?),
            ))
        }
    ));
    reg!(r.function(
        "gamepad",
        "any_pressed",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(
                s.input.any_gamepad_button_pressed(button(a, 0)?),
            ))
        }
    ));
    reg!(r.function(
        "gamepad",
        "axis",
        &[Type::Int, Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Float(f64::from(
                s.input.gamepad_axis(pad(a, 0)?, axis(a, 1)?),
            )))
        }
    ));
    reg!(r.function(
        "gamepad",
        "stick",
        &[Type::Int, Type::Str, Type::Float],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let raw = stick(&s.input, pad(a, 0)?, string(a, 1)?)?;
            let dz = float(a, 2)?;
            if !(dz.is_finite() && (0.0..=f64::from(MAX_DEADZONE)).contains(&dz)) {
                return Err(format!(
                    "deadzone must be between 0 and {MAX_DEADZONE}, got {dz}"
                ));
            }
            Ok(Value::Vec2(ember_core::actions::radial_deadzone(
                raw, dz as f32,
            )))
        }
    ));
    reg!(r.function(
        "gamepad",
        "rumble",
        &[Type::Int, Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let pad = pad(a, 0)?;
            let strength = float(a, 1)?;
            let seconds = float(a, 2)?;
            if !strength.is_finite() || !seconds.is_finite() {
                return Err("rumble strength and duration must be finite".into());
            }
            if !(0.0..=MAX_RUMBLE_SECONDS).contains(&seconds) {
                return Err(format!(
                    "rumble duration must be 0-{MAX_RUMBLE_SECONDS} seconds, got {seconds}"
                ));
            }
            // Pads without force feedback (and hosts without gamepads)
            // ignore the request; disconnected pads are not an error.
            if s.input.gamepad_connected(pad) && s.rumble_requests.len() < MAX_RUMBLE_REQUESTS {
                s.rumble_requests.push(RumbleRequest {
                    pad,
                    strength: strength.clamp(0.0, 1.0) as f32,
                    seconds,
                });
            }
            unit()
        }
    ));
    Ok(())
}

fn register_actions(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "has_action",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(s.actions.map().get(string(a, 0)?).is_some()))
        }
    ));
    reg!(r.function(
        "input",
        "action_down",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(action(s, a)?.down)) }
    ));
    reg!(r.function(
        "input",
        "action_pressed",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(action(s, a)?.pressed)) }
    ));
    reg!(r.function(
        "input",
        "action_released",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(action(s, a)?.released)) }
    ));
    reg!(r.function(
        "input",
        "action_value",
        &[Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Float(f64::from(action(s, a)?.value))) }
    ));
    reg!(r.function(
        "input",
        "action_vector",
        &[Type::Str],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Vec2(action(s, a)?.vector)) }
    ));
    reg!(r.function(
        "input",
        "vector",
        &[Type::Str, Type::Str, Type::Str, Type::Str],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| Ok(Value::Vec2(four_way(s, a, 0.0)?))
    ));
    reg!(r.function(
        "input",
        "vector_deadzone",
        &[Type::Str, Type::Str, Type::Str, Type::Str, Type::Float],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let dz = float(a, 4)?;
            if !(dz.is_finite() && (0.0..=f64::from(MAX_DEADZONE)).contains(&dz)) {
                return Err(format!(
                    "deadzone must be between 0 and {MAX_DEADZONE}, got {dz}"
                ));
            }
            Ok(Value::Vec2(four_way(s, a, dz as f32)?))
        }
    ));
    reg!(r.function(
        "input",
        "action_bindings",
        &[Type::Str],
        Type::array(Type::Str),
        |s: &mut GameState, a: &[Value]| {
            let b = s
                .actions
                .bindings(string(a, 0)?)
                .map_err(|e| e.to_string())?;
            Ok(binding_list(b))
        }
    ));
    reg!(r.function(
        "input",
        "add_binding",
        &[Type::Str, Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let binding = Binding::parse(string(a, 1)?).map_err(|e| e.to_string())?;
            s.actions
                .add_binding(string(a, 0)?, binding)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "remove_binding",
        &[Type::Str, Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let index = int(a, 1)?;
            let index = usize::try_from(index)
                .map_err(|_| format!("binding index must be >= 0, got {index}"))?;
            s.actions
                .remove_binding(string(a, 0)?, index)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "clear_bindings",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            s.actions
                .clear_bindings(string(a, 0)?)
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "reset_bindings",
        &[],
        Type::Unit,
        |s: &mut GameState, _a: &[Value]| {
            s.actions.reset_bindings();
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "pressed_binding",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::str(
                &pressed_binding(&s.input)
                    .map(|b| b.to_string())
                    .unwrap_or_default(),
            ))
        }
    ));
    Ok(())
}

fn register_text(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "input",
        "text",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| {
            if script_text_hidden(s) {
                return Ok(Value::str(""));
            }
            Ok(Value::str(&s.input.text()))
        }
    ));
    reg!(r.function(
        "input",
        "edit_text",
        &[Type::Str, Type::Int],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let current = string(a, 0)?;
            let max = int(a, 1)?;
            if !(0..=MAX_EDIT_CHARS).contains(&max) {
                return Err(format!("max_chars must be 0-{MAX_EDIT_CHARS}, got {max}"));
            }
            let stream = if script_text_hidden(s) {
                ""
            } else {
                s.input.text_stream()
            };
            Ok(Value::str(&apply_text_edits(current, stream, max as usize)))
        }
    ));
    reg!(r.function(
        "input",
        "begin_text_input",
        &[Type::Float, Type::Float, Type::Float, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let mut v = [0.0f32; 4];
            for (i, slot) in v.iter_mut().enumerate() {
                let f = float(a, i)?;
                if !f.is_finite() || f.abs() > 1e6 {
                    return Err(format!("text input area must be finite pixels, got {f}"));
                }
                *slot = f as f32;
            }
            if v[2] < 0.0 || v[3] < 0.0 {
                return Err("text input area size must not be negative".into());
            }
            s.begin_text_input(TextInputArea {
                position: Vec2::new(v[0], v[1]),
                size: Vec2::new(v[2], v[3]),
            });
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "end_text_input",
        &[],
        Type::Unit,
        |s: &mut GameState, _a: &[Value]| {
            s.end_text_input();
            unit()
        }
    ));
    reg!(r.function(
        "input",
        "text_input_active",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Bool(crate::text_input::ime_request(s).allowed))
        }
    ));
    reg!(r.function(
        "input",
        "composition",
        &[],
        Type::Str,
        |s: &mut GameState, _a: &[Value]| {
            let text = if script_text_hidden(s) {
                ""
            } else {
                s.input.composition()
            };
            Ok(Value::str(text))
        }
    ));
    Ok(())
}

/// Typed text is not for scripts in the fixed-step layer (see the module
/// docs) or while a UI text field has the keyboard (text typed there is
/// not also typed into the game).
fn script_text_hidden(s: &GameState) -> bool {
    s.input.in_fixed_context() || s.ui_system.keyboard_captured()
}
