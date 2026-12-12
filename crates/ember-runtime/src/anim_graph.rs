//! Evaluation of animation graphs ([`AnimGraph`], `.animgraph.ron`): the state machines an
//! [`ember_core::Animator`] with a `graph` plays.
//!
//! **Compiling.** A graph names clips, states and parameters; every frame must not look
//! names up. When an animator starts, its graph is compiled against the animator's clip
//! library ([`CompiledGraph`], shared by every animator with the same graph and model):
//! names become indices, blend states become [`BlendSpace`]s, layer masks become bone masks.
//! What cannot be resolved (a clip the model lacks, a transition to an unknown state, a
//! condition on an unknown parameter) is skipped and reported once in the engine log, so a
//! half-finished graph still plays what it can, the way an artist iterating on it expects.
//!
//! **Running.** Each animator keeps a [`GraphRuntime`]: its parameter values and, per layer,
//! the current state, how many loops of it have played and the running transition. Before
//! the animation player advances, [`GraphRuntime::step`] checks the transitions of every
//! layer (any-state transitions first, then the current state's, in file order; the first
//! whose exit time and conditions hold fires and consumes the triggers it tested), feeds
//! the parameters to the blend spaces and the states' speeds, and starts the destination
//! state from its first frame with a crossfade ([`ember_animation::Layer::crossfade_restart`]).
//! After the player advanced, [`GraphRuntime::after_advance`] accumulates the state's
//! played loops from the playback's own time step, so exit times follow speed changes,
//! reversed playback and blend spaces whose cycle length changes with their weights.
//!
//! **Determinism and cost.** Evaluation reads and writes only the animator's own runtime,
//! in fixed order, so it runs on the animation system's thread pool with the rest of the
//! sampling and gives the same result on any thread count. Once a state was entered, a
//! step allocates nothing (`tests/animation_alloc.rs` covers graph-driven crowds).

use std::sync::Arc;

use ember_animation::{
    AnimationPlayer, BLEND_SPACE_BASE, BlendMode, BlendPoint, BlendSpace, Clip, EvalOptions,
    MAX_BLEND_SPACES, MAX_LAYERS, Pose, evaluate,
};
use ember_core::AnimationEvent;
use ember_core::anim_graph::{AnimGraph, AnimMotion, ConditionOp, MAX_STATE_SPEED, ParamKind};
use ember_core::glam::Vec2;
use serde::Serialize;

use crate::animation::ClipLibrary;

/// Motion index of a state that plays nothing.
const NO_MOTION: usize = usize::MAX;

/// A parameter of a compiled graph.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledParam {
    /// Name.
    pub name: String,
    /// Type.
    pub kind: ParamKind,
    /// Starting value (sanitized for the type).
    pub default: f32,
}

/// What a compiled state plays.
#[derive(Clone, Debug, PartialEq)]
pub enum CompiledMotion {
    /// Nothing (an empty state, or one whose clip the model lacks): the layer fades out.
    None,
    /// One clip of the library.
    Clip(usize),
    /// A blend space and the parameters of its axes (`None`: the axis stays at 0).
    Blend {
        /// The blend space (clip indices of the library).
        space: BlendSpace,
        /// Parameter of the x axis.
        x: Option<usize>,
        /// Parameter of the y axis.
        y: Option<usize>,
    },
}

/// A compiled state.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledState {
    /// Name.
    pub name: String,
    /// What it plays.
    pub motion: CompiledMotion,
    /// Speed (finite, within ±[`MAX_STATE_SPEED`]).
    pub speed: f32,
    /// Float parameter the speed is multiplied by.
    pub speed_param: Option<usize>,
    /// Loops?
    pub looping: bool,
}

/// A compiled condition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompiledCondition {
    /// Parameter index.
    pub param: usize,
    /// Comparison.
    pub op: ConditionOp,
    /// Compared value.
    pub value: f32,
}

/// A compiled transition.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledTransition {
    /// Index of the transition in the layer's list of the graph file.
    pub index: usize,
    /// Source state (`None`: any state).
    pub from: Option<usize>,
    /// Destination state.
    pub to: usize,
    /// Crossfade seconds.
    pub duration: f32,
    /// Loops of the source state that must have played.
    pub exit_time: Option<f32>,
    /// Every condition must hold.
    pub conditions: Vec<CompiledCondition>,
    /// Any-state transition that may restart its destination.
    pub can_restart: bool,
}

/// A compiled layer.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledLayer {
    /// Display name.
    pub name: String,
    /// Weight in `0..=1`.
    pub weight: f32,
    /// Additive?
    pub additive: bool,
    /// Bone mask (`None`: every node).
    pub mask: Option<Vec<bool>>,
    /// Entry state.
    pub entry: Option<usize>,
    /// States in file order.
    pub states: Vec<CompiledState>,
    /// Valid transitions.
    pub transitions: Vec<CompiledTransition>,
    /// Any-state transitions (indices into `transitions`), in order.
    any: Vec<usize>,
    /// Each state's outgoing transitions (indices into `transitions`), in order.
    outgoing: Vec<Vec<usize>>,
}

/// An animation graph resolved against one clip library (see the module documentation).
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledGraph {
    /// Parameters in file order.
    pub params: Vec<CompiledParam>,
    /// Layers (at most the player's layer count).
    pub layers: Vec<CompiledLayer>,
    /// The graph's event markers (notifies).
    pub events: Vec<AnimationEvent>,
    /// The graph's montage slots with their bone masks (`None`: the whole body), resolved
    /// for the model; slots whose bones it lacks are left out (with a warning).
    pub slots: Vec<(String, Option<Vec<bool>>)>,
    /// What could not be resolved (reported once when the graph is first used).
    pub warnings: Vec<String>,
}

