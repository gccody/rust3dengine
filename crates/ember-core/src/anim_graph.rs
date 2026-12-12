//! Animation graphs (`.animgraph.ron`): state machines that decide which clips an
//! [`crate::Animator`] plays, like Unity's Animator Controller or an Unreal AnimGraph state
//! machine.
//!
//! **Why an asset.** Locomotion, attacks and reactions used to be wired up in scripts with
//! `crossfade_animation` calls and hand-made blend spaces, which artists could neither see
//! nor tune. A graph puts that logic in data: *parameters* (floats, ints, bools and
//! triggers) that scripts set, *states* that play a clip or a 1D/2D blend space, and
//! *transitions* between them with conditions on the parameters, crossfade durations and
//! exit times. One graph serves every character rigged like the model it was made for (the
//! clips are referenced by name), the editor draws and edits it as a node graph, and the
//! runtime (`ember_runtime::anim_graph`) evaluates it every frame without allocating.
//!
//! **Layers.** A graph has one or more layers, each its own state machine playing on the
//! animator layer of the same index: layer 0 is the base pose, upper layers override it
//! (optionally only below some bones, the *mask*) or add to it (*additive*), at a weight.
//!
//! **Montage slots.** Above its layers a graph may name *slots* (Unreal's montage slots):
//! scripts play one-shot clips on them (`play_montage("Attack", "UpperBody")`) with a
//! blend in and out, over whatever the state machines play, optionally only below some
//! bones. The full-body slot [`DEFAULT_SLOT`] always exists.
//!
//! **Untrusted data.** Graphs are files users edit by hand and RPC clients write, so
//! [`AnimGraph::validate`] reports every structural problem (unknown states or parameters,
//! duplicate names, conditions that do not fit the parameter's type, non-finite numbers,
//! sizes beyond the limits) and [`parse_graph`] refuses oversized or malformed text. The
//! runtime additionally checks the clip names against the model and skips what it cannot
//! resolve, with a warning, rather than failing the whole graph.

use glam::Vec2;
use serde::{Deserialize, Serialize};

use crate::animation::AnimationEvent;

/// File name suffix of animation graph assets.
pub const ANIM_GRAPH_EXTENSION: &str = ".animgraph.ron";
/// Largest graph file accepted (bytes).
pub const MAX_GRAPH_BYTES: usize = 4 * 1024 * 1024;
/// Most parameters of one graph.
pub const MAX_PARAMETERS: usize = 64;
/// Most layers of one graph (the animator's layer count).
pub const MAX_GRAPH_LAYERS: usize = 8;
/// Most states of one layer.
pub const MAX_STATES: usize = 128;
/// Most transitions of one layer (any-state transitions included).
pub const MAX_TRANSITIONS: usize = 512;
/// Most conditions of one transition.
pub const MAX_CONDITIONS: usize = 8;
/// Most clips of one blend space (the animation crate's `MAX_BLEND_POINTS`).
pub const MAX_GRAPH_BLEND_POINTS: usize = 32;
/// Most montage slots of one graph (the animator's slot layers, the default slot
/// included).
pub const MAX_SLOTS: usize = 8;
/// The full-body montage slot every animator has (unless a graph redefines it).
pub const DEFAULT_SLOT: &str = "Default";
/// Most event markers (notifies) of one graph.
pub const MAX_GRAPH_EVENTS: usize = 1024;
/// Longest parameter, state, layer or event name (characters).
pub const MAX_NAME_LEN: usize = 64;
/// Longest crossfade (seconds).
pub const MAX_TRANSITION_DURATION: f32 = 60.0;
/// Largest exit time (in loops of the state's motion).
pub const MAX_EXIT_TIME: f32 = 1000.0;
/// Largest absolute state speed.
pub const MAX_STATE_SPEED: f32 = 100.0;
/// Integer parameters are stored as `f32`; they are clamped to ±2²⁴, the range in which
/// every integer is exact.
pub const MAX_INT_PARAMETER: i64 = 1 << 24;

/// The type of a graph parameter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ParamKind {
    /// A number (speed, direction).
    #[default]
    Float,
    /// A whole number (weapon slot, combo step).
    Int,
    /// On or off (grounded, crouching).
    Bool,
    /// A one-shot flag (jump, attack): set by a script, consumed by the first transition
    /// that uses it.
    Trigger,
}

impl ParamKind {
    /// Every kind, in menu order.
    pub const ALL: [ParamKind; 4] = [Self::Float, Self::Int, Self::Bool, Self::Trigger];

