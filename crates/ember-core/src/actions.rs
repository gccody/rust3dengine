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
//!     contexts: {
//!         "menu": (priority: 10, enabled: false),
//!     },
//!     actions: {
//!         "jump": (bindings: [Key(Space), Button(South)]),
//!         "charge": (bindings: [Key(E)], interaction: Hold(time: 0.6)),
//!         "save": (bindings: [Chord(modifier: Control, key: S)]),
//!         "fire": (bindings: [Mouse(Left), Axis(axis: RightTrigger, half: Positive)], threshold: 0.4),
//!         "steer": (kind: Axis, bindings: [KeyAxis(negative: A, positive: D), Axis(axis: LeftX)]),
//!         "look": (kind: Vector, bindings: [Stick(stick: Right, modifiers: (invert_y: true, sensitivity: 1.5, curve: 2.0))]),
//!         "move": (kind: Vector, bindings: [Keys(up: W, down: S, left: A, right: D), Stick(stick: Left)]),
//!         "back": (context: "menu", bindings: [Key(Escape), Button(East)]),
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
//!   evaluations (a quick tap) still reports pressed *and* released, and so
//!   does a held key that was released and pressed again between two
//!   evaluations (a fast re-press on a slow frame): every physical press
//!   that made the action go up and down again is a press of the action.
//!   Pressing a second binding while another one already holds the action
//!   down is *not* a new press (one press for the union of bindings).
//! * Like raw input edges, action edges are tracked separately for rendered
//!   frames and fixed steps (see [`crate::input`]): [`ActionSet::update`] is
//!   called once per frame in the frame context and once per fixed step in
//!   the fixed context, and reads the matching layer.
//! * When what an action depends on changes — its definition (bindings,
//!   threshold, ...), or the inputs its context may use among those it is
//!   bound to (a context enabled, disabled or re-prioritized above it) —
//!   its next evaluation is *re-baselined*: controls that were already held
//!   at the last evaluation before the change make the action down but do
//!   not fire a press (binding the key the player is holding on a "press a
//!   key" screen, or closing a menu with the key that also opens it, never
//!   fires the action by accident). Controls first pressed after the change
//!   are ordinary presses (analog inputs, whose history is not tracked,
//!   count as held in that evaluation), and actions whose definition and
//!   relevant mask did not change are not affected at all. Releases are
//!   still reported, but a release caused by the change is not a `Tap`. A
//!   control held before the change that is released and pressed again
//!   after it (also within the frame of the change) is a new press: the
//!   input's press serials ([`InputState::key_press_serial`]) tell such a
//!   bounce from a press that happened before the change.
//! * A `Chord` fires only when its key goes down while the modifier is
//!   already held; holding the key and then pressing the modifier does not
//!   fire it.
//!
//! ## Interactions
//!
//! An action's `interaction` decides when it *triggers*
//! ([`ActionSample::triggered`]): `Press` (the default) on every press,
//! `Hold(time)` once it has been held for `time` seconds, `Tap(max_time)`
//! when it is released within `max_time` seconds of being pressed, and
//! `DoubleTap(max_gap)` on a press that follows the previous press within
//! `max_gap` seconds. `down`/`pressed`/`released` keep their plain meaning
//! whatever the interaction, and [`ActionSample::hold_time`] reports how
//! long the action has been down.
//!
//! ## Contexts
//!
//! Actions can belong to a named *context* (Unity's action maps, Unreal's
//! mapping contexts): `"menu"`, `"vehicle"`, `"gameplay"`. A disabled
//! context's actions read as up (an action that was down reports its
//! release). Enabled contexts have a priority; a context that `consume`s
//! (the default) hides every input its actions are bound to from contexts
//! of lower priority, so a menu bound to Escape and Enter takes those keys
//! away from gameplay while it is open. Actions without a context belong to
//! the always-enabled default context (priority 0).
//!
//! ## Local players
//!
//! The actions above merge every device, which suits single-player games.
//! For local co-op, [`ActionSet::add_player`] creates *players* (up to
//! [`MAX_PLAYERS`]) and [`ActionSet::assign_device`] gives each its own
//! [`Device`]s (the keyboard and mouse together, or a gamepad); a player's
//! instance of an action ([`ActionSet::player_sample`]) reads only the
//! devices it owns, with the same bindings, contexts and interactions as
//! the merged one, which keeps working unchanged. With
//! [`ActionSet::set_joining`] on, an unassigned device that presses a
//! button (or the join action) becomes a new player by itself; the joining
//! press is not a press of the new player's actions. A disconnected
//! gamepad stays assigned, so its player continues when it reconnects
//! (under the lowest free id, usually its old one). Contexts are shared,
//! except where a player overrides one ([`ActionSet::set_player_context`]):
//! a player who opens their own menu in split-screen enables the menu
//! context for themselves, and the others keep playing.
//!
//! ## Modifiers and the input buffer
//!
//! `Axis` and `Stick` bindings take [`Modifiers`] (invert, sensitivity,
//! response curve) for options menus and per-binding feel. The *input
//! buffer* remembers each action's latest press per layer for a while
//! ([`ActionSet::buffered`], [`ActionSet::consume`]): a jump pressed a few
//! frames before landing still jumps when the game checks it on landing.
//!
//! ## Deadzones
//!
//! Sticks rest slightly off-centre, so small deflections are ignored and the
//! remaining range is rescaled to start at 0 ([`axial_deadzone`]). A
//! **radial** deadzone ([`radial_deadzone`], the default for sticks) works on
//! the stick vector's length and keeps its direction, so diagonals stay
//! smooth; an **axial** one treats X and Y independently, which snaps small
//! diagonal deflections to the axes (useful for menus and grid movement).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use glam::Vec2;
use serde::de::{self, Deserializer, MapAccess, Visitor};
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
/// Most contexts per map.
pub const MAX_CONTEXTS: usize = 32;
/// Longest action or context name.
pub const MAX_ACTION_NAME: usize = 64;
/// Largest accepted deadzone (a larger one would leave no usable range).
pub const MAX_DEADZONE: f32 = 0.95;
/// Deadzone used when a binding does not specify one.
pub const DEFAULT_DEADZONE: f32 = 0.15;
/// Threshold used when an action does not specify one.
pub const DEFAULT_THRESHOLD: f32 = 0.5;
/// Longest accepted action-map file (and binding-override document).
pub const MAX_ACTIONS_FILE: usize = 1 << 20;
/// Longest time accepted by an interaction, in seconds.
pub const MAX_INTERACTION_TIME: f32 = 10.0;
/// Largest context priority magnitude.
pub const MAX_CONTEXT_PRIORITY: i32 = 1000;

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
    /// A context definition is invalid.
    #[error("context `{context}`: {message}")]
    InvalidContext {
        /// Context name.
        context: String,
        /// What is wrong.
        message: String,
    },
    /// No action has this name.
    #[error("unknown input action `{0}`")]
    UnknownAction(String),
    /// No context has this name.
    #[error("unknown input context `{0}`")]
    UnknownContext(String),
    /// No local player has this id.
    #[error("unknown player {0}")]
    UnknownPlayer(u32),
    /// Every player slot is in use.
    #[error("at most {MAX_PLAYERS} local players")]
    TooManyPlayers,
    /// A device string could not be parsed.
    #[error("invalid device `{text}`: {message}")]
    BadDevice {
        /// The rejected text.
        text: String,
        /// What is wrong.
        message: String,
    },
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

impl ActionKind {
    /// Lowercase name (`button`, `axis`, `vector`), as used over RPC.
    pub fn name(self) -> &'static str {
        match self {
            ActionKind::Button => "button",
            ActionKind::Axis => "axis",
            ActionKind::Vector => "vector",
        }
    }

    /// Parses a name (case-insensitive).
    pub fn from_name(name: &str) -> Option<ActionKind> {
        match name.to_ascii_lowercase().as_str() {
            "button" => Some(ActionKind::Button),
            "axis" => Some(ActionKind::Axis),
            "vector" => Some(ActionKind::Vector),
            _ => None,
        }
    }
}

/// Which part of an axis' range a binding reads.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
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

fn one() -> f32 {
    1.0
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_one(v: &f32) -> bool {
    *v == 1.0
}

/// Per-binding shaping of an analog input (`Axis` and `Stick` bindings),
/// applied after the deadzone: the response `curve` bends the deflection
/// (`|v|^curve`, keeping the sign or the stick's direction; above 1 gives
/// finer control near the centre), `sensitivity` scales it (the result is
/// clamped to the action's range again, so above 1 reaches full deflection
/// sooner), then `invert_x`/`invert_y` flip it. An options menu's "invert
/// look" or "stick sensitivity" is a change of these fields (see
/// [`ActionSet::set_modifiers`]), saved with the rest of the player's
/// rebinding.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Modifiers {
    /// Negates an `Axis` binding's value, or a stick's X.
    #[serde(default, skip_serializing_if = "is_false")]
    pub invert_x: bool,
    /// Negates a stick's Y (sticks only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub invert_y: bool,
    /// Scale applied after the curve (0 < s <= 10).
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub sensitivity: f32,
    /// Response-curve exponent (0.2..=5; 1 is linear).
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub curve: f32,
}

impl Default for Modifiers {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Largest accepted [`Modifiers::sensitivity`].
pub const MAX_SENSITIVITY: f32 = 10.0;
/// Accepted range of [`Modifiers::curve`].
pub const CURVE_RANGE: (f32, f32) = (0.2, 5.0);

impl Modifiers {
    /// No change.
    pub const IDENTITY: Modifiers = Modifiers {
        invert_x: false,
        invert_y: false,
        sensitivity: 1.0,
        curve: 1.0,
    };

    /// Does it leave the input unchanged?
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }

    fn check(&self, two_d: bool) -> Result<(), String> {
        if !(self.sensitivity.is_finite()
            && self.sensitivity > 0.0
            && self.sensitivity <= MAX_SENSITIVITY)
        {
            return Err(format!(
                "sensitivity must be in (0, {MAX_SENSITIVITY}], got {}",
                self.sensitivity
            ));
        }
        let (lo, hi) = CURVE_RANGE;
        if !(self.curve.is_finite() && (lo..=hi).contains(&self.curve)) {
            return Err(format!(
                "curve must be between {lo} and {hi}, got {}",
                self.curve
            ));
        }
        if self.invert_y && !two_d {
            return Err("invert_y only applies to sticks (use invert_x)".into());
        }
        Ok(())
    }

    /// Shapes a one-dimensional value (the result stays in -1..1).
    pub fn apply_1d(&self, v: f32) -> f32 {
        if !v.is_finite() {
            return 0.0;
        }
        let v = v.signum() * v.abs().powf(self.curve);
        let v = (v * self.sensitivity).clamp(-1.0, 1.0);
        if self.invert_x { -v } else { v }
    }