impl CompiledGraph {
    /// Compiles `graph` for the clips of `library` (see the module documentation).
    #[must_use]
    pub fn compile(graph: &AnimGraph, library: &ClipLibrary) -> Self {
        let mut warnings: Vec<String> = graph.validate().iter().map(ToString::to_string).collect();
        let params: Vec<CompiledParam> = graph
            .parameters
            .iter()
            .take(ember_core::anim_graph::MAX_PARAMETERS)
            .map(|p| CompiledParam {
                name: p.name.clone(),
                kind: p.kind,
                default: p.kind.sanitize(p.default),
            })
            .collect();
        let param = |name: &str| params.iter().position(|p| p.name == name);
        let float_param = |name: &str| {
            param(name).filter(|&i| matches!(params[i].kind, ParamKind::Float | ParamKind::Int))
        };
        let clip = |name: &str, warnings: &mut Vec<String>, at: &str| {
            let found = library.clip_index(name);
            if found.is_none() && !name.is_empty() {
                warnings.push(format!(
                    "{at}: the model has no clip \"{name}\" (clips: {})",
                    library.clip_names().join(", ")
                ));
            }
            found
        };
        let mut layers = Vec::new();
        for (li, layer) in graph.layers.iter().take(MAX_LAYERS).enumerate() {
            let lat = format!("layer {li} \"{}\"", layer.name);
            let mask = if layer.mask.is_empty() {
                None
            } else {
                match library.subtree_mask(&layer.mask.join(",")) {
                    Ok(m) => m,
                    Err(e) => {
                        warnings.push(format!("{lat}: {e}"));
                        None
                    }
                }
            };
            let mut states = Vec::with_capacity(layer.states.len());
            for s in layer.states.iter().take(ember_core::anim_graph::MAX_STATES) {
                let at = format!("{lat}, state \"{}\"", s.name);
                let motion = match &s.motion {
                    AnimMotion::Clip { clip: name } => clip(name, &mut warnings, &at)
                        .map_or(CompiledMotion::None, CompiledMotion::Clip),
                    AnimMotion::Blend1D { parameter, points } => blend(
                        points
                            .iter()
                            .map(|p| (p.clip.as_str(), Vec2::new(p.value, 0.0))),
                        float_param(parameter),
                        None,
                        &mut |n| clip(n, &mut warnings, &at),
                    )
                    .unwrap_or_else(|e| {
                        warnings.push(format!("{at}: {e}"));
                        CompiledMotion::None
                    }),
                    AnimMotion::Blend2D { x, y, points } => blend(
                        points.iter().map(|p| (p.clip.as_str(), p.position)),
                        float_param(x),
                        float_param(y),
                        &mut |n| clip(n, &mut warnings, &at),
                    )
                    .unwrap_or_else(|e| {
                        warnings.push(format!("{at}: {e}"));
                        CompiledMotion::None
                    }),
                };
                let speed = if s.speed.is_finite() {
                    s.speed.clamp(-MAX_STATE_SPEED, MAX_STATE_SPEED)
                } else {
                    1.0
                };
                states.push(CompiledState {
                    name: s.name.clone(),
                    motion,
                    speed,
                    speed_param: float_param(&s.speed_parameter),
                    looping: s.looping,
                });
            }
            let state = |name: &str| states.iter().position(|s| s.name == name);
            let mut transitions = Vec::new();
            for (ti, t) in layer
                .transitions
                .iter()
                .enumerate()
                .take(ember_core::anim_graph::MAX_TRANSITIONS)
            {
                let from = if t.is_any_state() {
                    None
                } else {
                    match state(&t.from) {
                        Some(s) => Some(s),
                        None => continue,
                    }
                };
                let Some(to) = state(&t.to) else {
                    continue;
                };
                let mut conditions = Vec::new();
                let mut valid = true;
                for c in t
                    .conditions
                    .iter()
                    .take(ember_core::anim_graph::MAX_CONDITIONS)
                {
                    match param(&c.parameter) {
                        Some(p) if params[p].kind.ops().contains(&c.op) && c.value.is_finite() => {
                            conditions.push(CompiledCondition {
                                param: p,
                                op: c.op,
                                value: c.value,
                            });
                        }
                        _ => valid = false,
                    }
                }
                let exit_time = t.exit_time.filter(|e| e.is_finite() && *e >= 0.0);
                if !valid || (conditions.is_empty() && exit_time.is_none()) {
                    // Reported by `validate`; a broken transition never fires.
                    continue;
                }
                let duration = if t.duration.is_finite() {
                    t.duration
                        .clamp(0.0, ember_core::anim_graph::MAX_TRANSITION_DURATION)
                } else {
                    0.0
                };
                transitions.push(CompiledTransition {
                    index: ti,
                    from,
                    to,
                    duration,
                    exit_time,
                    conditions,
                    can_restart: t.can_restart,
                });
            }
            let any = (0..transitions.len())
                .filter(|&i| transitions[i].from.is_none())
                .collect();
            let outgoing = (0..states.len())
                .map(|s| {
                    (0..transitions.len())
                        .filter(|&i| transitions[i].from == Some(s))
                        .collect()
                })
                .collect();
            let weight = if li == 0 {
                1.0
            } else if layer.weight.is_finite() {
                layer.weight.clamp(0.0, 1.0)
            } else {
                1.0
            };
            layers.push(CompiledLayer {
                name: layer.name.clone(),
                weight,
                additive: li > 0 && layer.additive,
                mask,
                entry: layer.entry_index().filter(|&e| e < states.len()),
                states,
                transitions,
                any,
                outgoing,
            });
        }
        let mut slots = Vec::new();
        for slot in graph.slots.iter().take(ember_core::anim_graph::MAX_SLOTS) {
            if slot.name.trim().is_empty() || slots.iter().any(|(n, _)| *n == slot.name) {
                continue;
            }
            match library.subtree_mask(&slot.mask.join(",")) {
                Ok(mask) => slots.push((slot.name.clone(), mask)),
                Err(e) => warnings.push(format!("slot \"{}\": {e}", slot.name)),
            }
        }
        warnings.dedup();
        Self {
            params,
            layers,
            slots,
            events: graph
                .events
                .iter()
                .filter(|e| e.time.is_finite() && e.time >= 0.0 && !e.name.is_empty())
                .take(ember_core::anim_graph::MAX_GRAPH_EVENTS)
                .cloned()
                .collect(),
            warnings,
        }
    }

