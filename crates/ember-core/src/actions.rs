//! Input actions: named, rebindable game inputs (`"jump"`, `"move"`).
//!
//! Gameplay code that asks "is Space down?" hard-wires one device and one
//! layout. Actions decouple the *intent* from the *input*: a project asset
//! (`input.ron` by default, see [`crate::project::ProjectManifest::input_actions`])
//! maps each action to any number of keys, mouse buttons, gamepad buttons,
//! gamepad axes and 2D composites, and scripts only ever ask about the
//! action. Every binding contributes at the same time (keyboard *and* every
//! connected gamepad), so local co-op-agnostic games work with whatever the
//! player picks up, and bindings can be changed at runtime for a controls
//! menu.
//!
//! ```ron
//! (
//!     version: 1,
//!     actions: {
//!         "jump": (bindings: [Key(Space), Button(South)]),
//!         "fire": (bindings: [Mouse(Left), Axis(axis: RightTrigger, half: Positive)], threshold: 0.4),
//!         "steer": (kind: Axis, bindings: [KeyAxis(negative: A, positive: D), Axis(axis: LeftX)]),
//!         "move": (kind: Vector, bindings: [Keys(up: W, down: S, left: A, right: D), Stick(stick: Left)]),
//!     },
//! )
//! ```
//!
//! ## Semantics
//!
//! * **Button** actions (the default) have a value in 0..1: the strongest
//!   binding (an axis binding contributes its deadzoned magnitude).
//! * **Axis** actions have a signed value in -1..1: the binding with the
//!   largest magnitude wins.
//! * **Vector** actions combine 2D bindings (`Keys`, `Stick`); the sum is
//!   clamped to length 1 and the value is its length.
//! * An action is *down* while its value's magnitude is at least its
//!   `threshold` (default 0.5). *Pressed*/*released* are the transitions of
//!   that state between two evaluations, so an analog trigger bound to a
//!   button action produces exactly one press when it crosses the threshold.
//!   A digital binding that was pressed and released between two
//!   evaluations (a quick tap) still reports pressed *and* released.
//! * Like raw input edges, action edges are tracked separately for rendered
//!   frames and fixed steps (see [`crate::input`]): [`ActionSet::update`] is
//!   called once per frame in the frame context and once per fixed step in
//!   the fixed context, and reads the matching layer.
//!
//! ## Deadzones
//!
//! Sticks rest slightly off-centre, so small deflections are ignored and the
//! remaining range is rescaled to start at 0 ([`axial_deadzone`]). A
//! **radial** deadzone ([`radial_deadzone`], the default for sticks) works on
//! the stick vector's length and keeps its direction, so diagonals stay
//! smooth; an **axial** one treats X and Y independently, which snaps small
//! diagonal deflections to the axes (useful for menus and grid movement).

use std::collections::BTreeMap;
use std::fmt;

use glam::Vec2;
use serde::{Deserialize, Serialize};

use crate::input::{GamepadAxis, GamepadButton, InputState, Key, MouseButton};

/// Default project path of the action map.
pub const DEFAULT_ACTIONS_PATH: &str = "input.ron";
/// The `version` written by this engine; files with a higher version are
/// rejected (they may use features this engine cannot honour).
pub const ACTIONS_FORMAT_VERSION: u32 = 1;
/// Most actions per map.
pub const MAX_ACTIONS: usize = 256;
/// Most bindings per action.
pub const MAX_BINDINGS: usize = 32;
/// Longest action name.
pub const MAX_ACTION_NAME: usize = 64;
/// Largest accepted deadzone (a larger one would leave no usable range).
pub const MAX_DEADZONE: f32 = 0.95;
/// Deadzone used when a binding does not specify one.
pub const DEFAULT_DEADZONE: f32 = 0.15;
/// Threshold used when an action does not specify one.
pub const DEFAULT_THRESHOLD: f32 = 0.5;
/// Longest accepted action-map file.
pub const MAX_ACTIONS_FILE: usize = 1 << 20;

/// Errors from loading, querying or editing input actions.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ActionsError {
    /// The file is not valid RON for the action-map schema.
    #[error("{line}:{col}: {message}")]
    Parse {
        /// 1-based line.
        line: usize,
        /// 1-based column.
        col: usize,
        /// What is wrong.
        message: String,
    },
    /// The file is newer than this engine.
    #[error(
        "unsupported input action format version {0} (this engine reads up to {ACTIONS_FORMAT_VERSION})"
    )]
    Version(u32),
    /// The file is too large to be an action map.
    #[error("input action file is larger than {MAX_ACTIONS_FILE} bytes")]
    TooLarge,
    /// An action definition is invalid.
    #[error("action `{action}`: {message}")]
    Invalid {
        /// Action name.
        action: String,
        /// What is wrong.
        message: String,
    },
    /// No action has this name.
    #[error("unknown input action `{0}`")]
    UnknownAction(String),
    /// A binding string could not be parsed.
    #[error("invalid binding `{text}`: {message}")]
    BadBinding {
        /// The rejected text.
        text: String,
        /// What is wrong.
        message: String,
    },
}

/// How an action combines its bindings (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionKind {
    /// On/off with a 0..1 value.
    #[default]
    Button,
    /// Signed -1..1 value.
    Axis,
    /// 2D vector of length <= 1.
    Vector,
}

/// Which part of an axis' range a binding reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AxisHalf {
    /// The whole signed range.
    #[default]
    Full,
    /// Only positive deflection, as 0..1.
    Positive,
    /// Only negative deflection, as 0..1.
    Negative,
}

/// Deadzone shape for 2D stick bindings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeadzoneMode {
    /// On the vector length (keeps direction; smooth diagonals).
    #[default]
    Radial,
    /// Per axis (snaps small diagonals to the axes).
    Axial,
}