    /// Shapes a stick vector (the result is at most 1 long).
    pub fn apply_2d(&self, v: Vec2) -> Vec2 {
        if !v.is_finite() {
            return Vec2::ZERO;
        }
        let len = v.length();
        let mut v = if len > 0.0 {
            v / len * len.powf(self.curve)
        } else {
            Vec2::ZERO
        };
        v = clamp_length(v * self.sensitivity);
        if self.invert_x {
            v.x = -v.x;
        }
        if self.invert_y {
            v.y = -v.y;
        }
        v
    }

    /// Parses one `~` suffix of the binding text form (see
    /// [`Binding::parse`]).
    fn parse_token(&mut self, token: &str, two_d: bool) -> Result<(), String> {
        let token = token.trim();
        let number = |v: &str| {
            v.trim()
                .parse::<f32>()
                .map_err(|_| format!("invalid number `{}` in `~{token}`", v.trim()))
        };
        match token.split_once('=') {
            Some((k, v)) => match k.trim().to_ascii_lowercase().as_str() {
                "sens" | "sensitivity" => self.sensitivity = number(v)?,
                "curve" => self.curve = number(v)?,
                other => return Err(format!("unknown modifier `{other}` (sens, curve)")),
            },
            None => match token.to_ascii_lowercase().as_str() {
                "invert" => {
                    self.invert_x = true;
                    self.invert_y = two_d;
                }
                "invert_x" if two_d => self.invert_x = true,
                "invert_y" if two_d => self.invert_y = true,
                other => {
                    return Err(format!(
                        "unknown modifier `{other}` ({})",
                        if two_d {
                            "invert, invert_x, invert_y, sens=, curve="
                        } else {
                            "invert, sens=, curve="
                        }
                    ));
                }
            },
        }
        Ok(())
    }

    /// The `~` suffixes of the text form (empty for the identity).
    fn suffix(&self, two_d: bool) -> String {
        let mut out = String::new();
        match (self.invert_x, self.invert_y) {
            (true, true) => out.push_str("~invert"),
            (true, false) if !two_d => out.push_str("~invert"),
            (true, false) => out.push_str("~invert_x"),
            (false, true) => out.push_str("~invert_y"),
            (false, false) => {}
        }
        if self.sensitivity != 1.0 {
            out.push_str(&format!("~sens={}", self.sensitivity));
        }
        if self.curve != 1.0 {
            out.push_str(&format!("~curve={}", self.curve));
        }
        out
    }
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
        /// Invert, sensitivity and response curve.
        #[serde(default, skip_serializing_if = "Modifiers::is_identity")]
        modifiers: Modifiers,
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
        /// Invert, sensitivity and response curve.
        #[serde(default, skip_serializing_if = "Modifiers::is_identity")]
        modifiers: Modifiers,
    },
    /// A key that counts only while a modifier key is held (`Ctrl+S`; 1D,
    /// 0 or 1). It presses when `key` goes down while `modifier` is held.
    Chord {
        /// The key that must already be held (e.g. `Control`).
        modifier: Key,
        /// The key that triggers.
        key: Key,
    },
}

/// One physical input a binding reads (see [`Binding::inputs`]), used for
/// conflict detection and context consumption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PhysicalInput {
    /// A keyboard key.
    Key(Key),
    /// A mouse button.
    Mouse(MouseButton),
    /// A gamepad button (on any pad).
    Button(GamepadButton),
    /// A gamepad axis (on any pad), or one direction of it.
    Axis(GamepadAxis, AxisHalf),
}

impl PhysicalInput {
    /// Do two inputs share a physical control? Axis halves overlap the full
    /// axis but not the opposite half.
    pub fn overlaps(&self, other: &PhysicalInput) -> bool {
        match (self, other) {
            (PhysicalInput::Axis(a, ha), PhysicalInput::Axis(b, hb)) => {
                a == b && (ha == hb || *ha == AxisHalf::Full || *hb == AxisHalf::Full)
            }
            _ => self == other,
        }
    }
}

const DPAD: [GamepadButton; 4] = [
    GamepadButton::DPadUp,
    GamepadButton::DPadDown,
    GamepadButton::DPadLeft,
    GamepadButton::DPadRight,
];

impl Binding {
    /// Does the binding produce a 2D vector (`Keys`, `Stick`)?
    pub fn is_2d(&self) -> bool {
        matches!(self, Binding::Keys { .. } | Binding::Stick { .. })
    }

    /// Every physical input the binding reads: the keys inside composites
    /// (`keys:W,S,A,D` reads W, S, A and D), both axes of a stick, the four
    /// d-pad buttons of `stick:DPad`, both keys of a chord.
    pub fn inputs(&self) -> Vec<PhysicalInput> {
        use PhysicalInput as P;
        match *self {
            Binding::Key(k) => vec![P::Key(k)],
            Binding::Mouse(m) => vec![P::Mouse(m)],
            Binding::Button(b) => vec![P::Button(b)],
            Binding::Axis { axis, half, .. } => vec![P::Axis(axis, half)],
            Binding::KeyAxis { negative, positive } => vec![P::Key(negative), P::Key(positive)],
            Binding::Keys {
                up,
                down,
                left,
                right,
            } => vec![P::Key(up), P::Key(down), P::Key(left), P::Key(right)],
            Binding::Stick { stick, .. } => match stick {
                Stick::Left => vec![
                    P::Axis(GamepadAxis::LeftX, AxisHalf::Full),
                    P::Axis(GamepadAxis::LeftY, AxisHalf::Full),
                ],
                Stick::Right => vec![
                    P::Axis(GamepadAxis::RightX, AxisHalf::Full),
                    P::Axis(GamepadAxis::RightY, AxisHalf::Full),
                ],
                Stick::DPad => DPAD.iter().map(|b| P::Button(*b)).collect(),
            },
            Binding::Chord { modifier, key } => vec![P::Key(modifier), P::Key(key)],
        }
    }

    /// Do the two bindings read any physical input in common (see
    /// [`Binding::inputs`])? `key:W` conflicts with `keys:W,S,A,D`,
    /// `axis:LeftX+` with `stick:Left` but not with `axis:LeftX-`.
    pub fn conflicts_with(&self, other: &Binding) -> bool {
        let theirs = other.inputs();
        self.inputs()
            .iter()
            .any(|a| theirs.iter().any(|b| a.overlaps(b)))
    }

    /// The analog modifiers of an `Axis` or `Stick` binding (`None` for
    /// other kinds, which have none).
    pub fn modifiers(&self) -> Option<Modifiers> {
        match *self {
            Binding::Axis { modifiers, .. } | Binding::Stick { modifiers, .. } => Some(modifiers),
            _ => None,
        }
    }

    /// The binding with other analog modifiers (unchanged for kinds without
    /// modifiers, see [`Binding::modifiers`]).
    pub fn with_modifiers(mut self, new: Modifiers) -> Binding {
        if let Binding::Axis { modifiers, .. } | Binding::Stick { modifiers, .. } = &mut self {
            *modifiers = new;
        }
        self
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
            Binding::Axis { modifiers, .. } => modifiers.check(false),
            Binding::Stick { modifiers, .. } => modifiers.check(true),
            Binding::Chord { modifier, key } if modifier == key => {
                Err(format!("a chord needs two different keys, got {key}+{key}"))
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
    /// | `chord:Control+S` | [`Binding::Chord`] (modifier, key) |
    ///
    /// `Axis` and `Stick` bindings take [`Modifiers`] as `~` suffixes:
    /// `~invert` (an axis, or both stick axes), `~invert_x`, `~invert_y`,
    /// `~sens=1.5` and `~curve=2`, e.g. `stick:Right@0.1~invert_y~sens=2`.
    pub fn parse(text: &str) -> Result<Binding, ActionsError> {
        let bad = |message: String| ActionsError::BadBinding {
            text: text.to_string(),
            message,
        };
        let mut sections = text.split('~');
        let base = sections.next().unwrap_or("");
        let binding = Self::parse_base(base).map_err(|e| match e {
            ActionsError::BadBinding { message, .. } => bad(message),
            other => other,
        })?;
        let mut modifiers = Modifiers::IDENTITY;
        let mut any = false;
        for token in sections {
            let two_d = match binding {
                Binding::Axis { .. } => false,
                Binding::Stick { .. } => true,
                _ => {
                    return Err(bad("only axis and stick bindings take `~` modifiers".into()));
                }
            };
            modifiers.parse_token(token, two_d).map_err(bad)?;
            any = true;
        }
        let binding = if any {
            binding.with_modifiers(modifiers)
        } else {
            binding
        };
        binding.check().map_err(bad)?;
        Ok(binding)
    }

    fn parse_base(text: &str) -> Result<Binding, ActionsError> {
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
                    modifiers: Modifiers::IDENTITY,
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
                    modifiers: Modifiers::IDENTITY,
                }
            }
            "chord" => {
                let (modifier, k) = rest.split_once('+').ok_or_else(|| {
                    bad("expected `chord:modifier+key`, e.g. `chord:Control+S`".into())
                })?;
                Binding::Chord {
                    modifier: key(modifier)?,
                    key: key(k)?,
                }
            }
            other => {
                return Err(bad(format!(
                    "unknown binding kind `{other}` (key, mouse, button, axis, keyaxis, keys, stick, chord)"
                )));
            }
        };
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
                modifiers,
            } => {
                let sign = match half {
                    AxisHalf::Full => "",
                    AxisHalf::Positive => "+",
                    AxisHalf::Negative => "-",
                };
                write!(f, "axis:{axis}{sign}@{deadzone}{}", modifiers.suffix(false))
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
                modifiers,
            } => {
                let mode = match mode {
                    DeadzoneMode::Radial => "radial",
                    DeadzoneMode::Axial => "axial",
                };
                write!(
                    f,
                    "stick:{stick:?}@{deadzone}:{mode}{}",
                    modifiers.suffix(true)
                )
            }
            Binding::Chord { modifier, key } => write!(f, "chord:{modifier}+{key}"),
        }
    }
}

/// When an action *triggers* (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Interaction {
    /// Triggers on every press.
    #[default]
    Press,
    /// Triggers once the action has been held for `time` seconds.
    Hold {
        /// Seconds (0 < time <= 10).
        time: f32,
    },
    /// Triggers on release if the action was held at most `max_time`
    /// seconds.
    Tap {
        /// Seconds (0 < max_time <= 10).
        max_time: f32,
    },
    /// Triggers on a press at most `max_gap` seconds after the previous
    /// press (a third quick press starts a new pair).
    DoubleTap {
        /// Seconds (0 < max_gap <= 10).
        max_gap: f32,
    },
}

impl Interaction {
    fn is_press(&self) -> bool {
        *self == Interaction::Press
    }