    /// Index of the parameter called `name`.
    #[must_use]
    pub fn param_index(&self, name: &str) -> Option<usize> {
        self.params.iter().position(|p| p.name == name)
    }
}

/// Builds a blend motion from `(clip name, position)` points; points whose clip is
/// unknown are left out.
fn blend<'a>(
    points: impl Iterator<Item = (&'a str, Vec2)>,
    x: Option<usize>,
    y: Option<usize>,
    clip: &mut dyn FnMut(&str) -> Option<usize>,
) -> Result<CompiledMotion, String> {
    let mut resolved = Vec::new();
    for (name, position) in points {
        if let Some(c) = clip(name) {
            resolved.push(BlendPoint { clip: c, position });
        }
    }
    if resolved.is_empty() {
        return Err("the blend space has no clip of the model".to_string());
    }
    let space = BlendSpace::new(resolved).map_err(|e| format!("blend space: {e}"))?;
    Ok(CompiledMotion::Blend { space, x, y })
}

/// A running transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveTransition {
    /// Index into the compiled layer's `transitions`.
    pub transition: usize,
    /// Seconds of the crossfade done.
    pub elapsed: f32,
    /// Crossfade length.
    pub duration: f32,
    /// The state it leaves (`None`: the layer played no state).
    pub from: Option<usize>,
}

/// Per-layer state of a running graph.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayerRun {
    /// Current state.
    pub state: Option<usize>,
    /// Loops of the current state's motion played since it was entered.
    pub normalized: f32,
    /// `normalized` before the last advance.
    prev_normalized: f32,
    /// The crossfade into the current state, while it runs.
    pub transition: Option<ActiveTransition>,
}

/// The running graph of one animator (see the module documentation).
#[derive(Debug)]
pub struct GraphRuntime {
    /// Project path of the graph.
    pub path: String,
    /// The compiled graph.
    pub graph: Arc<CompiledGraph>,
    /// Parameter values, by parameter index.
    pub values: Vec<f32>,
    /// One entry per compiled layer.
    pub layers: Vec<LayerRun>,
    /// Player motion index of every state, per layer ([`NO_MOTION`]: none).
    motions: Vec<Vec<usize>>,
}

/// Whether a state that has played `now` loops (`prev` before the last advance) has reached
/// exit time `exit`.
fn exit_reached(prev: f32, now: f32, exit: f32, looping: bool) -> bool {
    if !looping || exit >= 1.0 {
        return now >= exit;
    }
    // Below one loop on a looping state: at that point of every loop (also when a long
    // frame jumped over it into the next loop).
    now.fract() >= exit || now.floor() > prev.floor()
}

impl GraphRuntime {
    /// Starts `graph` on `player`: registers its blend spaces (named after their states in
    /// `blend_names`, so scripts can address them too), sets up the layers and enters each
    /// layer's entry state.
    pub fn new(
        path: &str,
        graph: Arc<CompiledGraph>,
        player: &mut AnimationPlayer,
        blend_names: &mut Vec<String>,
        library: &ClipLibrary,
    ) -> Self {
        let mut motions = Vec::with_capacity(graph.layers.len());
        for layer in &graph.layers {
            let mut layer_motions = Vec::with_capacity(layer.states.len());
            for s in &layer.states {
                let motion = match &s.motion {
                    CompiledMotion::None => NO_MOTION,
                    CompiledMotion::Clip(c) => *c,
                    CompiledMotion::Blend { space, .. } => {
                        if blend_names.len() >= MAX_BLEND_SPACES {
                            NO_MOTION
                        } else {
                            match player.add_blend_space(space.clone()) {
                                Some(m) => {
                                    let taken = |n: &str| {
                                        library.clip_index(n).is_some()
                                            || blend_names.iter().any(|b| b == n)
                                    };
                                    let name = if taken(&s.name) {
                                        ember_core::anim_graph::unique_name(
                                            &format!("{}/{}", layer.name, s.name),
                                            taken,
                                        )
                                    } else {
                                        s.name.clone()
                                    };
                                    blend_names.push(name);
                                    debug_assert_eq!(m, BLEND_SPACE_BASE + blend_names.len() - 1);
                                    m
                                }
                                None => NO_MOTION,
                            }
                        }
                    }
                };
                layer_motions.push(motion);
            }
            motions.push(layer_motions);
        }
        let mut runtime = Self {
            path: path.to_string(),
            values: graph.params.iter().map(|p| p.default).collect(),
            layers: vec![LayerRun::default(); graph.layers.len()],
            motions,
            graph,
        };
        for li in 0..runtime.graph.layers.len() {
            let layer = &runtime.graph.layers[li];
            if let Some(l) = player.layer_mut(li) {
                l.set_weight(layer.weight);
                l.set_mode(if layer.additive {
                    BlendMode::Additive
                } else {
                    BlendMode::Override
                });
                l.set_mask(layer.mask.clone());
            }
            if let Some(entry) = layer.entry {
                runtime.enter(player, li, entry, 0.0, None);
            }
        }
        runtime
    }