    /// Display name (also the name scripts and RPC use).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Trigger => "trigger",
        }
    }

    /// The comparisons a condition on this kind may use.
    #[must_use]
    pub fn ops(self) -> &'static [ConditionOp] {
        match self {
            Self::Float => &[ConditionOp::Greater, ConditionOp::Less],
            Self::Int => &[
                ConditionOp::Greater,
                ConditionOp::Less,
                ConditionOp::Equal,
                ConditionOp::NotEqual,
            ],
            Self::Bool => &[ConditionOp::IsTrue, ConditionOp::IsFalse],
            Self::Trigger => &[ConditionOp::IsTrue],
        }
    }

    /// `value` made valid for this kind: bools and triggers become 0 or 1, ints are
    /// rounded and clamped to ±[`MAX_INT_PARAMETER`], non-finite values become 0.
    #[must_use]
    pub fn sanitize(self, value: f32) -> f32 {
        let v = if value.is_finite() { value } else { 0.0 };
        match self {
            Self::Float => v,
            Self::Int => {
                let max = MAX_INT_PARAMETER as f32;
                v.round().clamp(-max, max)
            }
            Self::Bool | Self::Trigger => {
                if v != 0.0 {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }
}

/// A named value of the graph that scripts set and conditions read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimParameter {
    /// Name scripts use (`set_anim_float("speed", 2.0)`).
    pub name: String,
    /// Type.
    pub kind: ParamKind,
    /// Starting value (bools and triggers: 0 or 1).
    pub default: f32,
}

/// One clip of a 1D blend space.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlendPoint1D {
    /// Clip name.
    pub clip: String,
    /// Parameter value at which this clip plays alone.
    pub value: f32,
}

/// One clip of a 2D blend space.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlendPoint2D {
    /// Clip name.
    pub clip: String,
    /// Parameter values (x, y) at which this clip plays alone.
    pub position: Vec2,
}

/// What a state plays.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum AnimMotion {
    /// One clip (empty: nothing, the layer holds the pose below it).
    Clip {
        /// Clip name.
        clip: String,
    },
    /// Clips on a line, blended by one float parameter (idle, walk, run by speed).
    Blend1D {
        /// The float parameter that picks the position on the line.
        parameter: String,
        /// The clips and their positions.
        points: Vec<BlendPoint1D>,
    },
    /// Clips on a plane, blended by two float parameters (strafing by x/y velocity).
    Blend2D {
        /// Parameter of the horizontal axis.
        x: String,
        /// Parameter of the vertical axis.
        y: String,
        /// The clips and their positions.
        points: Vec<BlendPoint2D>,
    },
}

impl Default for AnimMotion {
    fn default() -> Self {
        Self::Clip {
            clip: String::new(),
        }
    }
}

impl AnimMotion {
    /// Short description for the graph's nodes ("Walk", "Blend 1D · speed (3 clips)").
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Clip { clip } if clip.is_empty() => "(empty)".to_string(),
            Self::Clip { clip } => clip.clone(),
            Self::Blend1D { parameter, points } => {
                format!(
                    "Blend 1D · {} ({} clips)",
                    or_unset(parameter),
                    points.len()
                )
            }
            Self::Blend2D { x, y, points } => format!(
                "Blend 2D · {}, {} ({} clips)",
                or_unset(x),
                or_unset(y),
                points.len()
            ),
        }
    }

    /// The clip names this motion plays, in point order.
    #[must_use]
    pub fn clips(&self) -> Vec<&str> {
        match self {
            Self::Clip { clip } if clip.is_empty() => Vec::new(),
            Self::Clip { clip } => vec![clip.as_str()],
            Self::Blend1D { points, .. } => points.iter().map(|p| p.clip.as_str()).collect(),
            Self::Blend2D { points, .. } => points.iter().map(|p| p.clip.as_str()).collect(),
        }
    }

    /// The parameters this motion reads.
    #[must_use]
    pub fn parameters(&self) -> Vec<&str> {
        match self {
            Self::Clip { .. } => Vec::new(),
            Self::Blend1D { parameter, .. } => vec![parameter.as_str()],
            Self::Blend2D { x, y, .. } => vec![x.as_str(), y.as_str()],
        }
    }
}

fn or_unset(name: &str) -> &str {
    if name.is_empty() {
        "(no parameter)"
    } else {
        name
    }
}

/// A node of a layer's state machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimState {
    /// Unique name within the layer (scripts read it with `anim_state(layer)`).
    pub name: String,
    /// What the state plays.
    pub motion: AnimMotion,
    /// Playback speed (negative plays backwards).
    pub speed: f32,
    /// Optional float parameter the speed is multiplied by (empty: none).
    pub speed_parameter: String,
    /// Start over at the end (otherwise hold the last frame).
    pub looping: bool,
    /// Where the editor draws the node.
    pub position: Vec2,
}

impl Default for AnimState {
    fn default() -> Self {
        Self {
            name: String::new(),
            motion: AnimMotion::default(),
            speed: 1.0,
            speed_parameter: String::new(),
            looping: true,
            position: Vec2::ZERO,
        }
    }
}

/// How a condition compares its parameter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConditionOp {
    /// The parameter is above `value`.
    #[default]
    Greater,
    /// The parameter is below `value`.
    Less,
    /// The (int) parameter equals `value`.
    Equal,
    /// The (int) parameter differs from `value`.
    NotEqual,
    /// The bool is on, or the trigger is set (and is then consumed).
    IsTrue,
    /// The bool is off.
    IsFalse,
}