    /// Parses the text form used over RPC and in the editor: `press`,
    /// `hold:0.5`, `tap:0.2` or `double_tap:0.3` (seconds, validated).
    pub fn parse(text: &str) -> Result<Interaction, ActionsError> {
        let bad = |message: String| ActionsError::Invalid {
            action: String::new(),
            message: format!("interaction `{text}`: {message}"),
        };
        let t = text.trim().to_ascii_lowercase();
        let (kind, time) = match t.split_once(':') {
            Some((k, v)) => (
                k.trim().to_string(),
                Some(
                    v.trim()
                        .parse::<f32>()
                        .map_err(|_| bad("the time must be a number".into()))?,
                ),
            ),
            None => (t.clone(), None),
        };
        let interaction = match (kind.as_str(), time) {
            ("press", None) => Interaction::Press,
            ("hold", Some(time)) => Interaction::Hold { time },
            ("tap", Some(max_time)) => Interaction::Tap { max_time },
            ("double_tap" | "doubletap", Some(max_gap)) => Interaction::DoubleTap { max_gap },
            _ => {
                return Err(bad(
                    "expected press, hold:SECONDS, tap:SECONDS or double_tap:SECONDS".into(),
                ));
            }
        };
        interaction.check().map_err(bad)?;
        Ok(interaction)
    }

    fn check(&self) -> Result<(), String> {
        let (name, t) = match *self {
            Interaction::Press => return Ok(()),
            Interaction::Hold { time } => ("Hold time", time),
            Interaction::Tap { max_time } => ("Tap max_time", max_time),
            Interaction::DoubleTap { max_gap } => ("DoubleTap max_gap", max_gap),
        };
        if t.is_finite() && t > 0.0 && t <= MAX_INTERACTION_TIME {
            Ok(())
        } else {
            Err(format!(
                "{name} must be in (0, {MAX_INTERACTION_TIME}] seconds, got {t}"
            ))
        }
    }
}

impl fmt::Display for Interaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Interaction::Press => f.write_str("press"),
            Interaction::Hold { time } => write!(f, "hold:{time}"),
            Interaction::Tap { max_time } => write!(f, "tap:{max_time}"),
            Interaction::DoubleTap { max_gap } => write!(f, "double_tap:{max_gap}"),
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
    /// The context the action belongs to (`""`: the always-enabled default
    /// context).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub context: String,
    /// When the action triggers.
    #[serde(default, skip_serializing_if = "Interaction::is_press")]
    pub interaction: Interaction,
}

impl Default for ActionDef {
    fn default() -> Self {
        Self {
            kind: ActionKind::Button,
            bindings: Vec::new(),
            threshold: DEFAULT_THRESHOLD,
            context: String::new(),
            interaction: Interaction::Press,
        }
    }
}

fn yes() -> bool {
    true
}

/// One context's definition (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextDef {
    /// Higher priorities take precedence (-1000..=1000; the default context
    /// has 0).
    #[serde(default)]
    pub priority: i32,
    /// Is the context enabled when the game starts?
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Does the context hide its inputs from lower-priority contexts?
    #[serde(default = "yes")]
    pub consume: bool,
}

impl Default for ContextDef {
    fn default() -> Self {
        Self {
            priority: 0,
            enabled: true,
            consume: true,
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

/// A map deserializer that rejects a key appearing twice (serde's maps keep
/// the last one silently, which hides copy-paste mistakes in `input.ron`).
fn unique_map<'de, D, V>(d: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct Unique<V>(std::marker::PhantomData<V>);
    impl<'de, V: Deserialize<'de>> Visitor<'de> for Unique<V> {
        type Value = BTreeMap<String, V>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a map of names to definitions")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = BTreeMap::new();
            while let Some(name) = map.next_key::<String>()? {
                if out.contains_key(&name) {
                    return Err(de::Error::custom(format!("`{name}` is defined twice")));
                }
                let value = map.next_value()?;
                out.insert(name, value);
            }
            Ok(out)
        }
    }
    d.deserialize_map(Unique(std::marker::PhantomData))
}

/// The on-disk document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionsFile {
    #[serde(default = "current_version")]
    version: u32,
    #[serde(
        default,
        deserialize_with = "unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    contexts: BTreeMap<String, ContextDef>,
    #[serde(default, deserialize_with = "unique_map")]
    actions: BTreeMap<String, ActionDef>,
}

fn current_version() -> u32 {
    ACTIONS_FORMAT_VERSION
}

/// A validated set of action and context definitions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActionMap {
    actions: BTreeMap<String, ActionDef>,
    contexts: BTreeMap<String, ContextDef>,
}

impl ActionMap {
    /// An empty map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses and validates an action-map document. Syntax and schema errors
    /// (including an action or context defined twice) carry the line and
    /// column; semantic errors name the action or context.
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
        for (name, def) in file.contexts {
            map.insert_context(&name, def)?;
        }
        for (name, def) in file.actions {
            map.insert(&name, def)?;
        }
        Ok(map)
    }

    /// Serializes the map (the format [`ActionMap::from_ron`] reads).
    pub fn to_ron(&self) -> Result<String, ActionsError> {
        let file = ActionsFile {
            version: ACTIONS_FORMAT_VERSION,
            contexts: self.contexts.clone(),
            actions: self.actions.clone(),
        };
        ron::ser::to_string_pretty(&file, ron::ser::PrettyConfig::default()).map_err(|e| {
            ActionsError::Invalid {
                action: String::new(),
                message: e.to_string(),
            }
        })
    }

    /// Adds or replaces a context after validating it.
    pub fn insert_context(&mut self, name: &str, def: ContextDef) -> Result<(), ActionsError> {
        let invalid = |message: String| ActionsError::InvalidContext {
            context: name.to_string(),
            message,
        };
        check_name(name).map_err(invalid)?;
        if !self.contexts.contains_key(name) && self.contexts.len() >= MAX_CONTEXTS {
            return Err(invalid(format!("at most {MAX_CONTEXTS} contexts")));
        }
        if def.priority.abs() > MAX_CONTEXT_PRIORITY {
            return Err(invalid(format!(
                "priority must be between -{MAX_CONTEXT_PRIORITY} and {MAX_CONTEXT_PRIORITY}, got {}",
                def.priority
            )));
        }
        self.contexts.insert(name.to_string(), def);
        Ok(())
    }

    /// Adds or replaces an action after validating it. Its context must
    /// already exist.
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
        if !def.context.is_empty() && !self.contexts.contains_key(&def.context) {
            return Err(invalid(format!(
                "context `{}` is not declared in `contexts`",
                def.context
            )));
        }
        def.interaction.check().map_err(invalid)?;
        self.actions.insert(name.to_string(), def);
        Ok(())
    }

    /// Removes an action, returning its definition.
    pub fn remove(&mut self, name: &str) -> Option<ActionDef> {
        self.actions.remove(name)
    }

    /// Removes a context, returning its definition. A context that actions
    /// still belong to cannot be removed (they would be invalid).
    pub fn remove_context(&mut self, name: &str) -> Result<Option<ContextDef>, ActionsError> {
        if let Some((action, _)) = self.actions.iter().find(|(_, d)| d.context == name) {
            return Err(ActionsError::InvalidContext {
                context: name.to_string(),
                message: format!("action `{action}` belongs to it"),
            });
        }
        Ok(self.contexts.remove(name))
    }

    /// The definition of an action.
    pub fn get(&self, name: &str) -> Option<&ActionDef> {
        self.actions.get(name)
    }

    /// The definition of a context.
    pub fn context(&self, name: &str) -> Option<&ContextDef> {
        self.contexts.get(name)
    }

    /// Action names, sorted.
    pub fn names(&self) -> Vec<String> {
        self.actions.keys().cloned().collect()
    }

    /// Context names, sorted (the default context `""` is not listed).
    pub fn context_names(&self) -> Vec<String> {
        self.contexts.keys().cloned().collect()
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

/// Combines the strengths of four actions into one 2D vector, as Godot's
/// `Input.get_vector(negative_x, positive_x, negative_y, positive_y)` does:
/// `x = pos_x - neg_x` and `y = pos_y - neg_y`, each strength clamped to
/// 0..1 (non-finite counts as 0), then a circular `deadzone` (see
/// [`radial_deadzone`]; 0 for none) and the length clamped to 1, so two
/// keys held together give a unit diagonal and an analog stick keeps its
/// partial deflection.
pub fn four_way_vector(neg_x: f32, pos_x: f32, neg_y: f32, pos_y: f32, deadzone: f32) -> Vec2 {
    let strength = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    radial_deadzone(
        Vec2::new(
            strength(pos_x) - strength(neg_x),
            strength(pos_y) - strength(neg_y),
        ),
        deadzone,
    )
}

fn clamp_length(v: Vec2) -> Vec2 {
    let len = v.length();
    if len > 1.0 { v / len } else { v }
}

// ------------------------------------------------------------ evaluation

/// One digital control of one device, as tracked between evaluations to
/// detect a held key that was released and pressed again in between.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Component {
    Key(Key),
    Mouse(MouseButton),
    Pad(u32, GamepadButton),
}

/// Inputs an evaluation treats as released: those consumed by
/// higher-priority contexts (or everything, for a disabled context).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Mask {
    all: bool,
    keys: BTreeSet<Key>,
    mouse: BTreeSet<MouseButton>,
    buttons: BTreeSet<GamepadButton>,
    axes: BTreeSet<GamepadAxis>,
}

impl Mask {
    fn everything() -> Mask {
        Mask {
            all: true,
            ..Mask::default()
        }
    }

    fn add(&mut self, binding: &Binding) {
        for input in binding.inputs() {
            match input {
                PhysicalInput::Key(k) => {
                    self.keys.insert(k);
                }
                PhysicalInput::Mouse(m) => {
                    self.mouse.insert(m);
                }
                PhysicalInput::Button(b) => {
                    self.buttons.insert(b);
                }
                // A context bound to one half of an axis takes the whole
                // axis (a stick cannot be split between two owners).
                PhysicalInput::Axis(a, _) => {
                    self.axes.insert(a);
                }
            }
        }
    }

    /// The part of this mask that can affect an action with `bindings`
    /// (changes elsewhere do not concern it).
    fn restricted_to(&self, bindings: &[Binding]) -> Mask {
        if self.all {
            return if bindings.is_empty() {
                Mask::default()
            } else {
                Mask::everything()
            };
        }
        let mut own = Mask::default();
        for b in bindings {
            own.add(b);
        }
        Mask {
            all: false,
            keys: self.keys.intersection(&own.keys).copied().collect(),
            mouse: self.mouse.intersection(&own.mouse).copied().collect(),
            buttons: self.buttons.intersection(&own.buttons).copied().collect(),
            axes: self.axes.intersection(&own.axes).copied().collect(),
        }
    }
}