/// A 2D gamepad control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stick {
    /// Left analog stick.
    #[default]
    Left,
    /// Right analog stick.
    Right,
    /// The d-pad buttons, as a digital stick.
    DPad,
}

fn default_deadzone() -> f32 {
    DEFAULT_DEADZONE
}

fn default_threshold() -> f32 {
    DEFAULT_THRESHOLD
}

/// One physical input bound to an action.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Binding {
    /// A keyboard key (1D, 0 or 1).
    Key(Key),
    /// A mouse button (1D, 0 or 1).
    Mouse(MouseButton),
    /// A button on any connected gamepad (1D, 0 or 1).
    Button(GamepadButton),
    /// A gamepad axis on any connected gamepad (1D).
    Axis {
        /// The axis.
        axis: GamepadAxis,
        /// Part of the range read.
        #[serde(default)]
        half: AxisHalf,
        /// Inner deadzone (0..0.95).
        #[serde(default = "default_deadzone")]
        deadzone: f32,
    },
    /// Two keys forming a -1..1 axis (1D).
    KeyAxis {
        /// Key for -1.
        negative: Key,
        /// Key for +1.
        positive: Key,
    },
    /// Four keys forming a 2D vector (+Y up), e.g. WASD.
    Keys {
        /// +Y.
        up: Key,
        /// -Y.
        down: Key,
        /// -X.
        left: Key,
        /// +X.
        right: Key,
    },
    /// A stick of any connected gamepad (2D, +Y up).
    Stick {
        /// Which stick.
        #[serde(default)]
        stick: Stick,
        /// Inner deadzone (0..0.95).
        #[serde(default = "default_deadzone")]
        deadzone: f32,
        /// Deadzone shape.
        #[serde(default)]
        mode: DeadzoneMode,
    },
}

impl Binding {
    /// Does the binding produce a 2D vector (`Keys`, `Stick`)?
    pub fn is_2d(&self) -> bool {
        matches!(self, Binding::Keys { .. } | Binding::Stick { .. })
    }

    fn check(&self) -> Result<(), String> {
        match self {
            Binding::Axis { deadzone, .. } | Binding::Stick { deadzone, .. }
                if !(deadzone.is_finite() && (0.0..=MAX_DEADZONE).contains(deadzone)) =>
            {
                Err(format!(
                    "deadzone must be between 0 and {MAX_DEADZONE}, got {deadzone}"
                ))
            }
            _ => Ok(()),
        }
    }

    /// Parses the compact text form used by scripts and RPC:
    ///
    /// | Text | Binding |
    /// |------|---------|
    /// | `key:Space` | [`Binding::Key`] |
    /// | `mouse:Left` or `mouse:0` | [`Binding::Mouse`] |
    /// | `button:South` | [`Binding::Button`] |
    /// | `axis:LeftX`, `axis:RightTrigger+`, `axis:LeftY-@0.2` | [`Binding::Axis`] (`+`/`-` half, `@` deadzone) |
    /// | `keyaxis:A,D` | [`Binding::KeyAxis`] (negative, positive) |
    /// | `keys:W,S,A,D` | [`Binding::Keys`] (up, down, left, right) |
    /// | `stick:Left`, `stick:Right@0.2`, `stick:Left@0.1:axial`, `stick:DPad` | [`Binding::Stick`] |
    pub fn parse(text: &str) -> Result<Binding, ActionsError> {
        let bad = |message: String| ActionsError::BadBinding {
            text: text.to_string(),
            message,
        };
        let (kind, rest) = text
            .split_once(':')
            .ok_or_else(|| bad("expected `kind:value`, e.g. `key:Space`".into()))?;
        let key = |name: &str| {
            Key::from_name(name.trim()).ok_or_else(|| bad(format!("unknown key `{}`", name.trim())))
        };
        let deadzone = |s: Option<&str>| -> Result<f32, ActionsError> {
            match s {
                None => Ok(DEFAULT_DEADZONE),
                Some(s) => s
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| bad(format!("invalid deadzone `{s}`"))),
            }
        };
        let binding = match kind.trim().to_ascii_lowercase().as_str() {
            "key" => Binding::Key(key(rest)?),
            "mouse" => {
                let r = rest.trim();
                let button = match r.parse::<i64>() {
                    Ok(i) => MouseButton::from_index(i),
                    Err(_) => MouseButton::ALL
                        .iter()
                        .copied()
                        .find(|b| format!("{b:?}").eq_ignore_ascii_case(r)),
                };
                Binding::Mouse(button.ok_or_else(|| bad(format!("unknown mouse button `{r}`")))?)
            }
            "button" => Binding::Button(
                GamepadButton::from_name(rest.trim())
                    .ok_or_else(|| bad(format!("unknown gamepad button `{}`", rest.trim())))?,
            ),
            "axis" => {
                let (spec, dz) = match rest.split_once('@') {
                    Some((a, d)) => (a.trim(), Some(d)),
                    None => (rest.trim(), None),
                };
                let (name, half) = if let Some(n) = spec.strip_suffix('+') {
                    (n, AxisHalf::Positive)
                } else if let Some(n) = spec.strip_suffix('-') {
                    (n, AxisHalf::Negative)
                } else {
                    (spec, AxisHalf::Full)
                };
                Binding::Axis {
                    axis: GamepadAxis::from_name(name)
                        .ok_or_else(|| bad(format!("unknown gamepad axis `{name}`")))?,
                    half,
                    deadzone: deadzone(dz)?,
                }
            }
            "keyaxis" => {
                let parts: Vec<&str> = rest.split(',').collect();
                if parts.len() != 2 {
                    return Err(bad("expected `keyaxis:negative,positive`".into()));
                }
                Binding::KeyAxis {
                    negative: key(parts[0])?,
                    positive: key(parts[1])?,
                }
            }
            "keys" => {
                let parts: Vec<&str> = rest.split(',').collect();
                if parts.len() != 4 {
                    return Err(bad("expected `keys:up,down,left,right`".into()));
                }
                Binding::Keys {
                    up: key(parts[0])?,
                    down: key(parts[1])?,
                    left: key(parts[2])?,
                    right: key(parts[3])?,
                }
            }
            "stick" => {
                let mut parts = rest.split('@');
                let name = parts.next().unwrap_or("").trim();
                let stick = match name.to_ascii_lowercase().as_str() {
                    "left" => Stick::Left,
                    "right" => Stick::Right,
                    "dpad" => Stick::DPad,
                    _ => return Err(bad(format!("unknown stick `{name}` (Left, Right, DPad)"))),
                };
                let (dz, mode) = match parts.next() {
                    None => (None, DeadzoneMode::Radial),
                    Some(tail) => match tail.split_once(':') {
                        None => (Some(tail), DeadzoneMode::Radial),
                        Some((d, m)) => {
                            let mode = match m.trim().to_ascii_lowercase().as_str() {
                                "radial" => DeadzoneMode::Radial,
                                "axial" => DeadzoneMode::Axial,
                                other => {
                                    return Err(bad(format!(
                                        "unknown deadzone mode `{other}` (radial, axial)"
                                    )));
                                }
                            };
                            (Some(d), mode)
                        }
                    },
                };
                if parts.next().is_some() {
                    return Err(bad("too many `@` parts".into()));
                }
                Binding::Stick {
                    stick,
                    deadzone: deadzone(dz)?,
                    mode,
                }
            }
            other => {
                return Err(bad(format!(
                    "unknown binding kind `{other}` (key, mouse, button, axis, keyaxis, keys, stick)"
                )));
            }
        };
        binding.check().map_err(bad)?;
        Ok(binding)
    }
}