impl ConditionOp {
    /// Display text ("greater than", "is true").
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Greater => ">",
            Self::Less => "<",
            Self::Equal => "=",
            Self::NotEqual => "≠",
            Self::IsTrue => "is true",
            Self::IsFalse => "is false",
        }
    }

    /// Whether the comparison uses the condition's `value`.
    #[must_use]
    pub fn has_value(self) -> bool {
        !matches!(self, Self::IsTrue | Self::IsFalse)
    }

    /// Evaluates the comparison of parameter value `v` against `value`.
    #[must_use]
    pub fn test(self, v: f32, value: f32) -> bool {
        match self {
            Self::Greater => v > value,
            Self::Less => v < value,
            Self::Equal => v == value.round(),
            Self::NotEqual => v != value.round(),
            Self::IsTrue => v != 0.0,
            Self::IsFalse => v == 0.0,
        }
    }
}

/// One test of a transition: every condition of a transition must hold.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimCondition {
    /// Parameter name.
    pub parameter: String,
    /// Comparison.
    pub op: ConditionOp,
    /// Value compared with (floats and ints).
    pub value: f32,
}

/// A transition between two states of a layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimTransition {
    /// Source state ([`ANY_STATE`] or empty: from any state).
    pub from: String,
    /// Destination state.
    pub to: String,
    /// Crossfade duration (seconds; 0 cuts).
    pub duration: f32,
    /// When set, the transition waits until the source state has played this many loops of
    /// its motion (0.9 = 90% of the first loop; values below 1 on a looping state hold at
    /// that point of every loop). Without conditions it then fires on its own.
    pub exit_time: Option<f32>,
    /// Tests on the parameters, all of which must hold.
    pub conditions: Vec<AnimCondition>,
    /// For any-state transitions: may also fire while the destination is already the
    /// current state (restarting it). Off by default, which avoids the classic "stuck at
    /// the first frame" loop.
    pub can_restart: bool,
}

impl Default for AnimTransition {
    fn default() -> Self {
        Self {
            from: String::new(),
            to: String::new(),
            duration: 0.2,
            exit_time: None,
            conditions: Vec::new(),
            can_restart: false,
        }
    }
}

/// Name used for the source of any-state transitions (an empty `from` means the same).
pub const ANY_STATE: &str = "Any State";

impl AnimTransition {
    /// Whether this transition can start from any state.
    #[must_use]
    pub fn is_any_state(&self) -> bool {
        self.from.is_empty() || self.from == ANY_STATE
    }

    /// Short description for lists ("Idle → Walk").
    #[must_use]
    pub fn label(&self) -> String {
        let from = if self.is_any_state() {
            ANY_STATE
        } else {
            &self.from
        };
        format!("{from} → {}", self.to)
    }
}

/// One state machine of a graph, played on the animator layer of the same index.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimLayer {
    /// Display name ("Base", "Upper body").
    pub name: String,
    /// Weight in `0..=1` (the base layer always plays at 1).
    pub weight: f32,
    /// Add the layer's motion to the layers below instead of replacing it.
    pub additive: bool,
    /// Node (bone) names whose subtrees the layer animates; empty animates every node.
    pub mask: Vec<String>,
    /// The state the layer starts in (empty: the first state).
    pub entry: String,
    /// The states.
    pub states: Vec<AnimState>,
    /// The transitions, checked in order (any-state transitions first, then the current
    /// state's); the first that can fire wins.
    pub transitions: Vec<AnimTransition>,
    /// Where the editor draws the "Any State" node.
    pub any_state_position: Vec2,
    /// Where the editor draws the "Entry" node.
    pub entry_position: Vec2,
}

impl Default for AnimLayer {
    fn default() -> Self {
        Self {
            name: "Base".to_string(),
            weight: 1.0,
            additive: false,
            mask: Vec::new(),
            entry: String::new(),
            states: Vec::new(),
            transitions: Vec::new(),
            any_state_position: Vec2::new(-260.0, 120.0),
            entry_position: Vec2::new(-260.0, 0.0),
        }
    }
}

impl AnimLayer {
    /// Index of the state called `name`.
    #[must_use]
    pub fn state_index(&self, name: &str) -> Option<usize> {
        self.states.iter().position(|s| s.name == name)
    }

    /// Index of the entry state (the first state when `entry` is empty or unknown).
    #[must_use]
    pub fn entry_index(&self) -> Option<usize> {
        self.state_index(&self.entry)
            .or_else(|| (!self.states.is_empty()).then_some(0))
    }

    /// A state name based on `base` that no state of the layer uses yet ("Walk", "Walk 2").
    #[must_use]
    pub fn unique_state_name(&self, base: &str) -> String {
        let base = if base.trim().is_empty() {
            "State"
        } else {
            base.trim()
        };
        unique_name(base, |n| self.state_index(n).is_some())
    }

    /// Renames a state and every transition and the entry referring to it.
    pub fn rename_state(&mut self, from: &str, to: &str) {
        for s in &mut self.states {
            if s.name == from {
                s.name = to.to_string();
            }
        }
        for t in &mut self.transitions {
            if t.from == from {
                t.from = to.to_string();
            }
            if t.to == from {
                t.to = to.to_string();
            }
        }
        if self.entry == from {
            self.entry = to.to_string();
        }
    }

    /// Removes a state and every transition from or to it.
    pub fn remove_state(&mut self, name: &str) {
        self.states.retain(|s| s.name != name);
        self.transitions
            .retain(|t| t.to != name && (t.is_any_state() || t.from != name));
        if self.entry == name {
            self.entry.clear();
        }
    }
}