/// The input as one action sees it: masked by contexts, and optionally with
/// some controls treated as released (`lifted`: neither down nor pressed)
/// and analog axes ignored (`analog_off`). `latched` lists the chords that
/// fired earlier and are still held; `None` evaluates chords without
/// regard to order (stateless evaluation).
struct View<'a> {
    input: &'a InputState,
    mask: &'a Mask,
    lifted: &'a [Component],
    analog_off: bool,
    latched: Option<&'a [(Key, Key)]>,
    /// The devices of the player being evaluated (`None`: every device).
    devices: Option<&'a BTreeSet<Device>>,
}

impl<'a> View<'a> {
    fn new(input: &'a InputState, mask: &'a Mask) -> Self {
        View {
            input,
            mask,
            lifted: &[],
            analog_off: false,
            latched: None,
            devices: None,
        }
    }

    /// May the keyboard and mouse be read?
    fn keyboard(&self) -> bool {
        self.devices
            .is_none_or(|d| d.contains(&Device::KeyboardMouse))
    }

    /// May pad `pad` be read?
    fn owns_pad(&self, pad: u32) -> bool {
        self.devices
            .is_none_or(|d| d.contains(&Device::Gamepad(pad)))
    }

    /// The connected pads that may be read, ascending.
    fn pad_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.input.gamepad_ids().filter(|p| self.owns_pad(*p))
    }

    /// Is the chord down: both keys held and, when order is tracked, the
    /// key went down while the modifier was held (now or earlier)?
    fn chord_down(&self, modifier: Key, key: Key) -> bool {
        self.key_down(modifier)
            && self.key_down(key)
            && self
                .latched
                .is_none_or(|l| l.contains(&(modifier, key)) || self.key_pressed(key))
    }

    fn key_down(&self, k: Key) -> bool {
        self.keyboard()
            && !self.mask.all
            && !self.mask.keys.contains(&k)
            && self.input.key_down(k)
            && !self.lifted.contains(&Component::Key(k))
    }

    fn key_pressed(&self, k: Key) -> bool {
        self.keyboard()
            && !self.mask.all
            && !self.mask.keys.contains(&k)
            && self.input.key_pressed(k)
            && !self.lifted.contains(&Component::Key(k))
    }

    fn mouse_down(&self, m: MouseButton) -> bool {
        self.keyboard()
            && !self.mask.all
            && !self.mask.mouse.contains(&m)
            && self.input.mouse_down(m)
            && !self.lifted.contains(&Component::Mouse(m))
    }

    fn mouse_pressed(&self, m: MouseButton) -> bool {
        self.keyboard()
            && !self.mask.all
            && !self.mask.mouse.contains(&m)
            && self.input.mouse_pressed(m)
            && !self.lifted.contains(&Component::Mouse(m))
    }

    fn button_masked(&self, b: GamepadButton) -> bool {
        self.mask.all || self.mask.buttons.contains(&b)
    }

    fn pad_down(&self, pad: u32, b: GamepadButton) -> bool {
        self.owns_pad(pad)
            && !self.button_masked(b)
            && self.input.gamepad_button_down(pad, b)
            && !self.lifted.contains(&Component::Pad(pad, b))
    }

    fn pad_pressed(&self, pad: u32, b: GamepadButton) -> bool {
        self.owns_pad(pad)
            && !self.button_masked(b)
            && self.input.gamepad_button_pressed(pad, b)
            && !self.lifted.contains(&Component::Pad(pad, b))
    }

    fn any_pad_down(&self, b: GamepadButton) -> bool {
        self.pad_ids().any(|p| self.pad_down(p, b))
    }

    fn any_pad_pressed(&self, b: GamepadButton) -> bool {
        self.pad_ids().any(|p| self.pad_pressed(p, b))
    }

    fn axis(&self, pad: u32, a: GamepadAxis) -> f32 {
        if self.analog_off || self.mask.all || self.mask.axes.contains(&a) || !self.owns_pad(pad) {
            0.0
        } else {
            self.input.gamepad_axis(pad, a)
        }
    }

    fn key_axis(&self, negative: Key, positive: Key) -> f32 {
        digital(self.key_down(positive)) - digital(self.key_down(negative))
    }

    fn component_down(&self, c: Component) -> bool {
        match c {
            Component::Key(k) => self.key_down(k),
            Component::Mouse(m) => self.mouse_down(m),
            Component::Pad(p, b) => self.pad_down(p, b),
        }
    }

    fn component_pressed(&self, c: Component) -> bool {
        match c {
            Component::Key(k) => self.key_pressed(k),
            Component::Mouse(m) => self.mouse_pressed(m),
            Component::Pad(p, b) => self.pad_pressed(p, b),
        }
    }

    /// A copy with other lifted controls and analog setting.
    fn with(&self, lifted: &'a [Component], analog_off: bool) -> View<'a> {
        View {
            input: self.input,
            mask: self.mask,
            lifted,
            analog_off,
            latched: self.latched,
            devices: self.devices,
        }
    }
}

/// The serial of a control's latest press (see
/// [`InputState::key_press_serial`]).
fn press_serial(input: &InputState, c: Component) -> u64 {
    match c {
        Component::Key(k) => input.key_press_serial(k),
        Component::Mouse(m) => input.mouse_press_serial(m),
        Component::Pad(p, b) => input.gamepad_button_press_serial(p, b),
    }
}

/// Every digital control that is down in `input` with the serial of its
/// latest press, sorted (the snapshot that re-baselining compares against).
fn all_held(input: &InputState, out: &mut Vec<(Component, u64)>) {
    out.clear();
    out.extend(
        input
            .keys_down()
            .into_iter()
            .map(Component::Key)
            .map(|c| (c, 0)),
    );
    out.extend(
        MouseButton::ALL
            .iter()
            .filter(|m| input.mouse_down(**m))
            .map(|m| (Component::Mouse(*m), 0)),
    );
    for pad in input.gamepad_ids() {
        out.extend(
            GamepadButton::ALL
                .iter()
                .filter(|b| input.gamepad_button_down(pad, **b))
                .map(|b| (Component::Pad(pad, *b), 0)),
        );
    }
    for (c, serial) in out.iter_mut() {
        *serial = press_serial(input, *c);
    }
    out.sort_unstable();
}

enum BindingValue {
    Scalar(f32),
    Vector(Vec2),
}

fn digital(down: bool) -> f32 {
    if down { 1.0 } else { 0.0 }
}