    /// Enters `state` of layer `li` with a crossfade of `duration` seconds (`via`: the
    /// transition taken, for debugging).
    fn enter(
        &mut self,
        player: &mut AnimationPlayer,
        li: usize,
        state: usize,
        duration: f32,
        via: Option<usize>,
    ) {
        enter(
            &self.graph,
            &self.motions,
            &self.values,
            &mut self.layers,
            player,
            (li, state),
            duration,
            via,
        );
    }

    /// Takes the transitions whose time has come and feeds the parameters to the current
    /// states (see the module documentation). Called before the player advances.
    pub fn step(&mut self, player: &mut AnimationPlayer) {
        // Borrowed field by field: the compiled graph is shared by a crowd, so it is only
        // read (no reference-count traffic on the thread pool).
        let Self {
            graph,
            values,
            layers,
            motions,
            ..
        } = self;
        let graph: &CompiledGraph = graph;
        for li in 0..layers.len() {
            let Some(current) = layers[li].state else {
                continue;
            };
            let layer = &graph.layers[li];
            let run = layers[li];
            let looping = layer.states.get(current).is_some_and(|s| s.looping);
            let outgoing = layer.outgoing.get(current).map_or(&[][..], Vec::as_slice);
            let mut chosen = None;
            for &ti in layer.any.iter().chain(outgoing) {
                let t = &layer.transitions[ti];
                if t.from.is_none() && t.to == current && !t.can_restart {
                    continue;
                }
                if let Some(exit) = t.exit_time
                    && !exit_reached(run.prev_normalized, run.normalized, exit, looping)
                {
                    continue;
                }
                let holds = t.conditions.iter().all(|c| {
                    let v = values.get(c.param).copied().unwrap_or(0.0);
                    c.op.test(v, c.value)
                });
                if holds {
                    chosen = Some(ti);
                    break;
                }
            }
            if let Some(ti) = chosen {
                let t = &layer.transitions[ti];
                for c in &t.conditions {
                    if graph.params.get(c.param).map(|p| p.kind) == Some(ParamKind::Trigger)
                        && let Some(v) = values.get_mut(c.param)
                    {
                        *v = 0.0;
                    }
                }
                enter(
                    graph,
                    motions,
                    values,
                    layers,
                    player,
                    (li, t.to),
                    t.duration,
                    Some(ti),
                );
            }
            let Some(state) = layers[li].state else {
                continue;
            };
            update_blend(graph, motions, values, player, li, state);
            let motion = motions[li][state];
            let speed = state_speed(graph, values, li, state);
            if let Some(p) = player
                .layer_mut(li)
                .and_then(|l| l.current_mut())
                .filter(|p| p.clip == motion)
            {
                p.speed = speed;
            }
        }
    }

    /// Accumulates the loops the current states played during the player's last advance
    /// (by `dt` seconds of animation time) and the progress of running crossfades.
    pub fn after_advance(&mut self, player: &AnimationPlayer, dt: f32, clips: &[Clip]) {
        for (li, run) in self.layers.iter_mut().enumerate() {
            let Some(state) = run.state else {
                continue;
            };
            run.prev_normalized = run.normalized;
            let motion = self.motions[li][state];
            let playback = player
                .layer(li)
                .and_then(|l| l.current())
                .filter(|p| p.clip == motion && motion != NO_MOTION);
            match playback {
                Some(p) => match player.motion_duration(motion, clips) {
                    Some(d) if d > 0.0 => run.normalized += p.last_delta.abs() / d,
                    // A single pose: done at once.
                    _ => run.normalized = run.normalized.max(1.0),
                },
                // Nothing plays: the state counts as done.
                None => run.normalized = run.normalized.max(1.0),
            }
            if let Some(t) = &mut run.transition {
                t.elapsed += dt.abs();
                if t.elapsed >= t.duration {
                    run.transition = None;
                }
            }
        }
    }

    /// Index of parameter `name`, or an error listing the graph's parameters.
    ///
    /// # Errors
    /// The parameter does not exist.
    pub fn param(&self, name: &str) -> Result<usize, String> {
        self.graph.param_index(name).ok_or_else(|| {
            let names: Vec<&str> = self.graph.params.iter().map(|p| p.name.as_str()).collect();
            if names.is_empty() {
                format!("the animation graph `{}` has no parameters", self.path)
            } else {
                format!(
                    "unknown animation parameter `{name}` (parameters of `{}`: {})",
                    self.path,
                    names.join(", ")
                )
            }
        })
    }