/// `base`, or `base 2`, `base 3`... whichever `taken` does not reject first.
#[must_use]
pub fn unique_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|i| format!("{base} {i}"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| base.to_string())
}

/// A montage slot: a named layer above the graph's layers that plays one-shot clips started
/// by scripts (see the module documentation).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimSlot {
    /// Name scripts play montages on.
    pub name: String,
    /// Bones whose subtrees the slot animates (empty: the whole body).
    pub mask: Vec<String>,
}

/// An animation graph asset (see the module documentation).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnimGraph {
    /// Optional model the graph was made for (the editor lists its clips; any model with
    /// clips of the same names can use the graph).
    pub model: String,
    /// The parameters.
    pub parameters: Vec<AnimParameter>,
    /// The state machines, base layer first.
    pub layers: Vec<AnimLayer>,
    /// Notifies: named markers in clip time; crossing one calls the script hook
    /// `on_animation_event(name)` (in addition to the animator's own markers).
    pub events: Vec<AnimationEvent>,
    /// Montage slots over the layers (besides the implicit full-body [`DEFAULT_SLOT`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<AnimSlot>,
}

impl Default for AnimGraph {
    fn default() -> Self {
        Self {
            model: String::new(),
            parameters: Vec::new(),
            layers: vec![AnimLayer::default()],
            events: Vec::new(),
            slots: Vec::new(),
        }
    }
}

/// A problem found by [`AnimGraph::validate`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GraphIssue {
    /// Where (`layer 0 "Base", state "Walk"`).
    pub at: String,
    /// What is wrong, phrased as what to do about it.
    pub message: String,
}

impl std::fmt::Display for GraphIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.at, self.message)
    }
}

/// Why a graph file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum AnimGraphError {
    /// Larger than [`MAX_GRAPH_BYTES`].
    #[error("animation graph is too large ({0} bytes, at most {MAX_GRAPH_BYTES})")]
    TooLarge(usize),
    /// Not valid RON for a graph.
    #[error("animation graph is not valid: {0}")]
    Parse(String),
    /// The path is not an `.animgraph.ron` project path.
    #[error(
        "`{0}` is not an animation graph path (expected a project path ending in {ANIM_GRAPH_EXTENSION})"
    )]
    BadPath(String),
}

impl AnimGraph {
    /// Index of the parameter called `name`.
    #[must_use]
    pub fn parameter_index(&self, name: &str) -> Option<usize> {
        self.parameters.iter().position(|p| p.name == name)
    }

    /// The parameter called `name`.
    #[must_use]
    pub fn parameter(&self, name: &str) -> Option<&AnimParameter> {
        self.parameters.iter().find(|p| p.name == name)
    }

    /// A parameter name based on `base` that is not taken yet.
    #[must_use]
    pub fn unique_parameter_name(&self, base: &str) -> String {
        unique_name(base, |n| self.parameter_index(n).is_some())
    }

    /// Renames a parameter and every reference to it (conditions, blend spaces, speed
    /// multipliers).
    pub fn rename_parameter(&mut self, from: &str, to: &str) {
        let fix = |s: &mut String| {
            if s == from {
                *s = to.to_string();
            }
        };
        for p in &mut self.parameters {
            fix(&mut p.name);
        }
        for layer in &mut self.layers {
            for s in &mut layer.states {
                fix(&mut s.speed_parameter);
                match &mut s.motion {
                    AnimMotion::Clip { .. } => {}
                    AnimMotion::Blend1D { parameter, .. } => fix(parameter),
                    AnimMotion::Blend2D { x, y, .. } => {
                        fix(x);
                        fix(y);
                    }
                }
            }
            for t in &mut layer.transitions {
                for c in &mut t.conditions {
                    fix(&mut c.parameter);
                }
            }
        }
    }