impl fmt::Display for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Binding::Key(k) => write!(f, "key:{k}"),
            Binding::Mouse(b) => write!(f, "mouse:{b:?}"),
            Binding::Button(b) => write!(f, "button:{b}"),
            Binding::Axis {
                axis,
                half,
                deadzone,
            } => {
                let sign = match half {
                    AxisHalf::Full => "",
                    AxisHalf::Positive => "+",
                    AxisHalf::Negative => "-",
                };
                write!(f, "axis:{axis}{sign}@{deadzone}")
            }
            Binding::KeyAxis { negative, positive } => write!(f, "keyaxis:{negative},{positive}"),
            Binding::Keys {
                up,
                down,
                left,
                right,
            } => write!(f, "keys:{up},{down},{left},{right}"),
            Binding::Stick {
                stick,
                deadzone,
                mode,
            } => {
                let mode = match mode {
                    DeadzoneMode::Radial => "radial",
                    DeadzoneMode::Axial => "axial",
                };
                write!(f, "stick:{stick:?}@{deadzone}:{mode}")
            }
        }
    }
}

/// One action's definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionDef {
    /// How bindings combine.
    #[serde(default)]
    pub kind: ActionKind,
    /// Inputs that drive the action.
    #[serde(default)]
    pub bindings: Vec<Binding>,
    /// Magnitude at which the action counts as down (0 < t <= 1).
    #[serde(default = "default_threshold")]
    pub threshold: f32,
}

impl Default for ActionDef {
    fn default() -> Self {
        Self {
            kind: ActionKind::Button,
            bindings: Vec::new(),
            threshold: DEFAULT_THRESHOLD,
        }
    }
}

fn check_binding_for(kind: ActionKind, b: &Binding) -> Result<(), String> {
    b.check()?;
    match (kind, b.is_2d()) {
        (ActionKind::Vector, false) => Err(format!(
            "binding `{b}` is one-dimensional but the action is a Vector (use Keys or Stick)"
        )),
        (ActionKind::Button | ActionKind::Axis, true) => Err(format!(
            "binding `{b}` is two-dimensional; only Vector actions accept Keys and Stick"
        )),
        _ => Ok(()),
    }
}

fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_ACTION_NAME {
        return Err(format!("names must be 1-{MAX_ACTION_NAME} characters"));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err("names may only use ASCII letters, digits, `_`, `-` and `.`".into());
    }
    Ok(())
}

/// The on-disk document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionsFile {
    #[serde(default = "current_version")]
    version: u32,
    #[serde(default)]
    actions: BTreeMap<String, ActionDef>,
}

fn current_version() -> u32 {
    ACTIONS_FORMAT_VERSION
}

/// A validated set of action definitions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActionMap {
    actions: BTreeMap<String, ActionDef>,
}

impl ActionMap {
    /// An empty map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses and validates an action-map document. Syntax and schema errors
    /// carry the line and column; semantic errors name the action.
    pub fn from_ron(text: &str) -> Result<Self, ActionsError> {
        if text.len() > MAX_ACTIONS_FILE {
            return Err(ActionsError::TooLarge);
        }
        let file: ActionsFile = ron::from_str(text).map_err(|e| ActionsError::Parse {
            line: e.span.start.line,
            col: e.span.start.col,
            message: e.code.to_string(),
        })?;
        if file.version > ACTIONS_FORMAT_VERSION || file.version == 0 {
            return Err(ActionsError::Version(file.version));
        }
        let mut map = ActionMap::new();
        for (name, def) in file.actions {
            map.insert(&name, def)?;
        }
        Ok(map)
    }

    /// Serializes the map (the format [`ActionMap::from_ron`] reads).
    pub fn to_ron(&self) -> Result<String, ActionsError> {
        let file = ActionsFile {
            version: ACTIONS_FORMAT_VERSION,
            actions: self.actions.clone(),
        };
        ron::ser::to_string_pretty(&file, ron::ser::PrettyConfig::default()).map_err(|e| {
            ActionsError::Invalid {
                action: String::new(),
                message: e.to_string(),
            }
        })
    }