    /// Sets parameter `name`, which must be of kind `kind` (ints may also be set as floats
    /// and floats as ints). The value is sanitized for the parameter's type.
    ///
    /// # Errors
    /// Unknown parameter or wrong type.
    pub fn set(&mut self, name: &str, kind: ParamKind, value: f32) -> Result<(), String> {
        let i = self.param(name)?;
        let p = &self.graph.params[i];
        let numeric = |k: ParamKind| matches!(k, ParamKind::Float | ParamKind::Int);
        if p.kind != kind && !(numeric(p.kind) && numeric(kind)) {
            return Err(format!(
                "animation parameter `{name}` is a {}: use {}",
                p.kind.label(),
                setter(p.kind)
            ));
        }
        self.values[i] = p.kind.sanitize(value);
        Ok(())
    }

    /// The value of parameter `name` (bools and triggers: 0 or 1).
    ///
    /// # Errors
    /// Unknown parameter.
    pub fn get(&self, name: &str) -> Result<f32, String> {
        Ok(self.values[self.param(name)?])
    }

    /// Index of state `name` of layer `li`.
    ///
    /// # Errors
    /// Unknown layer or state (the error lists the states).
    pub fn state_index(&self, li: usize, name: &str) -> Result<usize, String> {
        let layer = self.graph.layers.get(li).ok_or_else(|| {
            format!(
                "the animation graph `{}` has {} layer(s); layer {li} does not exist",
                self.path,
                self.graph.layers.len()
            )
        })?;
        layer
            .states
            .iter()
            .position(|s| s.name == name)
            .ok_or_else(|| {
                let names: Vec<&str> = layer.states.iter().map(|s| s.name.as_str()).collect();
                format!(
                    "unknown state `{name}` in layer {li} (states: {})",
                    names.join(", ")
                )
            })
    }

    /// Jumps layer `li` to `state` with a crossfade of `fade` seconds, ignoring the
    /// transitions (cut-scenes, respawns).
    pub fn force_state(
        &mut self,
        player: &mut AnimationPlayer,
        li: usize,
        state: usize,
        fade: f32,
    ) {
        let fade = if fade.is_finite() { fade.max(0.0) } else { 0.0 };
        self.enter(player, li, state, fade, None);
    }

    /// Name of the current state of layer `li` (empty when it has none).
    #[must_use]
    pub fn state_name(&self, li: usize) -> &str {
        self.layers
            .get(li)
            .and_then(|r| r.state)
            .and_then(|s| self.graph.layers.get(li)?.states.get(s))
            .map_or("", |s| s.name.as_str())
    }

    /// Restores parameter values and current states by name from another runtime of the
    /// same animator (a reloaded graph continues where the old one was).
    pub fn restore_from(&mut self, old: &GraphRuntime, player: &mut AnimationPlayer) {
        for (i, p) in self.graph.params.iter().enumerate() {
            if let Some(j) = old.graph.param_index(&p.name)
                && old.graph.params[j].kind == p.kind
            {
                self.values[i] = old.values[j];
            }
        }
        for li in 0..self.layers.len() {
            let name = old.state_name(li);
            if name.is_empty() {
                continue;
            }
            if let Ok(s) = self.state_index(li, name)
                && self.layers[li].state != Some(s)
            {
                self.enter(player, li, s, 0.0, None);
            }
        }
    }

    /// The state of the graph for the editor's live view and RPC clients.
    #[must_use]
    pub fn snapshot(&self, player: &AnimationPlayer, clips: &[Clip]) -> GraphSnapshot {
        let parameters = self
            .graph
            .params
            .iter()
            .zip(&self.values)
            .map(|(p, &value)| ParamSnapshot {
                name: p.name.clone(),
                kind: p.kind.label(),
                value,
            })
            .collect();
        let layers = self
            .graph
            .layers
            .iter()
            .zip(&self.layers)
            .enumerate()
            .map(|(li, (layer, run))| {
                let state = run.state.and_then(|s| layer.states.get(s));
                let blend = run.state.and_then(|s| {
                    let motion = self.motions[li][s];
                    let position = player.blend_position(motion)?;
                    let space = player.blend_space(motion)?;
                    let weights = player.blend_weights(motion)?;
                    Some(BlendSnapshot {
                        position: [position.x, position.y],
                        weights: space
                            .points()
                            .iter()
                            .zip(weights)
                            .map(|(p, &w)| {
                                (clips.get(p.clip).map_or("", Clip::name).to_string(), w)
                            })
                            .collect(),
                    })
                });
                GraphLayerSnapshot {
                    index: li,
                    name: layer.name.clone(),
                    state: state.map(|s| s.name.clone()),
                    normalized_time: run.normalized,
                    transition: run.transition.and_then(|t| {
                        let ct = layer.transitions.get(t.transition)?;
                        Some(TransitionSnapshot {
                            index: ct.index,
                            from: t
                                .from
                                .and_then(|f| layer.states.get(f))
                                .map(|s| s.name.clone()),
                            to: layer.states.get(ct.to)?.name.clone(),
                            progress: if t.duration > 0.0 {
                                (t.elapsed / t.duration).clamp(0.0, 1.0)
                            } else {
                                1.0
                            },
                        })
                    }),
                    blend,
                    weight: player.layer(li).map_or(0.0, ember_animation::Layer::weight),
                }
            })
            .collect();
        GraphSnapshot {
            path: self.path.clone(),
            parameters,
            layers,
            warnings: self.graph.warnings.clone(),
        }
    }
}