    /// Every structural problem of the graph (empty when it is sound). Clip names are not
    /// checked here: they depend on the model (see `ember_runtime::anim_graph`).
    #[must_use]
    pub fn validate(&self) -> Vec<GraphIssue> {
        let mut issues = Vec::new();
        let mut push = |at: String, message: String| issues.push(GraphIssue { at, message });
        if self.parameters.len() > MAX_PARAMETERS {
            push(
                "parameters".into(),
                format!(
                    "at most {MAX_PARAMETERS} parameters, found {}",
                    self.parameters.len()
                ),
            );
        }
        for (i, p) in self.parameters.iter().enumerate() {
            let at = format!("parameter \"{}\"", p.name);
            if let Some(m) = name_problem(&p.name) {
                push(at.clone(), m);
            }
            if self.parameters[..i].iter().any(|q| q.name == p.name) {
                push(at.clone(), "another parameter has this name".into());
            }
            if !p.default.is_finite() {
                push(at, "the default value must be a finite number".into());
            }
        }
        if self.layers.is_empty() {
            push("layers".into(), "a graph needs at least one layer".into());
        }
        if self.layers.len() > MAX_GRAPH_LAYERS {
            push(
                "layers".into(),
                format!(
                    "at most {MAX_GRAPH_LAYERS} layers, found {}",
                    self.layers.len()
                ),
            );
        }
        for (li, layer) in self.layers.iter().enumerate() {
            let lat = format!("layer {li} \"{}\"", layer.name);
            if !layer.weight.is_finite() || !(0.0..=1.0).contains(&layer.weight) {
                push(lat.clone(), "the weight must be between 0 and 1".into());
            }
            if layer.states.len() > MAX_STATES {
                push(lat.clone(), format!("at most {MAX_STATES} states"));
            }
            if layer.transitions.len() > MAX_TRANSITIONS {
                push(
                    lat.clone(),
                    format!("at most {MAX_TRANSITIONS} transitions"),
                );
            }
            if !layer.entry.is_empty() && layer.state_index(&layer.entry).is_none() {
                push(
                    lat.clone(),
                    format!("the entry state \"{}\" does not exist", layer.entry),
                );
            }
            for (si, s) in layer.states.iter().enumerate() {
                let at = format!("{lat}, state \"{}\"", s.name);
                if let Some(m) = name_problem(&s.name) {
                    push(at.clone(), m);
                }
                if s.name == ANY_STATE {
                    push(
                        at.clone(),
                        format!("\"{ANY_STATE}\" is reserved; rename the state"),
                    );
                }
                if layer.states[..si].iter().any(|o| o.name == s.name) {
                    push(
                        at.clone(),
                        "another state of this layer has this name".into(),
                    );
                }
                if !s.speed.is_finite() || s.speed.abs() > MAX_STATE_SPEED {
                    push(
                        at.clone(),
                        format!("the speed must be a number within ±{MAX_STATE_SPEED}"),
                    );
                }
                if !s.position.is_finite() {
                    push(at.clone(), "the node position must be finite".into());
                }
                if !s.speed_parameter.is_empty() {
                    self.check_float_parameter(&s.speed_parameter, &at, "speed", &mut push);
                }
                match &s.motion {
                    AnimMotion::Clip { .. } => {}
                    AnimMotion::Blend1D { parameter, points } => {
                        self.check_float_parameter(parameter, &at, "blend", &mut push);
                        check_points(
                            points.len(),
                            points
                                .iter()
                                .map(|p| (p.clip.as_str(), p.value.is_finite())),
                            &at,
                            &mut push,
                        );
                    }
                    AnimMotion::Blend2D { x, y, points } => {
                        self.check_float_parameter(x, &at, "horizontal blend", &mut push);
                        self.check_float_parameter(y, &at, "vertical blend", &mut push);
                        check_points(
                            points.len(),
                            points
                                .iter()
                                .map(|p| (p.clip.as_str(), p.position.is_finite())),
                            &at,
                            &mut push,
                        );
                    }
                }
            }
            for (ti, t) in layer.transitions.iter().enumerate() {
                let at = format!("{lat}, transition {ti} ({})", t.label());
                if !t.is_any_state() && layer.state_index(&t.from).is_none() {
                    push(
                        at.clone(),
                        format!("the source state \"{}\" does not exist", t.from),
                    );
                }
                if layer.state_index(&t.to).is_none() {
                    push(
                        at.clone(),
                        format!("the destination state \"{}\" does not exist", t.to),
                    );
                }
                if !t.duration.is_finite() || !(0.0..=MAX_TRANSITION_DURATION).contains(&t.duration)
                {
                    push(
                        at.clone(),
                        format!("the duration must be between 0 and {MAX_TRANSITION_DURATION} s"),
                    );
                }
                if let Some(e) = t.exit_time
                    && (!e.is_finite() || !(0.0..=MAX_EXIT_TIME).contains(&e))
                {
                    push(
                        at.clone(),
                        format!("the exit time must be between 0 and {MAX_EXIT_TIME}"),
                    );
                }
                if t.exit_time.is_none() && t.conditions.is_empty() {
                    push(
                        at.clone(),
                        "without conditions or an exit time the transition never fires".into(),
                    );
                }
                if t.conditions.len() > MAX_CONDITIONS {
                    push(at.clone(), format!("at most {MAX_CONDITIONS} conditions"));
                }
                for c in &t.conditions {
                    match self.parameter(&c.parameter) {
                        None => push(
                            at.clone(),
                            format!(
                                "the condition's parameter \"{}\" does not exist",
                                c.parameter
                            ),
                        ),
                        Some(p) if !p.kind.ops().contains(&c.op) => push(
                            at.clone(),
                            format!(
                                "\"{}\" is a {} parameter: \"{}\" does not apply to it",
                                p.name,
                                p.kind.label(),
                                c.op.label()
                            ),
                        ),
                        Some(_) => {}
                    }
                    if !c.value.is_finite() {
                        push(at.clone(), "condition values must be finite".into());
                    }
                }
            }
        }
        let implicit = usize::from(!self.slots.iter().any(|s| s.name == DEFAULT_SLOT));
        if self.slots.len() + implicit > MAX_SLOTS {
            push(
                "slots".into(),
                format!("at most {MAX_SLOTS} montage slots (\"{DEFAULT_SLOT}\" included)"),
            );
        }
        for (i, slot) in self.slots.iter().enumerate() {
            let at = format!("slot \"{}\"", slot.name);
            if let Some(m) = name_problem(&slot.name) {
                push(at.clone(), m);
            }
            if self.slots[..i].iter().any(|o| o.name == slot.name) {
                push(at.clone(), "another slot has this name".into());
            }
            if slot
                .mask
                .iter()
                .any(|b| b.trim().is_empty() || b.len() > MAX_NAME_LEN * 4)
            {
                push(at, "mask bone names must be non-empty and short".into());
            }
        }
        if self.events.len() > MAX_GRAPH_EVENTS {
            push(
                "events".into(),
                format!("at most {MAX_GRAPH_EVENTS} event markers"),
            );
        }
        for e in &self.events {
            if !e.time.is_finite() || e.time < 0.0 {
                push(
                    format!("event \"{}\" of clip \"{}\"", e.name, e.clip),
                    "the time must be a finite number of seconds, 0 or more".into(),
                );
            }
            if e.name.is_empty() {
                push(
                    format!("event of clip \"{}\"", e.clip),
                    "event markers need a name".into(),
                );
            }
        }
        issues
    }