    /// Adds or replaces an action after validating it.
    pub fn insert(&mut self, name: &str, def: ActionDef) -> Result<(), ActionsError> {
        let invalid = |message: String| ActionsError::Invalid {
            action: name.to_string(),
            message,
        };
        check_name(name).map_err(invalid)?;
        if !self.actions.contains_key(name) && self.actions.len() >= MAX_ACTIONS {
            return Err(invalid(format!("at most {MAX_ACTIONS} actions")));
        }
        if !(def.threshold.is_finite() && def.threshold > 0.0 && def.threshold <= 1.0) {
            return Err(invalid(format!(
                "threshold must be in (0, 1], got {}",
                def.threshold
            )));
        }
        if def.bindings.len() > MAX_BINDINGS {
            return Err(invalid(format!("at most {MAX_BINDINGS} bindings")));
        }
        for (i, b) in def.bindings.iter().enumerate() {
            check_binding_for(def.kind, b).map_err(|m| invalid(format!("binding {i}: {m}")))?;
        }
        self.actions.insert(name.to_string(), def);
        Ok(())
    }

    /// The definition of an action.
    pub fn get(&self, name: &str) -> Option<&ActionDef> {
        self.actions.get(name)
    }

    /// Action names, sorted.
    pub fn names(&self) -> Vec<String> {
        self.actions.keys().cloned().collect()
    }

    /// Number of actions.
    pub fn len(&self) -> usize {
        self.actions.len()
    }

    /// Does the map define no action?
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

// ------------------------------------------------------------ deadzones

/// Applies an inner deadzone to one axis value: magnitudes up to `deadzone`
/// become 0 and the rest is rescaled to 0..1 (sign kept, result clamped to
/// -1..1). Non-finite input yields 0.
pub fn axial_deadzone(value: f32, deadzone: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    let dz = deadzone.clamp(0.0, MAX_DEADZONE);
    let a = value.abs();
    if a <= dz {
        0.0
    } else {
        value.signum() * ((a - dz) / (1.0 - dz)).min(1.0)
    }
}

/// Applies an inner deadzone to a stick vector by its length: vectors up to
/// `deadzone` long become zero, longer ones keep their direction with the
/// length rescaled to 0..1 (clamped to 1).
pub fn radial_deadzone(v: Vec2, deadzone: f32) -> Vec2 {
    if !v.is_finite() {
        return Vec2::ZERO;
    }
    let dz = deadzone.clamp(0.0, MAX_DEADZONE);
    let len = v.length();
    if len <= dz {
        Vec2::ZERO
    } else {
        v / len * ((len - dz) / (1.0 - dz)).min(1.0)
    }
}

/// Applies a 2D deadzone of the given shape; the result is at most 1 long.
pub fn stick_deadzone(v: Vec2, deadzone: f32, mode: DeadzoneMode) -> Vec2 {
    match mode {
        DeadzoneMode::Radial => radial_deadzone(v, deadzone),
        DeadzoneMode::Axial => clamp_length(Vec2::new(
            axial_deadzone(v.x, deadzone),
            axial_deadzone(v.y, deadzone),
        )),
    }
}

fn clamp_length(v: Vec2) -> Vec2 {
    let len = v.length();
    if len > 1.0 { v / len } else { v }
}

// ------------------------------------------------------------ evaluation

enum BindingValue {
    Scalar(f32),
    Vector(Vec2),
}

fn digital(down: bool) -> f32 {
    if down { 1.0 } else { 0.0 }
}

fn evaluate_binding(b: &Binding, input: &InputState) -> BindingValue {
    match *b {
        Binding::Key(k) => BindingValue::Scalar(digital(input.key_down(k))),
        Binding::Mouse(m) => BindingValue::Scalar(digital(input.mouse_down(m))),
        Binding::Button(button) => {
            BindingValue::Scalar(digital(input.any_gamepad_button_down(button)))
        }
        Binding::Axis {
            axis,
            half,
            deadzone,
        } => {
            let mut best = 0.0f32;
            for pad in input.gamepads() {
                let raw = input.gamepad_axis(pad, axis);
                let v = match half {
                    AxisHalf::Full => raw,
                    AxisHalf::Positive => raw.max(0.0),
                    AxisHalf::Negative => (-raw).max(0.0),
                };
                let v = axial_deadzone(v, deadzone);
                if v.abs() > best.abs() {
                    best = v;
                }
            }
            BindingValue::Scalar(best)
        }
        Binding::KeyAxis { negative, positive } => {
            BindingValue::Scalar(input.axis(negative, positive))
        }
        Binding::Keys {
            up,
            down,
            left,
            right,
        } => BindingValue::Vector(clamp_length(Vec2::new(
            input.axis(left, right),
            input.axis(down, up),
        ))),
        Binding::Stick {
            stick,
            deadzone,
            mode,
        } => {
            let mut best = Vec2::ZERO;
            for pad in input.gamepads() {
                let raw = match stick {
                    Stick::Left => Vec2::new(
                        input.gamepad_axis(pad, GamepadAxis::LeftX),
                        input.gamepad_axis(pad, GamepadAxis::LeftY),
                    ),
                    Stick::Right => Vec2::new(
                        input.gamepad_axis(pad, GamepadAxis::RightX),
                        input.gamepad_axis(pad, GamepadAxis::RightY),
                    ),
                    Stick::DPad => {
                        let b = |button| digital(input.gamepad_button_down(pad, button));
                        clamp_length(Vec2::new(
                            b(GamepadButton::DPadRight) - b(GamepadButton::DPadLeft),
                            b(GamepadButton::DPadUp) - b(GamepadButton::DPadDown),
                        ))
                    }
                };
                let v = if stick == Stick::DPad {
                    raw
                } else {
                    stick_deadzone(raw, deadzone, mode)
                };
                if v.length_squared() > best.length_squared() {
                    best = v;
                }
            }
            BindingValue::Vector(best)
        }
    }
}

/// Was any digital part of the binding pressed in the input's current edge
/// layer (detects taps shorter than one evaluation)?
fn binding_tapped(b: &Binding, input: &InputState) -> bool {
    match *b {
        Binding::Key(k) => input.key_pressed(k),
        Binding::Mouse(m) => input.mouse_pressed(m),
        Binding::Button(button) => input.any_gamepad_button_pressed(button),
        Binding::KeyAxis { negative, positive } => {
            input.key_pressed(negative) || input.key_pressed(positive)
        }
        Binding::Keys {
            up,
            down,
            left,
            right,
        } => [up, down, left, right]
            .into_iter()
            .any(|k| input.key_pressed(k)),
        Binding::Stick {
            stick: Stick::DPad, ..
        } => [
            GamepadButton::DPadUp,
            GamepadButton::DPadDown,
            GamepadButton::DPadLeft,
            GamepadButton::DPadRight,
        ]
        .into_iter()
        .any(|b| input.any_gamepad_button_pressed(b)),
        Binding::Axis { .. } | Binding::Stick { .. } => false,
    }
}

/// The state of one action at its last evaluation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionSample {
    /// Value magnitude is at or above the threshold.
    pub down: bool,
    /// Became down since the previous evaluation (or was tapped).
    pub pressed: bool,
    /// Stopped being down since the previous evaluation (or was tapped).
    pub released: bool,
    /// Button: 0..1; Axis: -1..1; Vector: length 0..1.
    pub value: f32,
    /// Vector actions: the vector; other kinds: `(value, 0)`.
    pub vector: Vec2,
}