/// The effective speed of `state` of layer `li` (its speed times its parameter).
fn state_speed(graph: &CompiledGraph, values: &[f32], li: usize, state: usize) -> f32 {
    let Some(s) = graph.layers.get(li).and_then(|l| l.states.get(state)) else {
        return 1.0;
    };
    let factor = s
        .speed_param
        .and_then(|p| values.get(p).copied())
        .unwrap_or(1.0);
    let v = s.speed * factor;
    if v.is_finite() {
        v.clamp(-MAX_STATE_SPEED, MAX_STATE_SPEED)
    } else {
        0.0
    }
}

/// Feeds the parameters to the blend space of `state` of layer `li`.
fn update_blend(
    graph: &CompiledGraph,
    motions: &[Vec<usize>],
    values: &[f32],
    player: &mut AnimationPlayer,
    li: usize,
    state: usize,
) {
    let Some(CompiledMotion::Blend { x, y, .. }) = graph
        .layers
        .get(li)
        .and_then(|l| l.states.get(state))
        .map(|s| &s.motion)
    else {
        return;
    };
    let value = |p: &Option<usize>| p.and_then(|p| values.get(p).copied()).unwrap_or(0.0);
    if let Some(&motion) = motions.get(li).and_then(|m| m.get(state)) {
        player.set_blend_position(motion, Vec2::new(value(x), value(y)));
    }
}

/// Enters `state` of layer `li` with a crossfade of `duration` seconds (`via`: the
/// transition taken, for debugging): the state's motion starts from its first frame.
#[allow(clippy::too_many_arguments)]
fn enter(
    graph: &CompiledGraph,
    motions: &[Vec<usize>],
    values: &[f32],
    layers: &mut [LayerRun],
    player: &mut AnimationPlayer,
    (li, state): (usize, usize),
    duration: f32,
    via: Option<usize>,
) {
    let (Some(layer), Some(motion)) = (
        graph.layers.get(li),
        motions.get(li).and_then(|m| m.get(state)).copied(),
    ) else {
        return;
    };
    let Some(s) = layer.states.get(state) else {
        return;
    };
    let speed = state_speed(graph, values, li, state);
    update_blend(graph, motions, values, player, li, state);
    if let Some(l) = player.layer_mut(li) {
        if motion == NO_MOTION {
            l.fade_out(duration);
        } else {
            l.crossfade_restart(motion, duration, s.looping, speed);
        }
    }
    let Some(run) = layers.get_mut(li) else {
        return;
    };
    let from = run.state;
    run.state = Some(state);
    run.normalized = 0.0;
    run.prev_normalized = 0.0;
    run.transition = via.filter(|_| duration > 0.0).map(|t| ActiveTransition {
        transition: t,
        elapsed: 0.0,
        duration,
        from,
    });
}

/// The binding that sets a parameter of `kind`.
fn setter(kind: ParamKind) -> &'static str {
    match kind {
        ParamKind::Float => "set_anim_float",
        ParamKind::Int => "set_anim_int",
        ParamKind::Bool => "set_anim_bool",
        ParamKind::Trigger => "set_anim_trigger",
    }
}

/// A parameter, as reported by [`GraphRuntime::snapshot`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ParamSnapshot {
    /// Name.
    pub name: String,
    /// `"float"`, `"int"`, `"bool"` or `"trigger"`.
    pub kind: &'static str,
    /// Value (bools and triggers: 0 or 1).
    pub value: f32,
}

/// A running transition, as reported by [`GraphRuntime::snapshot`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TransitionSnapshot {
    /// Index of the transition in the layer's list of the graph file.
    pub index: usize,
    /// The state it leaves.
    pub from: Option<String>,
    /// The state it enters.
    pub to: String,
    /// Crossfade progress in `0..=1`.
    pub progress: f32,
}

/// A blend state's parameter and weights, as reported by [`GraphRuntime::snapshot`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BlendSnapshot {
    /// Current parameter position.
    pub position: [f32; 2],
    /// `(clip name, weight)` per blend point.
    pub weights: Vec<(String, f32)>,
}

/// A layer of a running graph, as reported by [`GraphRuntime::snapshot`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GraphLayerSnapshot {
    /// Layer index.
    pub index: usize,
    /// Layer name.
    pub name: String,
    /// Current state.
    pub state: Option<String>,
    /// Loops of the current state played since it was entered.
    pub normalized_time: f32,
    /// The crossfade into the current state, while it runs.
    pub transition: Option<TransitionSnapshot>,
    /// The current state's blend space.
    pub blend: Option<BlendSnapshot>,
    /// Layer weight.
    pub weight: f32,
}

/// The state of a running graph (see [`GraphRuntime::snapshot`]).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GraphSnapshot {
    /// Graph path.
    pub path: String,
    /// Parameters and their values.
    pub parameters: Vec<ParamSnapshot>,
    /// Layers.
    pub layers: Vec<GraphLayerSnapshot>,
    /// What could not be resolved against the model.
    pub warnings: Vec<String>,
}