fn evaluate_binding(b: &Binding, view: &View<'_>) -> BindingValue {
    match *b {
        Binding::Key(k) => BindingValue::Scalar(digital(view.key_down(k))),
        Binding::Mouse(m) => BindingValue::Scalar(digital(view.mouse_down(m))),
        Binding::Button(button) => BindingValue::Scalar(digital(view.any_pad_down(button))),
        Binding::Chord { modifier, key } => {
            BindingValue::Scalar(digital(view.chord_down(modifier, key)))
        }
        Binding::Axis {
            axis,
            half,
            deadzone,
            modifiers,
        } => {
            let mut best = 0.0f32;
            for pad in view.pad_ids() {
                let raw = view.axis(pad, axis);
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
            BindingValue::Scalar(if modifiers.is_identity() {
                best
            } else {
                modifiers.apply_1d(best)
            })
        }
        Binding::KeyAxis { negative, positive } => {
            BindingValue::Scalar(view.key_axis(negative, positive))
        }
        Binding::Keys {
            up,
            down,
            left,
            right,
        } => BindingValue::Vector(clamp_length(Vec2::new(
            view.key_axis(left, right),
            view.key_axis(down, up),
        ))),
        Binding::Stick {
            stick,
            deadzone,
            mode,
            modifiers,
        } => {
            let mut best = Vec2::ZERO;
            for pad in view.pad_ids() {
                let raw = match stick {
                    Stick::Left => Vec2::new(
                        view.axis(pad, GamepadAxis::LeftX),
                        view.axis(pad, GamepadAxis::LeftY),
                    ),
                    Stick::Right => Vec2::new(
                        view.axis(pad, GamepadAxis::RightX),
                        view.axis(pad, GamepadAxis::RightY),
                    ),
                    Stick::DPad => {
                        let b = |button| digital(view.pad_down(pad, button));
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
            BindingValue::Vector(if modifiers.is_identity() {
                best
            } else {
                modifiers.apply_2d(best)
            })
        }
    }
}

/// Was any digital part of the binding pressed in the input's current edge
/// layer (detects taps shorter than one evaluation)?
fn binding_tapped(b: &Binding, view: &View<'_>) -> bool {
    match *b {
        Binding::Key(k) => view.key_pressed(k),
        Binding::Mouse(m) => view.mouse_pressed(m),
        Binding::Button(button) => view.any_pad_pressed(button),
        Binding::Chord { modifier, key } => view.key_pressed(key) && view.key_down(modifier),
        Binding::KeyAxis { negative, positive } => {
            view.key_pressed(negative) || view.key_pressed(positive)
        }
        Binding::Keys {
            up,
            down,
            left,
            right,
        } => [up, down, left, right]
            .into_iter()
            .any(|k| view.key_pressed(k)),
        Binding::Stick {
            stick: Stick::DPad, ..
        } => DPAD.into_iter().any(|b| view.any_pad_pressed(b)),
        Binding::Axis { .. } | Binding::Stick { .. } => false,
    }
}

/// Appends the digital controls of the binding that are held (per device).
fn held_components(b: &Binding, view: &View<'_>, out: &mut Vec<Component>) {
    let key = |k: Key, out: &mut Vec<Component>| {
        if view.key_down(k) {
            out.push(Component::Key(k));
        }
    };
    match *b {
        Binding::Key(k) => key(k, out),
        Binding::Mouse(m) => {
            if view.mouse_down(m) {
                out.push(Component::Mouse(m));
            }
        }
        Binding::Button(button) => {
            for pad in view.pad_ids() {
                if view.pad_down(pad, button) {
                    out.push(Component::Pad(pad, button));
                }
            }
        }
        Binding::Chord { modifier, key: k } => {
            if view.chord_down(modifier, k) {
                out.push(Component::Key(k));
            }
        }
        Binding::KeyAxis { negative, positive } => {
            key(negative, out);
            key(positive, out);
        }
        Binding::Keys {
            up,
            down,
            left,
            right,
        } => {
            for k in [up, down, left, right] {
                key(k, out);
            }
        }
        Binding::Stick {
            stick: Stick::DPad, ..
        } => {
            for pad in view.pad_ids() {
                for button in DPAD {
                    if view.pad_down(pad, button) {
                        out.push(Component::Pad(pad, button));
                    }
                }
            }
        }
        Binding::Axis { .. } | Binding::Stick { .. } => {}
    }
}

/// The combined value of an action's bindings, and whether any digital
/// binding was pressed in the current layer.
struct Raw {
    value: f32,
    vector: Vec2,
    tapped: bool,
}

fn evaluate_raw(def: &ActionDef, view: &View<'_>) -> Raw {
    let mut scalar = 0.0f32;
    let mut vector = Vec2::ZERO;
    let mut tapped = false;
    for b in &def.bindings {
        tapped |= binding_tapped(b, view);
        match evaluate_binding(b, view) {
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
    Raw {
        value,
        vector,
        tapped,
    }
}

/// The state of one action at its last evaluation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionSample {
    /// Value magnitude is at or above the threshold.
    pub down: bool,
    /// Became down since the previous evaluation (or was tapped, or a held
    /// binding was released and pressed again in between).
    pub pressed: bool,
    /// Stopped being down since the previous evaluation (or was tapped).
    pub released: bool,
    /// The action's interaction fired in this evaluation (see
    /// [`Interaction`]); for `Press` the same as `pressed`.
    pub triggered: bool,
    /// Seconds the action has been down (0 while up).
    pub hold_time: f32,
    /// Button: 0..1; Axis: -1..1; Vector: length 0..1.
    pub value: f32,
    /// Vector actions: the vector; other kinds: `(value, 0)`.
    pub vector: Vec2,
}

/// Evaluates one action against the input (its current edge layer) given
/// whether it was down at the previous evaluation. Stateless: re-presses of
/// a held binding, contexts and interactions need an [`ActionSet`].
pub fn evaluate(def: &ActionDef, input: &InputState, was_down: bool) -> ActionSample {
    let mask = Mask::default();
    let view = View::new(input, &mask);
    let raw = evaluate_raw(def, &view);
    let down = raw.value.abs() >= def.threshold;
    let pressed = !was_down && (down || raw.tapped);
    let released = (was_down && !down) || (!was_down && raw.tapped && !down);
    ActionSample {
        down,
        pressed,
        released,
        triggered: pressed,
        hold_time: 0.0,
        value: raw.value,
        vector: raw.vector,
    }
}

/// The first input that went down in the input's current edge layer, as a
/// binding (keys first, then mouse buttons, then gamepad buttons) — for
/// "press a key" rebinding screens.
pub fn pressed_binding(input: &InputState) -> Option<Binding> {
    pressed_binding_excluding(input, &[])
}

/// Like [`pressed_binding`], but inputs that conflict with any of `exclude`
/// (see [`Binding::conflicts_with`]) are skipped — the cancel key of a
/// rebinding screen, keys reserved by the game.
pub fn pressed_binding_excluding(input: &InputState, exclude: &[Binding]) -> Option<Binding> {
    let allowed = |b: &Binding| !exclude.iter().any(|x| x.conflicts_with(b));
    let keys = input.keys_pressed().into_iter().map(Binding::Key);
    let mouse = MouseButton::ALL
        .iter()
        .filter(|m| input.mouse_pressed(**m))
        .map(|m| Binding::Mouse(*m));
    let pads = input
        .gamepad_buttons_pressed()
        .into_iter()
        .map(|(_, b)| Binding::Button(b));
    keys.chain(mouse).chain(pads).find(|b| allowed(b))
}

// ------------------------------------------------------------ runtime state

/// Per-action state of one edge layer.
#[derive(Clone, Debug, Default)]
struct ActionState {
    sample: ActionSample,
    /// Digital controls held at the last evaluation.
    held: Vec<Component>,
    /// The next evaluation must not report presses of controls in `stale`
    /// (bindings, the context mask or the player's devices changed).
    rebaseline: bool,
    /// Digital controls held at the last evaluation before the change,
    /// with the serial of their latest press then.
    stale: Vec<(Component, u64)>,
    /// Chords that fired and are still held (see [`View::chord_down`]).
    latched: Vec<(Key, Key)>,
    /// A `Hold` interaction already fired for the current hold.
    hold_fired: bool,
    /// Layer clock of the last press not yet paired by a `DoubleTap`.
    last_press: Option<f64>,
    /// Layer clock of the latest press not consumed from the input buffer
    /// (see [`ActionSet::buffered`]).
    buffered: Option<f64>,
}

/// One edge layer (frame or fixed step).
#[derive(Clone, Debug, Default)]
struct Layer {
    states: BTreeMap<String, ActionState>,
    /// Seconds accumulated by the layer's updates.
    clock: f64,
}

/// Runtime state of a context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ContextState {
    priority: i32,
    enabled: bool,
    consume: bool,
}

impl From<ContextDef> for ContextState {
    fn from(d: ContextDef) -> Self {
        Self {
            priority: d.priority,
            enabled: d.enabled,
            consume: d.consume,
        }
    }
}

/// How an evaluation reports edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Normal evaluation.
    Live,
    /// Track the state but report no edge and no trigger (time stopped).
    Silent,
}

/// Most local players (see [`ActionSet::add_player`]).
pub const MAX_PLAYERS: u32 = 8;

/// An input device a local player can own (see the module docs, "Local
/// players").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Device {
    /// The keyboard and the mouse, used together (`"keyboard"`).
    KeyboardMouse,
    /// A gamepad by id (`"gamepad:0"`).
    Gamepad(u32),
}

impl Device {
    /// Parses `"keyboard"` (or `"keyboard_mouse"`, `"mouse"`) and
    /// `"gamepad:N"` with N below [`crate::input::MAX_GAMEPADS`].
    pub fn parse(text: &str) -> Result<Device, ActionsError> {
        let bad = |message: String| ActionsError::BadDevice {
            text: text.chars().take(64).collect(),
            message,
        };
        let t = text.trim().to_ascii_lowercase();
        match t.as_str() {
            "keyboard" | "keyboard_mouse" | "mouse" => Ok(Device::KeyboardMouse),
            _ => {
                let id = t
                    .strip_prefix("gamepad:")
                    .ok_or_else(|| bad("expected `keyboard` or `gamepad:N`".into()))?;
                id.trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|id| *id < crate::input::MAX_GAMEPADS)
                    .map(Device::Gamepad)
                    .ok_or_else(|| {
                        bad(format!(
                            "gamepad id must be 0-{}",
                            crate::input::MAX_GAMEPADS - 1
                        ))
                    })
            }
        }
    }
}

impl fmt::Display for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Device::KeyboardMouse => f.write_str("keyboard"),
            Device::Gamepad(id) => write!(f, "gamepad:{id}"),
        }
    }
}

/// One local player: the devices it owns and its own action state.
#[derive(Clone, Debug, Default)]
struct Player {
    devices: BTreeSet<Device>,
    frame: Layer,
    fixed: Layer,
    /// Contexts enabled or disabled for this player alone (see
    /// [`ActionSet::set_player_context`]); the others follow the shared
    /// state.
    contexts: BTreeMap<String, bool>,
    /// The player's consumption masks while it has context overrides.
    masks: Option<BTreeMap<String, Mask>>,
}

/// A change of the analog modifiers of an action's bindings (see
/// [`ActionSet::set_modifiers`]); `None` fields are left as they are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ModifierChange {
    /// New [`Modifiers::invert_x`].
    pub invert_x: Option<bool>,
    /// New [`Modifiers::invert_y`] (applied to sticks only).
    pub invert_y: Option<bool>,
    /// New [`Modifiers::sensitivity`].
    pub sensitivity: Option<f32>,
    /// New [`Modifiers::curve`].
    pub curve: Option<f32>,
}

/// Longest input-buffer window, in seconds (see [`ActionSet::buffered`]).
pub const MAX_BUFFER_TIME: f64 = 10.0;

/// What one layer evaluation needs besides the action and its state.
struct Eval<'a> {
    input: &'a InputState,
    devices: Option<&'a BTreeSet<Device>>,
    dt: f32,
    clock: f64,
    mode: Mode,
}

/// Evaluates every action of `actions` into `layer`.
fn evaluate_actions(
    actions: &BTreeMap<String, ActionDef>,
    masks: Option<&BTreeMap<String, Mask>>,
    input: &InputState,
    devices: Option<&BTreeSet<Device>>,
    layer: &mut Layer,
    dt: f64,
    mode: Mode,
) {
    layer.clock += dt;
    let eval = Eval {
        input,
        devices,
        dt: dt as f32,
        clock: layer.clock,
        mode,
    };
    let empty = Mask::default();
    for (name, def) in actions {
        let mask = masks.and_then(|m| m.get(&def.context)).unwrap_or(&empty);
        if !layer.states.contains_key(name) {
            layer.states.insert(name.clone(), ActionState::default());
        }
        if let Some(state) = layer.states.get_mut(name) {
            step_action(def, mask, state, &eval);
        }
    }
}

/// Marks every action state of `layer` named in `names` for re-baselining
/// against `held` (creating states a layer never evaluated yet, so a held
/// key is not a press there either).
fn rebaseline_layer<'n>(
    layer: &mut Layer,
    names: impl Iterator<Item = &'n String>,
    held: &[(Component, u64)],
) {
    for name in names {
        let state = layer.states.entry(name.clone()).or_default();
        state.rebaseline = true;
        state.stale.clear();
        state.stale.extend_from_slice(held);
    }
}

/// Consumption masks per context (`""` included) for `contexts` with the
/// enabled state of the ones named in `overrides` replaced: a disabled
/// context masks everything, an enabled one the bindings of every enabled,
/// consuming context of higher priority.
fn build_masks(
    contexts: &BTreeMap<String, ContextState>,
    actions: &BTreeMap<String, ActionDef>,
    overrides: &BTreeMap<String, bool>,
) -> BTreeMap<String, Mask> {
    let mut all: Vec<(&str, ContextState)> = vec![(
        "",
        ContextState {
            priority: 0,
            enabled: true,
            consume: true,
        },
    )];
    all.extend(contexts.iter().map(|(n, c)| {
        let enabled = overrides.get(n).copied().unwrap_or(c.enabled);
        (n.as_str(), ContextState { enabled, ..*c })
    }));
    let mut out = BTreeMap::new();
    for (name, ctx) in &all {
        let mask = if !ctx.enabled {
            Mask::everything()
        } else {
            let mut mask = Mask::default();
            for (other, octx) in &all {
                if octx.enabled && octx.consume && octx.priority > ctx.priority {
                    for def in actions.values().filter(|d| d.context == *other) {
                        for b in &def.bindings {
                            mask.add(b);
                        }
                    }
                }
            }
            mask
        };
        out.insert(name.to_string(), mask);
    }
    out
}

/// The [`Dependencies`] of every action of `actions` under `masks`.
fn dependencies_of(
    actions: &BTreeMap<String, ActionDef>,
    masks: &BTreeMap<String, Mask>,
) -> Dependencies {
    actions
        .iter()
        .map(|(name, def)| {
            let mask = masks
                .get(&def.context)
                .map(|m| m.restricted_to(&def.bindings))
                .unwrap_or_default();
            (name.clone(), (def.clone(), mask))
        })
        .collect()
}

/// The [`Dependencies`] of the shared layers and of each player with
/// context overrides (the others share the first).
struct Snapshot {
    shared: Dependencies,
    players: BTreeMap<u32, Dependencies>,
}