/// Evaluates one action against the input (its current edge layer) given
/// whether it was down at the previous evaluation.
pub fn evaluate(def: &ActionDef, input: &InputState, was_down: bool) -> ActionSample {
    let mut scalar = 0.0f32;
    let mut vector = Vec2::ZERO;
    let mut tapped = false;
    for b in &def.bindings {
        tapped |= binding_tapped(b, input);
        match evaluate_binding(b, input) {
            BindingValue::Scalar(v) => {
                let v = if def.kind == ActionKind::Button {
                    v.abs()
                } else {
                    v
                };
                if v.abs() > scalar.abs() {
                    scalar = v;
                }
            }
            BindingValue::Vector(v) => vector += v,
        }
    }
    let (value, vector) = match def.kind {
        ActionKind::Vector => {
            let v = clamp_length(vector);
            (v.length(), v)
        }
        ActionKind::Button | ActionKind::Axis => (scalar, Vec2::new(scalar, 0.0)),
    };
    let down = value.abs() >= def.threshold;
    let pressed = !was_down && (down || tapped);
    let released = (was_down && !down) || (!was_down && tapped && !down);
    ActionSample {
        down,
        pressed,
        released,
        value,
        vector,
    }
}

/// The first input that went down in the input's current edge layer, as a
/// binding (keys first, then mouse buttons, then gamepad buttons) — for
/// "press a key" rebinding screens.
pub fn pressed_binding(input: &InputState) -> Option<Binding> {
    if let Some(k) = input.keys_pressed().first() {
        return Some(Binding::Key(*k));
    }
    if let Some(m) = MouseButton::ALL.iter().find(|m| input.mouse_pressed(**m)) {
        return Some(Binding::Mouse(*m));
    }
    input
        .gamepad_buttons_pressed()
        .first()
        .map(|(_, b)| Binding::Button(*b))
}

/// Runtime action state: the map (with runtime rebinding) and the last
/// sample of every action in the frame and fixed-step layers.
#[derive(Clone, Debug, Default)]
pub struct ActionSet {
    defaults: ActionMap,
    map: ActionMap,
    frame: BTreeMap<String, ActionSample>,
    fixed: BTreeMap<String, ActionSample>,
}

impl ActionSet {
    /// A set for `map` (also kept as the defaults for
    /// [`ActionSet::reset_bindings`]).
    pub fn new(map: ActionMap) -> Self {
        Self {
            defaults: map.clone(),
            map,
            frame: BTreeMap::new(),
            fixed: BTreeMap::new(),
        }
    }

    /// The current (possibly rebound) map.
    pub fn map(&self) -> &ActionMap {
        &self.map
    }

    /// Re-evaluates every action against `input`, in the input's current
    /// context: the frame layer normally, the fixed layer while
    /// [`InputState::in_fixed_context`].
    pub fn update(&mut self, input: &InputState) {
        let layer = if input.in_fixed_context() {
            &mut self.fixed
        } else {
            &mut self.frame
        };
        for (name, def) in &self.map.actions {
            let was_down = layer.get(name).is_some_and(|s| s.down);
            let sample = evaluate(def, input, was_down);
            match layer.get_mut(name) {
                Some(s) => *s = sample,
                None => {
                    layer.insert(name.clone(), sample);
                }
            }
        }
    }

    /// The last sample of an action in the frame (`fixed = false`) or fixed
    /// layer. Actions never evaluated yet are idle.
    pub fn sample(&self, name: &str, fixed: bool) -> Result<ActionSample, ActionsError> {
        if self.map.get(name).is_none() {
            return Err(ActionsError::UnknownAction(name.to_string()));
        }
        let layer = if fixed { &self.fixed } else { &self.frame };
        Ok(layer.get(name).copied().unwrap_or_default())
    }

    fn def_mut(&mut self, name: &str) -> Result<&mut ActionDef, ActionsError> {
        self.map
            .actions
            .get_mut(name)
            .ok_or_else(|| ActionsError::UnknownAction(name.to_string()))
    }