    fn check_float_parameter(
        &self,
        name: &str,
        at: &str,
        what: &str,
        push: &mut impl FnMut(String, String),
    ) {
        match self.parameter(name) {
            None if name.is_empty() => {
                push(at.to_string(), format!("pick the {what} parameter"));
            }
            None => push(
                at.to_string(),
                format!("the {what} parameter \"{name}\" does not exist"),
            ),
            Some(p) if !matches!(p.kind, ParamKind::Float | ParamKind::Int) => push(
                at.to_string(),
                format!("the {what} parameter \"{name}\" must be a float or an int"),
            ),
            Some(_) => {}
        }
    }

    /// A graph for a model's clips: one layer with a state per clip laid out in a grid,
    /// the first clip (or one named like an idle) as the entry. A model with walk and run
    /// clips also gets a `speed` parameter, a "Locomotion" blend space from idle through walk
    /// to run, and transitions between it and the idle state, so the common case works
    /// before anything is edited.
    #[must_use]
    pub fn for_clips(model: &str, clips: &[(String, f32)]) -> Self {
        let mut layer = AnimLayer::default();
        let find = |words: &[&str]| {
            clips
                .iter()
                .find(|(n, _)| {
                    let l = n.to_lowercase();
                    words.iter().any(|w| l.contains(w))
                })
                .map(|(n, _)| n.clone())
        };
        let idle = find(&["idle", "survey", "stand", "breath"]);
        let walk = find(&["walk"]);
        let run = find(&["run", "sprint", "jog"]);
        let mut parameters = Vec::new();
        let mut col = 0usize;
        let mut place = |layer: &mut AnimLayer, state: AnimState| {
            let mut state = state;
            state.position = Vec2::new((col % 3) as f32 * 220.0, (col / 3) as f32 * 110.0);
            col += 1;
            layer.states.push(state);
        };
        if let (Some(walk), Some(run)) = (&walk, &run) {
            parameters.push(AnimParameter {
                name: "speed".into(),
                kind: ParamKind::Float,
                default: 0.0,
            });
            let mut points = Vec::new();
            if let Some(idle) = &idle {
                points.push(BlendPoint1D {
                    clip: idle.clone(),
                    value: 0.0,
                });
            }
            points.push(BlendPoint1D {
                clip: walk.clone(),
                value: 1.5,
            });
            points.push(BlendPoint1D {
                clip: run.clone(),
                value: 5.0,
            });
            place(
                &mut layer,
                AnimState {
                    name: "Locomotion".into(),
                    motion: AnimMotion::Blend1D {
                        parameter: "speed".into(),
                        points,
                    },
                    ..AnimState::default()
                },
            );
            layer.entry = "Locomotion".into();
        }
        for (name, _) in clips {
            let state_name = layer.unique_state_name(name);
            place(
                &mut layer,
                AnimState {
                    name: state_name,
                    motion: AnimMotion::Clip { clip: name.clone() },
                    ..AnimState::default()
                },
            );
        }
        if layer.entry.is_empty()
            && let Some(idle) = &idle
        {
            layer.entry = idle.clone();
        }
        Self {
            model: model.to_string(),
            parameters,
            layers: vec![layer],
            events: Vec::new(),
            slots: Vec::new(),
        }
    }
}

fn name_problem(name: &str) -> Option<String> {
    if name.trim().is_empty() {
        Some("give it a name".into())
    } else if name.chars().count() > MAX_NAME_LEN {
        Some(format!("names are at most {MAX_NAME_LEN} characters"))
    } else if name.chars().any(char::is_control) {
        Some("names cannot contain control characters".into())
    } else {
        None
    }
}

fn check_points<'a>(
    count: usize,
    points: impl Iterator<Item = (&'a str, bool)>,
    at: &str,
    push: &mut impl FnMut(String, String),
) {
    if count == 0 {
        push(
            at.to_string(),
            "add at least one clip to the blend space".into(),
        );
    }
    if count > MAX_GRAPH_BLEND_POINTS {
        push(
            at.to_string(),
            format!("a blend space holds at most {MAX_GRAPH_BLEND_POINTS} clips"),
        );
    }
    for (clip, finite) in points {
        if clip.is_empty() {
            push(at.to_string(), "every blend point needs a clip".into());
        }
        if !finite {
            push(at.to_string(), "blend positions must be finite".into());
        }
    }
}