/// Runtime action state: the map (with runtime rebinding), the contexts'
/// runtime state and the last sample of every action in the frame and
/// fixed-step layers.
#[derive(Clone, Debug, Default)]
pub struct ActionSet {
    defaults: ActionMap,
    map: ActionMap,
    contexts: BTreeMap<String, ContextState>,
    frame: Layer,
    fixed: Layer,
    /// Consumption masks per context (`""` included), rebuilt when bindings
    /// or contexts change.
    masks: Option<BTreeMap<String, Mask>>,
    /// Digital controls down at the last evaluation of either layer, with
    /// their press serials.
    seen_down: Vec<(Component, u64)>,
    /// Local players by id (see the module docs, "Local players").
    players: BTreeMap<u32, Player>,
    /// Joining: most players (0: off) and the action that joins (`None`:
    /// any button).
    join_limit: u32,
    join_action: Option<String>,
    /// Players that joined in the last frame-layer update.
    joined_frame: Vec<u32>,
    /// Players that joined since the last fixed-layer update, and those
    /// the last fixed-layer update reports.
    joined_pending_fixed: Vec<u32>,
    joined_fixed: Vec<u32>,
}

/// What each action's evaluation depends on: its definition (bindings,
/// threshold, ...) and the part of its context's mask that touches its
/// bindings (see [`ActionSet::rebaseline_changed`]).
type Dependencies = BTreeMap<String, (ActionDef, Mask)>;

impl ActionSet {
    /// A set for `map` (also kept as the defaults for
    /// [`ActionSet::reset_bindings`]).
    pub fn new(map: ActionMap) -> Self {
        let contexts = map
            .contexts
            .iter()
            .map(|(n, d)| (n.clone(), ContextState::from(*d)))
            .collect();
        Self {
            defaults: map.clone(),
            map,
            contexts,
            frame: Layer::default(),
            fixed: Layer::default(),
            masks: None,
            seen_down: Vec::new(),
            players: BTreeMap::new(),
            join_limit: 0,
            join_action: None,
            joined_frame: Vec::new(),
            joined_pending_fixed: Vec::new(),
            joined_fixed: Vec::new(),
        }
    }

    /// The current (possibly rebound) map.
    pub fn map(&self) -> &ActionMap {
        &self.map
    }

    /// The map as loaded (without runtime rebinding).
    pub fn defaults(&self) -> &ActionMap {
        &self.defaults
    }

    /// Re-evaluates every action against `input`, in the input's current
    /// context: the frame layer normally, the fixed layer while
    /// [`InputState::in_fixed_context`]. `dt` is the time since the layer's
    /// previous update in seconds (drives hold times and interactions;
    /// non-finite or negative values count as 0).
    pub fn update(&mut self, input: &InputState, dt: f64) {
        self.evaluate_layer(input, dt, Mode::Live);
    }

    /// Re-evaluates the current layer without reporting edges or triggers:
    /// held actions stay down, but nothing is pressed or released and hold
    /// times do not advance. The game loop calls this for the fixed layer
    /// while gameplay time is stopped, so a key pressed in a pause menu and
    /// held through the resume is not a gameplay press.
    pub fn settle(&mut self, input: &InputState) {
        self.evaluate_layer(input, 0.0, Mode::Silent);
    }

    fn evaluate_layer(&mut self, input: &InputState, dt: f64, mode: Mode) {
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        let fixed = input.in_fixed_context();
        if mode == Mode::Live {
            if fixed {
                self.joined_fixed = std::mem::take(&mut self.joined_pending_fixed);
            } else {
                self.joined_frame.clear();
                self.detect_joins(input);
            }
        }
        self.ensure_masks();
        let masks = self.masks.as_ref();
        let actions = &self.map.actions;
        let main = if fixed {
            &mut self.fixed
        } else {
            &mut self.frame
        };
        evaluate_actions(actions, masks, input, None, main, dt, mode);
        for player in self.players.values_mut() {
            let (layer, own) = if fixed {
                (&mut player.fixed, &player.masks)
            } else {
                (&mut player.frame, &player.masks)
            };
            evaluate_actions(
                actions,
                own.as_ref().or(masks),
                input,
                Some(&player.devices),
                layer,
                dt,
                mode,
            );
        }
        all_held(input, &mut self.seen_down);
    }

    /// Joins unassigned devices that pressed the join action (or any
    /// button) in the frame layer as new players (see
    /// [`ActionSet::set_joining`]).
    fn detect_joins(&mut self, input: &InputState) {
        if self.join_limit == 0 || self.players.len() >= self.join_limit as usize {
            return;
        }
        let mut candidates = vec![Device::KeyboardMouse];
        candidates.extend(input.gamepad_ids().map(Device::Gamepad));
        let unmasked = Mask::default();
        let mut held = None;
        for device in candidates {
            if self.players.len() >= self.join_limit as usize {
                break;
            }
            if self.device_player(device).is_some() {
                continue;
            }
            let only = BTreeSet::from([device]);
            let view = View {
                devices: Some(&only),
                ..View::new(input, &unmasked)
            };
            let pressed = match &self.join_action {
                Some(name) => self
                    .map
                    .get(name)
                    .is_some_and(|def| evaluate_raw(def, &view).tapped),
                None => match device {
                    Device::KeyboardMouse => {
                        !input.keys_pressed().is_empty()
                            || MouseButton::ALL.iter().any(|m| input.mouse_pressed(*m))
                    }
                    Device::Gamepad(pad) => GamepadButton::ALL
                        .iter()
                        .any(|b| input.gamepad_button_pressed(pad, *b)),
                },
            };
            if !pressed {
                continue;
            }
            let Ok(id) = self.add_player() else {
                break;
            };
            let held = held.get_or_insert_with(|| {
                let mut v = Vec::new();
                all_held(input, &mut v);
                v
            });
            if let Some(player) = self.players.get_mut(&id) {
                player.devices.insert(device);
                // The press that joined is not a press of the new player's
                // actions (South joins, it does not also jump).
                for layer in [&mut player.frame, &mut player.fixed] {
                    rebaseline_layer(layer, self.map.actions.keys(), held);
                }
            }
            self.joined_frame.push(id);
            self.joined_pending_fixed.push(id);
        }
    }

    /// Builds the shared masks and those of players with context
    /// overrides, where missing.
    fn ensure_masks(&mut self) {
        if self.masks.is_none() {
            self.masks = Some(build_masks(
                &self.contexts,
                &self.map.actions,
                &BTreeMap::new(),
            ));
        }
        for p in self.players.values_mut() {
            if !p.contexts.is_empty() && p.masks.is_none() {
                p.masks = Some(build_masks(&self.contexts, &self.map.actions, &p.contexts));
            }
        }
    }

    /// The last sample of an action in the frame (`fixed = false`) or fixed
    /// layer. Actions never evaluated yet are idle.
    pub fn sample(&self, name: &str, fixed: bool) -> Result<ActionSample, ActionsError> {
        self.state(None, name, fixed)
            .map(|s| s.map(|s| s.sample).unwrap_or_default())
    }

    /// Like [`ActionSet::sample`], for one local player: only the devices
    /// the player owns drive it.
    pub fn player_sample(
        &self,
        player: u32,
        name: &str,
        fixed: bool,
    ) -> Result<ActionSample, ActionsError> {
        self.state(Some(player), name, fixed)
            .map(|s| s.map(|s| s.sample).unwrap_or_default())
    }

    /// The layer of the merged actions (`None`) or of a player.
    fn layer(&self, player: Option<u32>, fixed: bool) -> Result<&Layer, ActionsError> {
        let (frame, fixed_layer) = match player {
            None => (&self.frame, &self.fixed),
            Some(id) => {
                let p = self
                    .players
                    .get(&id)
                    .ok_or(ActionsError::UnknownPlayer(id))?;
                (&p.frame, &p.fixed)
            }
        };
        Ok(if fixed { fixed_layer } else { frame })
    }

    fn state(
        &self,
        player: Option<u32>,
        name: &str,
        fixed: bool,
    ) -> Result<Option<&ActionState>, ActionsError> {
        if self.map.get(name).is_none() {
            return Err(ActionsError::UnknownAction(name.to_string()));
        }
        Ok(self.layer(player, fixed)?.states.get(name))
    }

    /// Input buffering: was the action pressed at most `seconds` ago in the
    /// frame or fixed layer, by every device (`player: None`) or by one
    /// player, and not consumed since? A jump pressed just before landing
    /// still jumps when checked on landing; call [`ActionSet::consume`]
    /// when the press has been used so it does not act twice. A change of
    /// the action's bindings or context, a pause (see
    /// [`ActionSet::settle`]) and a device change of the player drop the
    /// buffered press. `seconds` must be in 0..=[`MAX_BUFFER_TIME`].
    pub fn buffered(
        &self,
        player: Option<u32>,
        name: &str,
        fixed: bool,
        seconds: f64,
    ) -> Result<bool, ActionsError> {
        if !(seconds.is_finite() && (0.0..=MAX_BUFFER_TIME).contains(&seconds)) {
            return Err(ActionsError::Invalid {
                action: name.to_string(),
                message: format!("buffer time must be 0-{MAX_BUFFER_TIME} seconds, got {seconds}"),
            });
        }
        let clock = self.layer(player, fixed)?.clock;
        Ok(self
            .state(player, name, fixed)?
            .and_then(|s| s.buffered)
            .is_some_and(|t| clock - t <= seconds + 1e-9))
    }

    /// Removes the buffered press of an action in one layer (see
    /// [`ActionSet::buffered`]); returns whether one was buffered.
    pub fn consume(
        &mut self,
        player: Option<u32>,
        name: &str,
        fixed: bool,
    ) -> Result<bool, ActionsError> {
        self.state(player, name, fixed)?;
        let layer = match player {
            None if fixed => &mut self.fixed,
            None => &mut self.frame,
            Some(id) => {
                let p = self
                    .players
                    .get_mut(&id)
                    .ok_or(ActionsError::UnknownPlayer(id))?;
                if fixed { &mut p.fixed } else { &mut p.frame }
            }
        };
        Ok(layer
            .states
            .get_mut(name)
            .and_then(|s| s.buffered.take())
            .is_some())
    }

    // -------------------------------------------------------- local players

    /// Adds a local player without devices and returns its id (the lowest
    /// free one below [`MAX_PLAYERS`]).
    pub fn add_player(&mut self) -> Result<u32, ActionsError> {
        let id = (0..MAX_PLAYERS)
            .find(|i| !self.players.contains_key(i))
            .ok_or(ActionsError::TooManyPlayers)?;
        self.players.insert(id, Player::default());
        Ok(id)
    }

    /// Removes a player (its devices become unassigned); returns whether
    /// it existed.
    pub fn remove_player(&mut self, id: u32) -> bool {
        self.players.remove(&id).is_some()
    }

    /// Player ids, ascending.
    pub fn players(&self) -> Vec<u32> {
        self.players.keys().copied().collect()
    }