    /// The bindings of an action.
    pub fn bindings(&self, name: &str) -> Result<&[Binding], ActionsError> {
        self.map
            .get(name)
            .map(|d| d.bindings.as_slice())
            .ok_or_else(|| ActionsError::UnknownAction(name.to_string()))
    }

    /// Adds a binding to an action (validated against the action's kind).
    pub fn add_binding(&mut self, name: &str, binding: Binding) -> Result<(), ActionsError> {
        let def = self.def_mut(name)?;
        let invalid = |message: String| ActionsError::Invalid {
            action: name.to_string(),
            message,
        };
        check_binding_for(def.kind, &binding).map_err(invalid)?;
        if def.bindings.len() >= MAX_BINDINGS {
            return Err(invalid(format!("at most {MAX_BINDINGS} bindings")));
        }
        if !def.bindings.contains(&binding) {
            def.bindings.push(binding);
        }
        Ok(())
    }

    /// Removes the binding at `index`, returning it.
    pub fn remove_binding(&mut self, name: &str, index: usize) -> Result<Binding, ActionsError> {
        let def = self.def_mut(name)?;
        if index >= def.bindings.len() {
            return Err(ActionsError::Invalid {
                action: name.to_string(),
                message: format!(
                    "binding index {index} out of range (it has {})",
                    def.bindings.len()
                ),
            });
        }
        Ok(def.bindings.remove(index))
    }

    /// Removes every binding of an action.
    pub fn clear_bindings(&mut self, name: &str) -> Result<(), ActionsError> {
        self.def_mut(name)?.bindings.clear();
        Ok(())
    }

    /// Restores every action's bindings from the loaded asset.
    pub fn reset_bindings(&mut self) {
        self.map = self.defaults.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(text: &str) -> ActionSet {
        ActionSet::new(ActionMap::from_ron(text).unwrap())
    }

    const SAMPLE: &str = r#"(
        version: 1,
        actions: {
            "jump": (bindings: [Key(Space), Button(South)]),
            "fire": (bindings: [Mouse(Left), Axis(axis: RightTrigger, half: Positive, deadzone: 0.1)], threshold: 0.5),
            "steer": (kind: Axis, bindings: [KeyAxis(negative: A, positive: D), Axis(axis: LeftX, deadzone: 0.2)]),
            "move": (kind: Vector, bindings: [Keys(up: W, down: S, left: A, right: D), Stick(stick: Left)]),
            "menu": (kind: Vector, bindings: [Stick(stick: Left, deadzone: 0.3, mode: Axial), Stick(stick: DPad)]),
        },
    )"#;

    #[test]
    fn deadzone_math_axial() {
        assert_eq!(axial_deadzone(0.1, 0.2), 0.0);
        assert_eq!(axial_deadzone(-0.2, 0.2), 0.0);
        assert!((axial_deadzone(0.6, 0.2) - 0.5).abs() < 1e-6);
        assert!((axial_deadzone(-0.6, 0.2) + 0.5).abs() < 1e-6);
        assert_eq!(axial_deadzone(1.0, 0.2), 1.0);
        assert_eq!(axial_deadzone(1.5, 0.2), 1.0, "clamped");
        assert_eq!(axial_deadzone(f32::NAN, 0.2), 0.0);
        assert_eq!(axial_deadzone(0.5, 0.0), 0.5, "no deadzone is identity");
    }

    #[test]
    fn deadzone_math_radial_vs_axial() {
        // A diagonal deflection where each component alone is inside the
        // deadzone but the vector is outside it.
        let v = Vec2::new(0.25, 0.25);
        let radial = radial_deadzone(v, 0.3);
        assert!(radial.length() > 0.0, "radial keeps the diagonal");
        assert!(
            (radial.normalize() - v.normalize()).length() < 1e-5,
            "direction kept"
        );
        assert!((radial.length() - (v.length() - 0.3) / 0.7).abs() < 1e-5);
        assert_eq!(
            stick_deadzone(v, 0.3, DeadzoneMode::Axial),
            Vec2::ZERO,
            "axial drops it"
        );
        // Mostly horizontal: axial snaps to the axis, radial keeps a slope.
        let v = Vec2::new(0.9, 0.2);
        let axial = stick_deadzone(v, 0.3, DeadzoneMode::Axial);
        assert_eq!(axial.y, 0.0);
        assert!(axial.x > 0.8);
        assert!(stick_deadzone(v, 0.3, DeadzoneMode::Radial).y > 0.0);
        // Never longer than 1.
        assert!(stick_deadzone(Vec2::ONE, 0.1, DeadzoneMode::Axial).length() <= 1.0 + 1e-6);
        assert!(radial_deadzone(Vec2::splat(5.0), 0.1).length() <= 1.0 + 1e-6);
        assert_eq!(radial_deadzone(Vec2::new(f32::NAN, 0.0), 0.1), Vec2::ZERO);
        assert_eq!(radial_deadzone(Vec2::new(0.1, 0.0), 0.15), Vec2::ZERO);
    }