/// The pose of a blend space of `library`'s clips at parameter `at` and phase `phase`
/// (`0..=1` of its cycle), for the editor's blend-space preview. `points` are
/// `(clip index, position)`.
///
/// # Errors
/// The points do not make a blend space (none, duplicates, unknown clips).
pub fn blend_preview_pose(
    library: &ClipLibrary,
    points: &[(usize, Vec2)],
    at: Vec2,
    phase: f32,
) -> Result<(Pose, Vec<f32>), String> {
    if points.iter().any(|(c, _)| *c >= library.clips().len()) {
        return Err("unknown clip in the blend space".to_string());
    }
    let space = BlendSpace::new(
        points
            .iter()
            .map(|&(clip, position)| BlendPoint { clip, position })
            .collect(),
    )
    .map_err(|e| format!("blend space: {e}"))?;
    let mut player = AnimationPlayer::new();
    let motion = player
        .add_blend_space(space)
        .ok_or_else(|| "blend space limit reached".to_string())?;
    player.set_blend_position(motion, at);
    if let Some(layer) = player.layer_mut(0) {
        layer.play(motion, true, 1.0);
        if let Some(p) = layer.current_mut() {
            p.time = if phase.is_finite() {
                phase.rem_euclid(1.0)
            } else {
                0.0
            };
        }
    }
    let weights = player
        .blend_weights(motion)
        .map(<[f32]>::to_vec)
        .unwrap_or_default();
    let pose = evaluate(
        &player,
        library.clips(),
        library.rest(),
        EvalOptions::default(),
    );
    Ok((pose, weights))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::anim_graph::{
        AnimCondition, AnimLayer, AnimParameter, AnimState, AnimTransition, BlendPoint1D,
    };

    fn library() -> ClipLibrary {
        let scene = ember_renderer::gltf_import::parse_gltf(
            &ember_renderer::samples::rigged_arm_glb().unwrap(),
            &|_| None,
        )
        .unwrap();
        ClipLibrary::from_scene(&scene)
    }

    /// Idle (rest: an empty clip name would be "nothing"; the arm has "wave") and a jump
    /// state entered by a trigger, left at its exit time.
    fn graph(lib: &ClipLibrary) -> AnimGraph {
        let clip = lib.clip_names()[0].clone();
        AnimGraph {
            model: "arm.glb".into(),
            parameters: vec![
                AnimParameter {
                    name: "speed".into(),
                    kind: ParamKind::Float,
                    default: 0.0,
                },
                AnimParameter {
                    name: "jump".into(),
                    kind: ParamKind::Trigger,
                    default: 0.0,
                },
            ],
            layers: vec![AnimLayer {
                entry: "Idle".into(),
                states: vec![
                    AnimState {
                        name: "Idle".into(),
                        motion: AnimMotion::Clip { clip: clip.clone() },
                        ..AnimState::default()
                    },
                    AnimState {
                        name: "Move".into(),
                        motion: AnimMotion::Blend1D {
                            parameter: "speed".into(),
                            points: vec![
                                BlendPoint1D {
                                    clip: clip.clone(),
                                    value: 0.0,
                                },
                                BlendPoint1D {
                                    clip: clip.clone(),
                                    value: 2.0,
                                },
                            ],
                        },
                        speed_parameter: "speed".into(),
                        ..AnimState::default()
                    },
                    AnimState {
                        name: "Jump".into(),
                        motion: AnimMotion::Clip { clip },
                        looping: false,
                        ..AnimState::default()
                    },
                ],
                transitions: vec![
                    AnimTransition {
                        from: "Idle".into(),
                        to: "Move".into(),
                        conditions: vec![AnimCondition {
                            parameter: "speed".into(),
                            op: ConditionOp::Greater,
                            value: 0.1,
                        }],
                        ..AnimTransition::default()
                    },
                    AnimTransition {
                        from: "Move".into(),
                        to: "Idle".into(),
                        conditions: vec![AnimCondition {
                            parameter: "speed".into(),
                            op: ConditionOp::Less,
                            value: 0.1,
                        }],
                        ..AnimTransition::default()
                    },
                    AnimTransition {
                        from: String::new(),
                        to: "Jump".into(),
                        duration: 0.1,
                        conditions: vec![AnimCondition {
                            parameter: "jump".into(),
                            op: ConditionOp::IsTrue,
                            value: 0.0,
                        }],
                        ..AnimTransition::default()
                    },
                    AnimTransition {
                        from: "Jump".into(),
                        to: "Idle".into(),
                        exit_time: Some(1.0),
                        ..AnimTransition::default()
                    },
                ],
                ..AnimLayer::default()
            }],
            events: vec![],
            slots: vec![],
        }
    }

    fn run(g: &mut GraphRuntime, player: &mut AnimationPlayer, lib: &ClipLibrary, seconds: f32) {
        let dt = 1.0 / 60.0;
        for _ in 0..(seconds / dt).round() as usize {
            g.step(player);
            player.advance(dt, lib.clips());
            g.after_advance(player, dt, lib.clips());
        }
    }

    #[test]
    fn transitions_follow_parameters_triggers_and_exit_times() {
        let lib = library();
        let compiled = Arc::new(CompiledGraph::compile(&graph(&lib), &lib));
        assert!(compiled.warnings.is_empty(), "{:?}", compiled.warnings);
        let mut player = AnimationPlayer::new();
        let mut names = Vec::new();
        let mut g = GraphRuntime::new("a.animgraph.ron", compiled, &mut player, &mut names, &lib);
        assert_eq!(names, vec!["Move".to_string()]);
        assert_eq!(g.state_name(0), "Idle");
        run(&mut g, &mut player, &lib, 0.5);
        assert_eq!(g.state_name(0), "Idle");
        // Speed up: into the blend space, whose position and speed follow the parameter.
        g.set("speed", ParamKind::Float, 2.0).unwrap();
        run(&mut g, &mut player, &lib, 0.05);
        assert_eq!(g.state_name(0), "Move");
        let snap = g.snapshot(&player, lib.clips());
        assert_eq!(snap.layers[0].transition.as_ref().unwrap().to, "Move");
        assert_eq!(snap.layers[0].blend.as_ref().unwrap().position, [2.0, 0.0]);
        assert_eq!(player.layer(0).unwrap().current().unwrap().speed, 2.0);
        run(&mut g, &mut player, &lib, 0.5);
        assert!(
            g.snapshot(&player, lib.clips()).layers[0]
                .transition
                .is_none()
        );
        // A trigger fires the any-state transition once and is consumed.
        g.set("jump", ParamKind::Trigger, 1.0).unwrap();
        run(&mut g, &mut player, &lib, 1.0 / 60.0);
        assert_eq!(g.state_name(0), "Jump");
        assert_eq!(g.get("jump").unwrap(), 0.0);
        // The jump returns to idle at its exit time (one full play of the clip), then
        // straight into Move because speed is still 2.
        let duration = lib.clips()[0].duration();
        run(&mut g, &mut player, &lib, duration * 0.5);
        assert_eq!(g.state_name(0), "Jump");
        run(&mut g, &mut player, &lib, duration * 0.6 + 0.1);
        assert_eq!(g.state_name(0), "Move");
        // Type checks.
        assert!(
            g.set("jump", ParamKind::Float, 1.0)
                .unwrap_err()
                .contains("set_anim_trigger")
        );
        assert!(
            g.set("nope", ParamKind::Float, 1.0)
                .unwrap_err()
                .contains("speed, jump")
        );
        // Forcing a state.
        let idle = g.state_index(0, "Idle").unwrap();
        g.force_state(&mut player, 0, idle, 0.0);
        assert_eq!(g.state_name(0), "Idle");
        assert!(
            g.state_index(0, "Fly")
                .unwrap_err()
                .contains("Idle, Move, Jump")
        );
        assert!(g.state_index(3, "Idle").is_err());
    }

    #[test]
    fn unresolved_names_are_skipped_with_warnings() {
        let lib = library();
        let mut graph = graph(&lib);
        graph.layers[0].states[0].motion = AnimMotion::Clip {
            clip: "Missing".into(),
        };
        graph.layers[0].transitions[0].to = "Nowhere".into();
        graph.layers[0].mask = vec!["NoSuchBone".into()];
        let compiled = CompiledGraph::compile(&graph, &lib);
        let text = compiled.warnings.join("\n");
        assert!(text.contains("no clip \"Missing\""), "{text}");
        assert!(text.contains("NoSuchBone"), "{text}");
        assert_eq!(compiled.layers[0].states[0].motion, CompiledMotion::None);
        // The broken transition is dropped, the others stay.
        assert_eq!(compiled.layers[0].transitions.len(), 3);
        // An empty state fades the layer out and counts as finished at once.
        let mut player = AnimationPlayer::new();
        let mut names = Vec::new();
        let mut g = GraphRuntime::new("a", Arc::new(compiled), &mut player, &mut names, &lib);
        run(&mut g, &mut player, &lib, 0.1);
        assert_eq!(g.layers[0].normalized, 1.0);
    }

    #[test]
    fn exit_times_hold_on_every_loop() {
        assert!(exit_reached(0.0, 0.95, 0.9, true));
        assert!(!exit_reached(0.0, 0.5, 0.9, true));
        assert!(exit_reached(1.5, 1.92, 0.9, true));
        // A long frame jumping over the exit point into the next loop.
        assert!(exit_reached(0.85, 1.05, 0.9, true));
        assert!(!exit_reached(0.0, 0.95, 1.0, false));
        assert!(exit_reached(0.95, 1.0, 1.0, false));
        assert!(exit_reached(1.0, 2.5, 2.0, true));
    }

    #[test]
    fn restoring_keeps_values_and_states_by_name() {
        let lib = library();
        let compiled = Arc::new(CompiledGraph::compile(&graph(&lib), &lib));
        let mut player = AnimationPlayer::new();
        let mut names = Vec::new();
        let mut old = GraphRuntime::new("a", compiled.clone(), &mut player, &mut names, &lib);
        old.set("speed", ParamKind::Float, 3.0).unwrap();
        run(&mut old, &mut player, &lib, 0.1);
        assert_eq!(old.state_name(0), "Move");
        let mut player = AnimationPlayer::new();
        let mut names = Vec::new();
        let mut new = GraphRuntime::new("a", compiled, &mut player, &mut names, &lib);
        new.restore_from(&old, &mut player);
        assert_eq!(new.get("speed").unwrap(), 3.0);
        assert_eq!(new.state_name(0), "Move");
    }

    #[test]
    fn blend_previews_weigh_the_points() {
        let lib = library();
        let (pose, weights) = blend_preview_pose(
            &lib,
            &[(0, Vec2::ZERO), (0, Vec2::new(1.0, 0.0))],
            Vec2::new(0.25, 0.0),
            0.5,
        )
        .unwrap();
        assert!(!pose.is_empty());
        assert!((weights[0] - 0.75).abs() < 1e-5 && (weights[1] - 0.25).abs() < 1e-5);
        assert!(blend_preview_pose(&lib, &[], Vec2::ZERO, 0.0).is_err());
        assert!(blend_preview_pose(&lib, &[(99, Vec2::ZERO)], Vec2::ZERO, 0.0).is_err());
    }
}