    /// The devices of a player, sorted (keyboard first).
    pub fn player_devices(&self, id: u32) -> Result<Vec<Device>, ActionsError> {
        self.players
            .get(&id)
            .map(|p| p.devices.iter().copied().collect())
            .ok_or(ActionsError::UnknownPlayer(id))
    }

    /// The player that owns a device.
    pub fn device_player(&self, device: Device) -> Option<u32> {
        self.players
            .iter()
            .find(|(_, p)| p.devices.contains(&device))
            .map(|(id, _)| *id)
    }

    /// Gives a device to a player, taking it from its previous owner. The
    /// actions of both are re-baselined: controls held across the change
    /// do not press anything (see the module docs).
    pub fn assign_device(&mut self, id: u32, device: Device) -> Result<(), ActionsError> {
        if !self.players.contains_key(&id) {
            return Err(ActionsError::UnknownPlayer(id));
        }
        if self.device_player(device) == Some(id) {
            return Ok(());
        }
        if let Some(previous) = self.unassign_device(device) {
            self.rebaseline_player(previous);
        }
        if let Some(p) = self.players.get_mut(&id) {
            p.devices.insert(device);
        }
        self.rebaseline_player(id);
        Ok(())
    }

    /// Takes a device away from its player; returns that player.
    pub fn unassign_device(&mut self, device: Device) -> Option<u32> {
        let id = self.device_player(device)?;
        if let Some(p) = self.players.get_mut(&id) {
            p.devices.remove(&device);
        }
        self.rebaseline_player(id);
        Some(id)
    }

    fn rebaseline_player(&mut self, id: u32) {
        if let Some(p) = self.players.get_mut(&id) {
            for layer in [&mut p.frame, &mut p.fixed] {
                rebaseline_layer(layer, self.map.actions.keys(), &self.seen_down);
            }
        }
    }

    /// Turns joining on (`max_players` > 0) or off (0): while on, an
    /// unassigned device whose button presses the action `join_action`
    /// (`None`: any key, mouse button or gamepad button) becomes a new
    /// player owning that device, until `max_players` players exist. The
    /// joining press is not a press of the new player's actions. New
    /// players are reported by [`ActionSet::player_joined`].
    pub fn set_joining(
        &mut self,
        max_players: u32,
        join_action: Option<&str>,
    ) -> Result<(), ActionsError> {
        if max_players > MAX_PLAYERS {
            return Err(ActionsError::TooManyPlayers);
        }
        if let Some(name) = join_action
            && self.map.get(name).is_none()
        {
            return Err(ActionsError::UnknownAction(name.to_string()));
        }
        self.join_limit = max_players;
        self.join_action = join_action.map(str::to_string);
        Ok(())
    }

    /// The joining limit (0: off) and join action (see
    /// [`ActionSet::set_joining`]).
    pub fn joining(&self) -> (u32, Option<&str>) {
        (self.join_limit, self.join_action.as_deref())
    }

    /// Did the player join by pressing a button in the last update of the
    /// frame (`fixed = false`) or fixed layer? Every join is seen by
    /// exactly one update of each layer.
    pub fn player_joined(&self, id: u32, fixed: bool) -> bool {
        if fixed {
            self.joined_fixed.contains(&id)
        } else {
            self.joined_frame.contains(&id)
        }
    }

    /// The current [`Dependencies`] of every action, shared and per
    /// player.
    fn snapshot(&mut self) -> Snapshot {
        self.ensure_masks();
        let empty = BTreeMap::new();
        let shared = dependencies_of(&self.map.actions, self.masks.as_ref().unwrap_or(&empty));
        let players = self
            .players
            .iter()
            .filter_map(|(id, p)| {
                Some((*id, dependencies_of(&self.map.actions, p.masks.as_ref()?)))
            })
            .collect();
        Snapshot { shared, players }
    }

    /// After a change: re-baselines (in both layers, see the module docs)
    /// every action whose definition or context mask differs from
    /// `before`, and only those, in the shared layers and each player's.
    fn rebaseline_changed(&mut self, before: Snapshot) {
        self.masks = None;
        for p in self.players.values_mut() {
            p.masks = None;
        }
        let after = self.snapshot();
        let changed = |before: &Dependencies, after: &Dependencies| -> Vec<String> {
            after
                .iter()
                .filter(|(name, deps)| before.get(*name) != Some(*deps))
                .map(|(name, _)| name.clone())
                .collect()
        };
        let shared = changed(&before.shared, &after.shared);
        for layer in [&mut self.frame, &mut self.fixed] {
            rebaseline_layer(layer, shared.iter(), &self.seen_down);
        }
        for (id, p) in &mut self.players {
            let b = before.players.get(id).unwrap_or(&before.shared);
            let a = after.players.get(id).unwrap_or(&after.shared);
            let names = changed(b, a);
            for layer in [&mut p.frame, &mut p.fixed] {
                rebaseline_layer(layer, names.iter(), &self.seen_down);
            }
        }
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
    /// An input already held when it is bound makes the action down without
    /// a press.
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
        if def.bindings.contains(&binding) {
            return Ok(());
        }
        let before = self.snapshot();
        self.def_mut(name)?.bindings.push(binding);
        self.rebaseline_changed(before);
        Ok(())
    }

    /// Removes the binding at `index`, returning it.
    pub fn remove_binding(&mut self, name: &str, index: usize) -> Result<Binding, ActionsError> {
        let before = self.snapshot();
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
        let removed = def.bindings.remove(index);
        self.rebaseline_changed(before);
        Ok(removed)
    }

    /// Removes every binding of an action.
    pub fn clear_bindings(&mut self, name: &str) -> Result<(), ActionsError> {
        let before = self.snapshot();
        self.def_mut(name)?.bindings.clear();
        self.rebaseline_changed(before);
        Ok(())
    }

    /// Changes the analog modifiers (invert, sensitivity, response curve)
    /// of every `Axis` and `Stick` binding of an action, as an options
    /// menu's "invert look" or "sensitivity" does; returns how many
    /// bindings it changed. The change is part of the player's rebinding
    /// ([`ActionSet::export_overrides`]). `invert_y` applies to sticks only.
    pub fn set_modifiers(
        &mut self,
        name: &str,
        change: ModifierChange,
    ) -> Result<usize, ActionsError> {
        let def = self.def_mut(name)?;
        let mut bindings = def.bindings.clone();
        let mut changed = 0;
        for b in &mut bindings {
            let Some(mut m) = b.modifiers() else {
                continue;
            };
            let two_d = matches!(b, Binding::Stick { .. });
            if let Some(v) = change.invert_x {
                m.invert_x = v;
            }
            if let (Some(v), true) = (change.invert_y, two_d) {
                m.invert_y = v;
            }
            if let Some(v) = change.sensitivity {
                m.sensitivity = v;
            }
            if let Some(v) = change.curve {
                m.curve = v;
            }
            m.check(two_d).map_err(|message| ActionsError::Invalid {
                action: name.to_string(),
                message,
            })?;
            if b.modifiers() != Some(m) {
                *b = b.with_modifiers(m);
                changed += 1;
            }
        }
        if changed > 0 {
            let before = self.snapshot();
            self.def_mut(name)?.bindings = bindings;
            self.rebaseline_changed(before);
        }
        Ok(changed)
    }

    /// Restores every action's bindings from the loaded asset.
    pub fn reset_bindings(&mut self) {
        let before = self.snapshot();
        self.map = self.defaults.clone();
        self.rebaseline_changed(before);
    }

    /// Every `(action, binding)` pair whose binding shares a physical input
    /// with `binding` ([`Binding::conflicts_with`]: keys inside composites
    /// and chords count), in action order.
    pub fn conflicts(&self, binding: &Binding) -> Vec<(String, Binding)> {
        let mut out = Vec::new();
        for (name, def) in &self.map.actions {
            for b in &def.bindings {
                if b.conflicts_with(binding) {
                    out.push((name.clone(), *b));
                }
            }
        }
        out
    }

    /// The player's rebinding as a compact document: for every action whose
    /// bindings differ from the loaded asset, its bindings in text form
    /// (`{"jump":["key:J","button:South"]}`). Store it in the preferences
    /// and pass it to [`ActionSet::import_overrides`] on the next run.
    pub fn export_overrides(&self) -> String {
        let overrides: BTreeMap<&str, Vec<String>> = self
            .map
            .actions
            .iter()
            .filter(|(name, def)| {
                self.defaults
                    .get(name)
                    .is_none_or(|d| d.bindings != def.bindings)
            })
            .map(|(name, def)| {
                (
                    name.as_str(),
                    def.bindings.iter().map(ToString::to_string).collect(),
                )
            })
            .collect();
        // Serializing a map of strings cannot fail.
        ron::to_string(&overrides).unwrap_or_else(|_| "{}".to_string())
    }

    /// Replaces the runtime rebinding with an exported document: every
    /// action starts from the loaded asset, then the document's bindings
    /// replace those of the actions it names. Overrides that no longer fit
    /// the game (an action that was removed or changed kind in an update, a
    /// binding this engine cannot parse) are skipped and described in the
    /// returned warnings instead of failing, so old preferences never break
    /// a new version. A document that is not an override map at all is an
    /// error and changes nothing.
    pub fn import_overrides(&mut self, text: &str) -> Result<Vec<String>, ActionsError> {
        let (map, warnings) = self.overridden_defaults(text)?;
        let before = self.snapshot();
        self.map = map;
        self.rebaseline_changed(before);
        Ok(warnings)
    }

    /// The defaults with an override document applied (see
    /// [`ActionSet::import_overrides`]).
    fn overridden_defaults(&self, text: &str) -> Result<(ActionMap, Vec<String>), ActionsError> {
        if text.len() > MAX_ACTIONS_FILE {
            return Err(ActionsError::TooLarge);
        }
        let doc: BTreeMap<String, Vec<String>> =
            ron::from_str(text).map_err(|e| ActionsError::Parse {
                line: e.span.start.line,
                col: e.span.start.col,
                message: e.code.to_string(),
            })?;
        let mut map = self.defaults.clone();
        let mut warnings = Vec::new();
        for (name, texts) in doc {
            let Some(def) = map.actions.get_mut(&name) else {
                warnings.push(format!("unknown action `{name}` ignored"));
                continue;
            };
            let parsed: Result<Vec<Binding>, String> = texts
                .iter()
                .map(|t| {
                    let b = Binding::parse(t).map_err(|e| e.to_string())?;
                    check_binding_for(def.kind, &b)?;
                    Ok(b)
                })
                .collect();
            match parsed {
                Ok(mut bindings) if bindings.len() <= MAX_BINDINGS => {
                    let mut seen = Vec::with_capacity(bindings.len());
                    bindings.retain(|b| {
                        let fresh = !seen.contains(b);
                        seen.push(*b);
                        fresh
                    });
                    def.bindings = bindings;
                }
                Ok(_) => warnings.push(format!(
                    "action `{name}`: more than {MAX_BINDINGS} bindings; kept the defaults"
                )),
                Err(e) => warnings.push(format!("action `{name}`: {e}; kept the defaults")),
            }
        }
        Ok((map, warnings))
    }