    #[test]
    fn keyboard_and_gamepad_union() {
        let mut a = set(SAMPLE);
        let mut input = InputState::new();
        let pad = input.connect_gamepad("pad").unwrap();
        a.update(&input);
        assert!(!a.sample("jump", false).unwrap().down);

        input.press_key(Key::Space);
        a.update(&input);
        let s = a.sample("jump", false).unwrap();
        assert!(s.down && s.pressed && s.value == 1.0);
        input.end_frame();

        // The pad joins while the key is held: still down, no second press.
        input
            .press_gamepad_button(pad, GamepadButton::South)
            .unwrap();
        a.update(&input);
        let s = a.sample("jump", false).unwrap();
        assert!(s.down && !s.pressed);
        input.end_frame();

        // Releasing one of two keeps the action down.
        input.release_key(Key::Space);
        a.update(&input);
        let s = a.sample("jump", false).unwrap();
        assert!(s.down && !s.released);
        input.end_frame();

        input
            .release_gamepad_button(pad, GamepadButton::South)
            .unwrap();
        a.update(&input);
        let s = a.sample("jump", false).unwrap();
        assert!(!s.down && s.released);

        // Axis actions: the strongest binding wins, sign kept.
        input
            .set_gamepad_axis(pad, GamepadAxis::LeftX, -0.6)
            .unwrap();
        input.press_key(Key::D);
        a.update(&input);
        assert_eq!(a.sample("steer", false).unwrap().value, 1.0);
        input.release_key(Key::D);
        a.update(&input);
        let v = a.sample("steer", false).unwrap().value;
        assert!((v - -0.5).abs() < 1e-5, "{v}");

        // Vector actions sum and clamp.
        input
            .set_gamepad_axis(pad, GamepadAxis::LeftX, 0.0)
            .unwrap();
        input
            .set_gamepad_axis(pad, GamepadAxis::LeftY, 1.0)
            .unwrap();
        input.press_key(Key::D);
        a.update(&input);
        let s = a.sample("move", false).unwrap();
        assert!((s.vector.length() - 1.0).abs() < 1e-5);
        assert!(s.vector.x > 0.5 && s.vector.y > 0.5);
        assert!(s.down);
    }

    #[test]
    fn keys_composite_normalizes_diagonals() {
        let mut a = set(SAMPLE);
        let mut input = InputState::new();
        input.press_key(Key::W);
        input.press_key(Key::A);
        a.update(&input);
        let v = a.sample("move", false).unwrap().vector;
        assert!((v.length() - 1.0).abs() < 1e-5);
        assert!(v.x < 0.0 && v.y > 0.0, "+Y is up: {v}");
    }

    #[test]
    fn axis_threshold_crossing_edges() {
        let mut a = set(SAMPLE);
        let mut input = InputState::new();
        let pad = input.connect_gamepad("pad").unwrap();
        let mut step = |input: &mut InputState, v: f32| {
            input
                .set_gamepad_axis(pad, GamepadAxis::RightTrigger, v)
                .unwrap();
            a.update(input);
            input.end_frame();
            a.sample("fire", false).unwrap()
        };
        let s = step(&mut input, 0.3);
        assert!(!s.down && !s.pressed, "below threshold");
        let s = step(&mut input, 0.8);
        assert!(s.down && s.pressed, "crossing up presses once");
        let s = step(&mut input, 0.9);
        assert!(s.down && !s.pressed, "staying above does not re-press");
        let s = step(&mut input, 0.6);
        assert!(s.down && !s.released);
        let s = step(&mut input, 0.2);
        assert!(!s.down && s.released, "crossing down releases once");
        let s = step(&mut input, 0.1);
        assert!(!s.released);
        // The deadzone makes rest noise read as exactly zero.
        let s = step(&mut input, 0.05);
        assert_eq!(s.value, 0.0);
    }

    #[test]
    fn fixed_layer_edges_once_per_step() {
        let mut a = set(SAMPLE);
        let mut input = InputState::new();
        input.press_key(Key::Space);
        // Frame N: on_update sees the press; no fixed step runs.
        a.update(&input);
        assert!(a.sample("jump", false).unwrap().pressed);
        input.end_frame();
        // Frame N+1 runs two fixed steps: only the first sees the press.
        a.update(&input);
        assert!(!a.sample("jump", false).unwrap().pressed);
        let mut fixed_presses = 0;
        for _ in 0..2 {
            input.set_fixed_context(true);
            a.update(&input);
            if a.sample("jump", true).unwrap().pressed {
                fixed_presses += 1;
            }
            assert!(a.sample("jump", true).unwrap().down);
            input.end_fixed_step();
            input.set_fixed_context(false);
        }
        assert_eq!(fixed_presses, 1);
        input.end_frame();

        // A tap that starts and ends between two fixed steps is still seen.
        input.release_key(Key::Space);
        input.set_fixed_context(true);
        a.update(&input);
        input.end_fixed_step();
        input.press_key(Key::Space);
        input.release_key(Key::Space);
        a.update(&input);
        let s = a.sample("jump", true).unwrap();
        assert!(s.pressed && s.released && !s.down, "{s:?}");
    }

    #[test]
    fn dpad_and_axial_menu_vector() {
        let mut a = set(SAMPLE);
        let mut input = InputState::new();
        let pad = input.connect_gamepad("pad").unwrap();
        input
            .press_gamepad_button(pad, GamepadButton::DPadLeft)
            .unwrap();
        a.update(&input);
        let s = a.sample("menu", false).unwrap();
        assert_eq!(s.vector, Vec2::new(-1.0, 0.0));
        assert!(s.pressed);
    }

    #[test]
    fn unknown_actions_are_errors() {
        let a = set(SAMPLE);
        assert_eq!(
            a.sample("nope", false),
            Err(ActionsError::UnknownAction("nope".into()))
        );
        assert!(a.bindings("nope").is_err());
    }