/// Checks that `path` is a normalized project path ending in [`ANIM_GRAPH_EXTENSION`].
///
/// # Errors
/// [`AnimGraphError::BadPath`] otherwise.
pub fn graph_path(path: &str) -> Result<String, AnimGraphError> {
    let p = crate::assets::normalize_path(path)
        .map_err(|_| AnimGraphError::BadPath(path.to_string()))?;
    if p.ends_with(ANIM_GRAPH_EXTENSION) && p.len() > ANIM_GRAPH_EXTENSION.len() {
        Ok(p)
    } else {
        Err(AnimGraphError::BadPath(path.to_string()))
    }
}

/// Parses graph RON text (size-checked; unknown fields are errors so typos surface).
///
/// # Errors
/// [`AnimGraphError::TooLarge`] or [`AnimGraphError::Parse`].
pub fn parse_graph(text: &str) -> Result<AnimGraph, AnimGraphError> {
    if text.len() > MAX_GRAPH_BYTES {
        return Err(AnimGraphError::TooLarge(text.len()));
    }
    ron::Options::default()
        .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
        .from_str(text)
        .map_err(|e| AnimGraphError::Parse(e.to_string()))
}

/// The RON text of a graph (pretty, stable field order).
///
/// # Errors
/// [`AnimGraphError::Parse`] when serialization fails (it does not for valid data).
pub fn graph_to_ron(graph: &AnimGraph) -> Result<String, AnimGraphError> {
    let config = ron::ser::PrettyConfig::default()
        .struct_names(false)
        .indentor("  ".to_string())
        .extensions(ron::extensions::Extensions::IMPLICIT_SOME);
    ron::ser::to_string_pretty(graph, config).map_err(|e| AnimGraphError::Parse(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locomotion() -> AnimGraph {
        AnimGraph::for_clips(
            "models/fox.glb",
            &[
                ("Survey".into(), 3.4),
                ("Walk".into(), 0.7),
                ("Run".into(), 0.6),
            ],
        )
    }

    #[test]
    fn generated_graphs_are_sound_and_round_trip() {
        let g = locomotion();
        assert!(g.validate().is_empty(), "{:?}", g.validate());
        let layer = &g.layers[0];
        assert_eq!(layer.entry, "Locomotion");
        assert_eq!(layer.states.len(), 4);
        assert_eq!(
            layer.states[0].motion.clips(),
            vec!["Survey", "Walk", "Run"]
        );
        assert_eq!(g.parameters[0].name, "speed");
        let text = graph_to_ron(&g).unwrap();
        assert_eq!(parse_graph(&text).unwrap(), g);
        // Missing fields take their defaults.
        let partial = parse_graph("(layers: [(states: [(name: \"A\")])])").unwrap();
        assert_eq!(partial.layers[0].states[0].speed, 1.0);
        assert!(partial.layers[0].states[0].looping);
        assert_eq!(partial.layers[0].entry_index(), Some(0));
        // A model without locomotion clips gets one state per clip.
        let g = AnimGraph::for_clips("a.glb", &[("Wave".into(), 1.0), ("Idle".into(), 1.0)]);
        assert_eq!(g.layers[0].entry, "Idle");
        assert!(g.parameters.is_empty());
    }

    #[test]
    fn montage_slots_round_trip_and_are_validated() {
        let mut g = locomotion();
        g.slots.push(AnimSlot {
            name: "UpperBody".into(),
            mask: vec!["Spine".into()],
        });
        assert!(g.validate().is_empty(), "{:?}", g.validate());
        let text = graph_to_ron(&g).unwrap();
        assert!(text.contains("UpperBody"));
        assert_eq!(parse_graph(&text).unwrap(), g);
        // Graphs without slots write none (older files stay unchanged).
        assert!(!graph_to_ron(&locomotion()).unwrap().contains("slots"));
        // Duplicates, empty names and masks, too many slots.
        g.slots.push(AnimSlot {
            name: "UpperBody".into(),
            mask: vec![" ".into()],
        });
        g.slots.push(AnimSlot::default());
        let issues: Vec<String> = g.validate().iter().map(|i| i.to_string()).collect();
        assert!(
            issues.iter().any(|i| i.contains("another slot")),
            "{issues:?}"
        );
        assert!(issues.iter().any(|i| i.contains("mask bone")), "{issues:?}");
        assert!(
            issues.iter().any(|i| i.contains("give it a name")),
            "{issues:?}"
        );
        g.slots = (0..MAX_SLOTS)
            .map(|i| AnimSlot {
                name: format!("S{i}"),
                mask: Vec::new(),
            })
            .collect();
        // Seven named slots and the implicit default one fit; eight do not.
        assert!(g.validate().iter().any(|i| i.at == "slots"));
        g.slots[0].name = DEFAULT_SLOT.into();
        assert!(g.validate().is_empty(), "{:?}", g.validate());
    }

    #[test]
    fn hostile_text_is_refused() {
        assert!(matches!(
            parse_graph(&" ".repeat(MAX_GRAPH_BYTES + 1)),
            Err(AnimGraphError::TooLarge(_))
        ));
        assert!(matches!(
            parse_graph("(layers: 3)"),
            Err(AnimGraphError::Parse(_))
        ));
        assert!(matches!(
            parse_graph("(layerz: [])"),
            Err(AnimGraphError::Parse(_))
        ));
        assert!(graph_path("anim/hero.animgraph.ron").is_ok());
        assert!(graph_path("../x.animgraph.ron").is_err());
        assert!(graph_path("anim/hero.ron").is_err());
        assert!(graph_path(".animgraph.ron").is_err());
    }

    #[test]
    fn validation_reports_every_problem() {
        let mut g = locomotion();
        g.parameters.push(AnimParameter {
            name: "jump".into(),
            kind: ParamKind::Trigger,
            default: 0.0,
        });
        g.parameters.push(AnimParameter {
            name: "speed".into(),
            kind: ParamKind::Bool,
            default: f32::NAN,
        });
        let layer = &mut g.layers[0];
        layer.weight = 2.0;
        layer.entry = "Nowhere".into();
        layer.states.push(AnimState {
            name: "Walk".into(),
            speed: f32::INFINITY,
            speed_parameter: "jump".into(),
            ..AnimState::default()
        });
        layer.states.push(AnimState {
            name: "Strafe".into(),
            motion: AnimMotion::Blend2D {
                x: "vx".into(),
                y: String::new(),
                points: vec![],
            },
            ..AnimState::default()
        });
        layer.transitions.push(AnimTransition {
            from: "Ghost".into(),
            to: "Walk".into(),
            duration: -1.0,
            exit_time: Some(f32::NAN),
            conditions: vec![AnimCondition {
                parameter: "jump".into(),
                op: ConditionOp::Greater,
                value: 0.0,
            }],
            can_restart: false,
        });
        layer.transitions.push(AnimTransition {
            from: ANY_STATE.into(),
            to: "Walk".into(),
            ..AnimTransition::default()
        });
        let issues = g.validate();
        let text: Vec<String> = issues.iter().map(ToString::to_string).collect();
        let has = |needle: &str| text.iter().any(|t| t.contains(needle));
        assert!(has("another parameter has this name"), "{text:#?}");
        assert!(has("default value must be a finite"));
        assert!(has("weight must be between 0 and 1"));
        assert!(has("entry state \"Nowhere\""));
        assert!(has("another state of this layer"));
        assert!(has("speed must be a number"));
        assert!(has("speed parameter \"jump\" must be a float"));
        assert!(has("horizontal blend parameter \"vx\" does not exist"));
        assert!(has("pick the vertical blend parameter"));
        assert!(has("add at least one clip"));
        assert!(has("source state \"Ghost\""));
        assert!(has("duration must be between"));
        assert!(has("exit time must be between"));
        assert!(has("\"jump\" is a trigger parameter"));
        assert!(has("never fires"));
    }

    #[test]
    fn renames_and_removals_follow_references() {
        let mut g = locomotion();
        g.layers[0].transitions.push(AnimTransition {
            from: "Locomotion".into(),
            to: "Walk".into(),
            conditions: vec![AnimCondition {
                parameter: "speed".into(),
                op: ConditionOp::Greater,
                value: 1.0,
            }],
            ..AnimTransition::default()
        });
        g.rename_parameter("speed", "velocity");
        assert_eq!(g.parameters[0].name, "velocity");
        assert_eq!(
            g.layers[0].transitions[0].conditions[0].parameter,
            "velocity"
        );
        assert_eq!(g.layers[0].states[0].motion.parameters(), vec!["velocity"]);
        g.layers[0].rename_state("Locomotion", "Move");
        assert_eq!(g.layers[0].entry, "Move");
        assert_eq!(g.layers[0].transitions[0].from, "Move");
        assert!(g.validate().is_empty(), "{:?}", g.validate());
        g.layers[0].remove_state("Walk");
        assert!(g.layers[0].transitions.is_empty());
        assert_eq!(g.layers[0].unique_state_name("Move"), "Move 2");
        assert_eq!(g.unique_parameter_name("velocity"), "velocity 2");
    }

    #[test]
    fn parameter_kinds_sanitize_and_conditions_compare() {
        assert_eq!(ParamKind::Int.sanitize(2.6), 3.0);
        assert_eq!(ParamKind::Int.sanitize(1e30), MAX_INT_PARAMETER as f32);
        assert_eq!(ParamKind::Bool.sanitize(0.3), 1.0);
        assert_eq!(ParamKind::Trigger.sanitize(0.0), 0.0);
        assert_eq!(ParamKind::Float.sanitize(f32::NAN), 0.0);
        assert!(ConditionOp::Greater.test(2.0, 1.0));
        assert!(!ConditionOp::Less.test(2.0, 1.0));
        assert!(ConditionOp::Equal.test(3.0, 3.2));
        assert!(ConditionOp::NotEqual.test(2.0, 3.0));
        assert!(ConditionOp::IsTrue.test(1.0, 0.0));
        assert!(ConditionOp::IsFalse.test(0.0, 0.0));
        for kind in ParamKind::ALL {
            assert!(!kind.ops().is_empty());
        }
    }
}