    /// Replaces the loaded asset (hot reload of `input.ron`): the new map
    /// becomes the defaults, the player's rebinding is re-applied on top of
    /// it (see [`ActionSet::import_overrides`] for what is skipped), new
    /// contexts start in their declared state and existing ones keep their
    /// runtime state. Returns the warnings of re-applying the rebinding.
    pub fn replace_defaults(&mut self, map: ActionMap) -> Vec<String> {
        let before = self.snapshot();
        let overrides = self.export_overrides();
        let contexts = map
            .contexts
            .iter()
            .map(|(n, d)| {
                let state = self
                    .contexts
                    .get(n)
                    .copied()
                    .unwrap_or_else(|| ContextState::from(*d));
                (n.clone(), state)
            })
            .collect();
        self.contexts = contexts;
        let known = &self.contexts;
        for p in self.players.values_mut() {
            p.contexts.retain(|n, _| known.contains_key(n));
        }
        self.defaults = map.clone();
        self.map = map;
        let layers = [&mut self.frame, &mut self.fixed].into_iter().chain(
            self.players
                .values_mut()
                .flat_map(|p| [&mut p.frame, &mut p.fixed]),
        );
        for layer in layers {
            layer
                .states
                .retain(|name, _| self.defaults.actions.contains_key(name));
        }
        if let Some(name) = &self.join_action
            && !self.defaults.actions.contains_key(name)
        {
            // The join action was removed: join on any button instead of
            // never.
            self.join_action = None;
        }
        // The document was produced by `export_overrides`, so it parses.
        let warnings = match self.overridden_defaults(&overrides) {
            Ok((map, warnings)) => {
                self.map = map;
                warnings
            }
            Err(e) => vec![e.to_string()],
        };
        self.rebaseline_changed(before);
        warnings
    }

    fn context_mut(&mut self, name: &str) -> Result<&mut ContextState, ActionsError> {
        self.contexts
            .get_mut(name)
            .ok_or_else(|| ActionsError::UnknownContext(name.to_string()))
    }

    /// Enables or disables a context. Actions of a disabled context read as
    /// up; actions whose inputs change hands are re-baselined, so inputs
    /// held across the switch do not fire presses (see the module docs).
    pub fn set_context_enabled(&mut self, name: &str, enabled: bool) -> Result<(), ActionsError> {
        self.context_mut(name)?;
        let before = self.snapshot();
        let ctx = self.context_mut(name)?;
        if ctx.enabled != enabled {
            ctx.enabled = enabled;
            self.rebaseline_changed(before);
        }
        Ok(())
    }

    /// Enables or disables a context for one local player only: its
    /// instances of the context's actions ([`ActionSet::player_sample`])
    /// follow this state while the shared actions and other players keep
    /// the shared one ([`ActionSet::set_context_enabled`]), so one player's
    /// open menu does not swallow the others' gameplay buttons. The player
    /// keeps the override until [`ActionSet::reset_player_contexts`] or
    /// until the context is removed from the map; shared changes of the
    /// context no longer reach it. Re-baselines like a shared change.
    pub fn set_player_context(
        &mut self,
        id: u32,
        name: &str,
        enabled: bool,
    ) -> Result<(), ActionsError> {
        if !self.players.contains_key(&id) {
            return Err(ActionsError::UnknownPlayer(id));
        }
        self.context_mut(name)?;
        let before = self.snapshot();
        if let Some(p) = self.players.get_mut(&id)
            && p.contexts.insert(name.to_string(), enabled) != Some(enabled)
        {
            self.rebaseline_changed(before);
        }
        Ok(())
    }

    /// Is the context enabled for a player (its override, else the shared
    /// state)? The default context `""` always is.
    pub fn player_context_enabled(&self, id: u32, name: &str) -> Result<bool, ActionsError> {
        let p = self
            .players
            .get(&id)
            .ok_or(ActionsError::UnknownPlayer(id))?;
        let shared = self.context_enabled(name)?;
        Ok(p.contexts.get(name).copied().unwrap_or(shared))
    }

    /// Drops a player's context overrides: it follows the shared context
    /// states again.
    pub fn reset_player_contexts(&mut self, id: u32) -> Result<(), ActionsError> {
        let overridden = !self
            .players
            .get(&id)
            .ok_or(ActionsError::UnknownPlayer(id))?
            .contexts
            .is_empty();
        if overridden {
            let before = self.snapshot();
            if let Some(p) = self.players.get_mut(&id) {
                p.contexts.clear();
            }
            self.rebaseline_changed(before);
        }
        Ok(())
    }

    /// Is the context enabled? The default context `""` always is.
    pub fn context_enabled(&self, name: &str) -> Result<bool, ActionsError> {
        if name.is_empty() {
            return Ok(true);
        }
        self.contexts
            .get(name)
            .map(|c| c.enabled)
            .ok_or_else(|| ActionsError::UnknownContext(name.to_string()))
    }

    /// Changes a context's priority (-1000..=1000).
    pub fn set_context_priority(&mut self, name: &str, priority: i32) -> Result<(), ActionsError> {
        if priority.abs() > MAX_CONTEXT_PRIORITY {
            return Err(ActionsError::InvalidContext {
                context: name.to_string(),
                message: format!(
                    "priority must be between -{MAX_CONTEXT_PRIORITY} and {MAX_CONTEXT_PRIORITY}, got {priority}"
                ),
            });
        }
        self.context_mut(name)?;
        let before = self.snapshot();
        let ctx = self.context_mut(name)?;
        if ctx.priority != priority {
            ctx.priority = priority;
            self.rebaseline_changed(before);
        }
        Ok(())
    }

    /// A context's current priority (0 for the default context `""`).
    pub fn context_priority(&self, name: &str) -> Result<i32, ActionsError> {
        if name.is_empty() {
            return Ok(0);
        }
        self.contexts
            .get(name)
            .map(|c| c.priority)
            .ok_or_else(|| ActionsError::UnknownContext(name.to_string()))
    }
}

/// One evaluation of one action (see the module docs for the rules).
fn step_action(def: &ActionDef, mask: &Mask, state: &mut ActionState, eval: &Eval<'_>) {
    let Eval {
        input,
        devices,
        dt,
        clock,
        mode,
    } = *eval;
    let latched = std::mem::take(&mut state.latched);
    let view = View {
        latched: Some(&latched),
        devices,
        ..View::new(input, mask)
    };
    let raw = evaluate_raw(def, &view);
    let down = raw.value.abs() >= def.threshold;
    let was_down = state.sample.down;
    let (mut pressed, mut released) = if was_down {
        // A control held at the previous evaluation and pressed again in
        // this layer was released in between: if the action would have gone
        // up without it, that is a release and a new press.
        let retapped: Vec<Component> = state
            .held
            .iter()
            .copied()
            .filter(|c| view.component_pressed(*c))
            .collect();
        let bounced = !retapped.is_empty() && {
            let lifted = view.with(&retapped, false);
            evaluate_raw(def, &lifted).value.abs() < def.threshold
        };
        (bounced, !down || bounced)
    } else {
        (down || raw.tapped, !down && raw.tapped)
    };
    let previously_held = std::mem::take(&mut state.held);
    for b in &def.bindings {
        held_components(b, &view, &mut state.held);
    }
    state.held.sort_unstable();
    state.held.dedup();
    for b in &def.bindings {
        if let Binding::Chord { modifier, key } = *b
            && view.chord_down(modifier, key)
            && !state.latched.contains(&(modifier, key))
        {
            state.latched.push((modifier, key));
        }
    }

    let silent = mode == Mode::Silent;
    let rebased = state.rebaseline && !silent;
    // A release in a re-baselined evaluation while the controls that held
    // the action are still physically down was caused by the change (a
    // rebinding or a context taking the input), not by the player. Analog
    // holds have no tracked controls and count as caused by it.
    let forced_release = rebased && released && was_down && {
        let unmasked = Mask::default();
        let physical = View {
            devices,
            ..View::new(input, &unmasked)
        };
        previously_held.is_empty() || previously_held.iter().any(|c| physical.component_down(*c))
    };
    if silent {
        pressed = false;
        released = false;
    } else if rebased && pressed {
        // Only controls first pressed after the change press the action:
        // evaluate without the controls held before it (and without analog
        // inputs, whose history is unknown). A control held before it that
        // was released and pressed again since (its press serial changed:
        // a bounce within the frame of the change) is a new press.
        let stale = std::mem::take(&mut state.stale);
        let lifted: Vec<Component> = stale
            .iter()
            .filter(|(c, serial)| press_serial(input, *c) == *serial)
            .map(|(c, _)| *c)
            .collect();
        let fresh = evaluate_raw(def, &view.with(&lifted, true));
        let genuine = fresh.value.abs() >= def.threshold || fresh.tapped;
        if !genuine {
            pressed = false;
            // A suppressed re-press of a held action is no release either.
            if down {
                released = false;
            }
        }
    }
    if silent || state.rebaseline {
        state.rebaseline = false;
        state.stale.clear();
        if !pressed {
            // A hold that started before the re-baseline is not a new hold.
            state.hold_fired = down;
            state.last_press = None;
        }
        // A press buffered before the change (or the pause) is stale.
        state.buffered = None;
    }

    let mut triggered = false;
    match def.interaction {
        Interaction::Press => triggered = pressed,
        Interaction::Tap { max_time } => {
            // A release caused by a binding or context change is no tap.
            if released && !forced_release {
                // Time from the press's evaluation to this one.
                let held_for = if was_down {
                    state.sample.hold_time + dt
                } else {
                    0.0
                };
                triggered = held_for <= max_time;
            }
        }
        Interaction::DoubleTap { max_gap } => {
            if pressed {
                match state.last_press {
                    Some(t) if clock - t <= f64::from(max_gap) => {
                        triggered = true;
                        state.last_press = None;
                    }
                    _ => state.last_press = Some(clock),
                }
            }
        }
        Interaction::Hold { .. } => {}
    }
    let mut hold_time = state.sample.hold_time;
    if pressed {
        hold_time = 0.0;
        state.hold_fired = false;
    } else if down && was_down && !silent {
        hold_time += dt;
    }
    if !down {
        hold_time = 0.0;
        state.hold_fired = false;
    }
    if let Interaction::Hold { time } = def.interaction
        && down
        && !state.hold_fired
        && hold_time >= time
        && !silent
    {
        triggered = true;
        state.hold_fired = true;
    }
    if pressed {
        state.buffered = Some(clock);
    }
    state.sample = ActionSample {
        down,
        pressed,
        released,
        triggered,
        hold_time,
        value: raw.value,
        vector: raw.vector,
    };
}

#[cfg(test)]
mod tests;