    #[test]
    fn malformed_files_report_locations() {
        let err = ActionMap::from_ron(
            "(\n  actions: {\n    \"jump\": (bindings: [Key(Spase)]),\n  },\n)",
        )
        .unwrap_err();
        match &err {
            ActionsError::Parse { line, message, .. } => {
                assert_eq!(*line, 3);
                assert!(message.contains("Spase"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        assert!(err.to_string().starts_with("3:"), "{err}");

        // Unknown fields are typos, not silently ignored.
        let err = ActionMap::from_ron("(actions: {\"a\": (bindigns: [])})").unwrap_err();
        assert!(matches!(err, ActionsError::Parse { line: 1, .. }), "{err}");
        // Truncated file.
        assert!(matches!(
            ActionMap::from_ron("(actions: {\"a\": (bindings: [Key(A)"),
            Err(ActionsError::Parse { .. })
        ));
        // Semantic errors name the action.
        let err = ActionMap::from_ron("(actions: {\"move\": (kind: Vector, bindings: [Key(W)])})")
            .unwrap_err();
        assert!(
            matches!(&err, ActionsError::Invalid { action, .. } if action == "move"),
            "{err}"
        );
        assert!(ActionMap::from_ron("(actions: {\"a\": (bindings: [Stick()])})").is_err());
        assert!(
            ActionMap::from_ron(
                "(actions: {\"a\": (bindings: [Axis(axis: LeftX, deadzone: 2.0)])})"
            )
            .is_err()
        );
        assert!(ActionMap::from_ron("(actions: {\"a\": (threshold: 0.0)})").is_err());
        assert!(ActionMap::from_ron("(actions: {\"a\": (threshold: NaN)})").is_err());
        assert!(ActionMap::from_ron("(actions: {\"bad name\": ()})").is_err());
        assert!(ActionMap::from_ron("(actions: {\"\": ()})").is_err());
        assert_eq!(
            ActionMap::from_ron("(version: 99)"),
            Err(ActionsError::Version(99))
        );
        assert_eq!(
            ActionMap::from_ron("(version: 0)"),
            Err(ActionsError::Version(0))
        );
        let huge = format!("({})", " ".repeat(MAX_ACTIONS_FILE));
        assert_eq!(ActionMap::from_ron(&huge), Err(ActionsError::TooLarge));
        // Empty document is a valid, empty map.
        assert!(ActionMap::from_ron("()").unwrap().is_empty());
    }

    #[test]
    fn ron_round_trip() {
        let map = ActionMap::from_ron(SAMPLE).unwrap();
        let again = ActionMap::from_ron(&map.to_ron().unwrap()).unwrap();
        assert_eq!(map, again);
        assert_eq!(map.names(), vec!["fire", "jump", "menu", "move", "steer"]);
        assert_eq!(map.len(), 5);
    }

    #[test]
    fn binding_text_round_trip() {
        for text in [
            "key:Space",
            "mouse:Left",
            "mouse:2",
            "button:A",
            "axis:LeftX",
            "axis:RightTrigger+",
            "axis:LeftY-@0.25",
            "keyaxis:Left,Right",
            "keys:W,S,A,D",
            "stick:Left",
            "stick:Right@0.2",
            "stick:Left@0.1:axial",
            "stick:DPad",
        ] {
            let b = Binding::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            let again = Binding::parse(&b.to_string()).unwrap();
            assert_eq!(b, again, "{text} -> {b}");
        }
        assert_eq!(
            Binding::parse("mouse:2").unwrap(),
            Binding::Mouse(MouseButton::Middle)
        );
        for bad in [
            "",
            "Space",
            "key:Nope",
            "mouse:9",
            "button:Z",
            "axis:Up",
            "axis:LeftX@x",
            "axis:LeftX@1.5",
            "keyaxis:A",
            "keys:W,S,A",
            "stick:Middle",
            "stick:Left@0.1:round",
            "stick:Left@0.1@0.2",
            "wheel:up",
        ] {
            assert!(Binding::parse(bad).is_err(), "{bad} should fail");
        }
    }

    #[test]
    fn runtime_rebinding() {
        let mut a = set(SAMPLE);
        let mut input = InputState::new();
        a.clear_bindings("jump").unwrap();
        a.add_binding("jump", Binding::parse("key:J").unwrap())
            .unwrap();
        a.add_binding("jump", Binding::parse("key:J").unwrap())
            .unwrap();
        assert_eq!(a.bindings("jump").unwrap().len(), 1, "duplicates ignored");
        assert!(
            a.add_binding("jump", Binding::parse("stick:Left").unwrap())
                .is_err()
        );
        assert!(
            a.add_binding("move", Binding::parse("key:Q").unwrap())
                .is_err()
        );
        assert!(
            a.add_binding("nope", Binding::parse("key:Q").unwrap())
                .is_err()
        );
        input.press_key(Key::Space);
        a.update(&input);
        assert!(!a.sample("jump", false).unwrap().down, "old key unbound");
        input.press_key(Key::J);
        a.update(&input);
        assert!(a.sample("jump", false).unwrap().down);
        assert_eq!(a.remove_binding("jump", 0).unwrap(), Binding::Key(Key::J));
        assert!(a.remove_binding("jump", 0).is_err());
        a.reset_bindings();
        assert_eq!(a.bindings("jump").unwrap().len(), 2);
        for _ in 0..MAX_BINDINGS - 2 {
            // Distinct bindings until the cap.
            let n = a.bindings("jump").unwrap().len();
            let k = Key::ALL[n];
            a.add_binding("jump", Binding::Key(k)).unwrap();
        }
        assert!(a.add_binding("jump", Binding::Key(Key::Grave)).is_err());
    }

    #[test]
    fn pressed_binding_for_rebind_screens() {
        let mut input = InputState::new();
        assert_eq!(pressed_binding(&input), None);
        let pad = input.connect_gamepad("p").unwrap();
        input
            .press_gamepad_button(pad, GamepadButton::North)
            .unwrap();
        assert_eq!(
            pressed_binding(&input),
            Some(Binding::Button(GamepadButton::North))
        );
        input.press_mouse(MouseButton::Right);
        assert_eq!(
            pressed_binding(&input),
            Some(Binding::Mouse(MouseButton::Right))
        );
        input.press_key(Key::Z);
        input.press_key(Key::B);
        assert_eq!(pressed_binding(&input), Some(Binding::Key(Key::B)));
    }
}
