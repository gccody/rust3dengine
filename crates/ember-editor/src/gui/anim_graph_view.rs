//! Geometry and edit operations of the animation graph panel ([`super::anim_graph_ui`]),
//! as plain functions with unit tests: the canvas view (pan and zoom around the pointer),
//! node rectangles and hit testing, where transition arrows run (two-way pairs side by
//! side, as in Unity's Animator window), framing everything, and the edits a click or a menu
//! makes to an [`AnimGraph`] (adding states at a position, connecting two nodes, deleting
//! and duplicating). The panel only feeds these pointer positions and draws their results,
//! so what a drag does can be tested without a window.

use egui::{Pos2, Rect, Vec2, pos2, vec2};
use ember_runtime::core::anim_graph::{
    ANY_STATE, AnimCondition, AnimGraph, AnimLayer, AnimMotion, AnimState, AnimTransition,
    BlendPoint1D, BlendPoint2D, ConditionOp, ParamKind,
};
use ember_runtime::core::glam::Vec2 as GVec2;

/// Size of a state node in graph units (pixels at zoom 1).
pub const NODE_SIZE: Vec2 = vec2(176.0, 50.0);
/// Size of the Entry and Any State nodes.
pub const SPECIAL_SIZE: Vec2 = vec2(120.0, 34.0);
/// Smallest and largest zoom.
pub const ZOOM_RANGE: (f32, f32) = (0.25, 2.0);
/// Pointer distance (screen pixels) within which a transition line is hit.
pub const LINE_GRAB: f32 = 6.0;
/// Sideways offset (graph units) of the two arrows of a two-way pair.
pub const PAIR_OFFSET: f32 = 7.0;

/// A node of the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Node {
    /// A state, by index in its layer.
    State(usize),
    /// The layer's "Any State" source.
    AnyState,
    /// The layer's entry marker (points at the entry state).
    Entry,
}

/// What is selected in the panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    /// Nothing (the side panel shows the graph and layer settings).
    #[default]
    None,
    /// A node.
    Node(Node),
    /// A transition, by index in its layer.
    Transition(usize),
}

/// Pan and zoom of the canvas: a graph point `g` is drawn at `origin + pan + g * zoom`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphView {
    /// Offset of the graph origin from the canvas' top-left corner (screen pixels).
    pub pan: Vec2,
    /// Scale.
    pub zoom: f32,
}

impl Default for GraphView {
    fn default() -> Self {
        Self {
            pan: vec2(320.0, 120.0),
            zoom: 1.0,
        }
    }
}

impl GraphView {
    /// Screen position of graph point `g` on a canvas whose top-left is `origin`.
    #[must_use]
    pub fn to_screen(&self, origin: Pos2, g: GVec2) -> Pos2 {
        origin + self.pan + vec2(g.x, g.y) * self.zoom
    }

    /// Graph point under screen position `p`.
    #[must_use]
    pub fn to_graph(&self, origin: Pos2, p: Pos2) -> GVec2 {
        let v = (p - origin - self.pan) / self.zoom;
        GVec2::new(v.x, v.y)
    }

    /// Zooms by `factor` keeping the graph point under `pointer` in place.
    pub fn zoom_at(&mut self, origin: Pos2, pointer: Pos2, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let before = self.to_graph(origin, pointer);
        self.zoom = (self.zoom * factor).clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
        let after = self.to_screen(origin, before);
        self.pan += pointer - after;
    }

    /// The view that shows every rectangle of `rects` (graph units) inside a canvas of
    /// `size` with a margin, at no more than zoom 1.
    #[must_use]
    pub fn framing(rects: &[Rect], size: Vec2) -> Self {
        let Some(bounds) = rects.iter().copied().reduce(|a, b| a.union(b)) else {
            return Self::default();
        };
        let margin = 40.0;
        let avail = (size - vec2(margin, margin) * 2.0).max(vec2(1.0, 1.0));
        let zoom = (avail.x / bounds.width().max(1.0))
            .min(avail.y / bounds.height().max(1.0))
            .clamp(ZOOM_RANGE.0, 1.0);
        let center = bounds.center();
        Self {
            zoom,
            pan: size * 0.5 - center.to_vec2() * zoom,
        }
    }
}

/// The graph-unit rectangle of `node` in `layer` (`None` for a state that does not exist).
#[must_use]
pub fn node_rect(layer: &AnimLayer, node: Node) -> Option<Rect> {
    let (p, size) = match node {
        Node::State(i) => (layer.states.get(i)?.position, NODE_SIZE),
        Node::AnyState => (layer.any_state_position, SPECIAL_SIZE),
        Node::Entry => (layer.entry_position, SPECIAL_SIZE),
    };
    Some(Rect::from_min_size(pos2(p.x, p.y), size))
}

/// Every node of `layer`, Entry and Any State first, states in drawing order.
#[must_use]
pub fn nodes(layer: &AnimLayer) -> Vec<Node> {
    let mut v = vec![Node::Entry, Node::AnyState];
    v.extend((0..layer.states.len()).map(Node::State));
    v
}

/// The node under graph point `g` (the topmost: states are drawn after the special nodes,
/// later states over earlier ones).
#[must_use]
pub fn node_at(layer: &AnimLayer, g: GVec2) -> Option<Node> {
    let p = pos2(g.x, g.y);
    nodes(layer)
        .into_iter()
        .rev()
        .find(|&n| node_rect(layer, n).is_some_and(|r| r.contains(p)))
}

/// The node a transition starts from.
#[must_use]
pub fn transition_source(layer: &AnimLayer, t: &AnimTransition) -> Option<Node> {
    if t.is_any_state() {
        Some(Node::AnyState)
    } else {
        layer.state_index(&t.from).map(Node::State)
    }
}

/// Where the arrow of transition `index` runs (graph units, from edge to edge of the two
/// nodes' rectangles), or `None` when an end does not exist. Two-way pairs are drawn side
/// by side; several transitions between the same nodes share one arrow.
#[must_use]
pub fn transition_segment(layer: &AnimLayer, index: usize) -> Option<(Pos2, Pos2)> {
    let t = layer.transitions.get(index)?;
    let from = transition_source(layer, t)?;
    let to = Node::State(layer.state_index(&t.to)?);
    let a = node_rect(layer, from)?.center();
    let b = node_rect(layer, to)?.center();
    if from == to {
        // A self transition (any state restarting): a small loop above the node.
        let r = node_rect(layer, to)?;
        return Some((
            r.center_top() + vec2(-24.0, 0.0),
            r.center_top() + vec2(24.0, 0.0),
        ));
    }
    let dir = (b - a).normalized();
    if !dir.is_finite() || dir == Vec2::ZERO {
        return None;
    }
    let reverse = layer.transitions.iter().any(|o| {
        transition_source(layer, o) == Some(to)
            && layer.state_index(&o.to).map(Node::State) == Some(from)
    });
    let side = if reverse {
        dir.rot90() * PAIR_OFFSET
    } else {
        Vec2::ZERO
    };
    let start = edge_point(node_rect(layer, from)?, a, dir) + side;
    let end = edge_point(node_rect(layer, to)?, b, -dir) + side;
    Some((start, end))
}

/// Where the ray from `center` along `dir` leaves `rect`.
fn edge_point(rect: Rect, center: Pos2, dir: Vec2) -> Pos2 {
    let half = rect.size() * 0.5;
    let tx = if dir.x.abs() > 1e-6 {
        half.x / dir.x.abs()
    } else {
        f32::INFINITY
    };
    let ty = if dir.y.abs() > 1e-6 {
        half.y / dir.y.abs()
    } else {
        f32::INFINITY
    };
    center + dir * tx.min(ty)
}

/// Distance from `p` to the segment `a`–`b`.
#[must_use]
pub fn segment_distance(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len2 = ab.length_sq();
    if len2 <= f32::EPSILON {
        return p.distance(a);
    }
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

/// The transition whose arrow passes within `grab` graph units of `g` (the nearest).
#[must_use]
pub fn transition_at(layer: &AnimLayer, g: GVec2, grab: f32) -> Option<usize> {
    let p = pos2(g.x, g.y);
    (0..layer.transitions.len())
        .filter_map(|i| {
            let (a, b) = transition_segment(layer, i)?;
            let d = segment_distance(p, a, b);
            (d <= grab).then_some((i, d))
        })
        .min_by(|x, y| x.1.total_cmp(&y.1))
        .map(|(i, _)| i)
}

/// Rectangles of every node of `layer` (graph units), for framing.
#[must_use]
pub fn all_rects(layer: &AnimLayer) -> Vec<Rect> {
    nodes(layer)
        .into_iter()
        .filter_map(|n| node_rect(layer, n))
        .collect()
}

/// Adds a state playing `motion` with its node centred at `at` (or at the nearest
/// free spot when another node is there), named after `base`; returns its index. The
/// first state of a layer becomes its entry state.
pub fn add_state(layer: &mut AnimLayer, base: &str, motion: AnimMotion, at: GVec2) -> usize {
    let name = layer.unique_state_name(base);
    let half = GVec2::new(NODE_SIZE.x, NODE_SIZE.y) * 0.5;
    let corner = snap(at - half);
    let free =
        super::graph_place::free_spot(egui::vec2(corner.x, corner.y), NODE_SIZE, &all_rects(layer));
    layer.states.push(AnimState {
        name: name.clone(),
        motion,
        position: snap(GVec2::new(free.x, free.y)),
        ..AnimState::default()
    });
    if layer.states.len() == 1 {
        layer.entry = name;
    }
    layer.states.len() - 1
}

/// Rounds a node position to the 10-unit grid nodes snap to.
#[must_use]
pub fn snap(p: GVec2) -> GVec2 {
    (p / 10.0).round() * 10.0
}

/// A blend space motion for a new state: its first float parameter (or a new `speed`
/// parameter) and, for 1D, the first clips of the model spread along the line.
pub fn new_blend(graph: &mut AnimGraph, two_d: bool, clips: &[String]) -> AnimMotion {
    let float = |g: &AnimGraph, skip: Option<&str>| {
        g.parameters
            .iter()
            .find(|p| p.kind == ParamKind::Float && Some(p.name.as_str()) != skip)
            .map(|p| p.name.clone())
    };
    let ensure = |g: &mut AnimGraph, name: &str| {
        if g.parameter_index(name).is_none() {
            g.parameters
                .push(ember_runtime::core::anim_graph::AnimParameter {
                    name: name.to_string(),
                    kind: ParamKind::Float,
                    default: 0.0,
                });
        }
        name.to_string()
    };
    if two_d {
        let x = float(graph, None).unwrap_or_else(|| ensure(graph, "move_x"));
        let y = float(graph, Some(&x)).unwrap_or_else(|| ensure(graph, "move_y"));
        let corners = [
            GVec2::ZERO,
            GVec2::new(0.0, 1.0),
            GVec2::new(1.0, 0.0),
            GVec2::new(-1.0, 0.0),
            GVec2::new(0.0, -1.0),
        ];
        AnimMotion::Blend2D {
            x,
            y,
            points: clips
                .iter()
                .zip(corners)
                .map(|(c, position)| BlendPoint2D {
                    clip: c.clone(),
                    position,
                })
                .collect(),
        }
    } else {
        let parameter = float(graph, None).unwrap_or_else(|| ensure(graph, "speed"));
        AnimMotion::Blend1D {
            parameter,
            points: clips
                .iter()
                .take(3)
                .enumerate()
                .map(|(i, c)| BlendPoint1D {
                    clip: c.clone(),
                    value: i as f32,
                })
                .collect(),
        }
    }
}

/// Connects `from` to state `to` with a new transition (the opposite conditions of the
/// transition the other way, else a first condition on the graph's first parameter, else
/// an exit time); returns its index.
/// `None` when the connection makes no sense (into Entry or Any State, or a state to
/// itself).
pub fn connect(graph: &mut AnimGraph, li: usize, from: Node, to: Node) -> Option<usize> {
    let Node::State(to) = to else {
        return None;
    };
    let condition = graph.parameters.first().map(|p| AnimCondition {
        parameter: p.name.clone(),
        op: p.kind.ops()[0],
        value: 0.0,
    });
    let kinds: Vec<(String, ParamKind)> = graph
        .parameters
        .iter()
        .map(|p| (p.name.clone(), p.kind))
        .collect();
    let layer = graph.layers.get_mut(li)?;
    let to_name = layer.states.get(to)?.name.clone();
    let from_name = match from {
        Node::State(i) if i == to => return None,
        Node::State(i) => layer.states.get(i)?.name.clone(),
        Node::AnyState => ANY_STATE.to_string(),
        Node::Entry => {
            layer.entry = to_name;
            return None;
        }
    };
    // The way back of a two-way pair starts as the opposite of the way there (walk → run
    // at speed > 4 comes back at speed < 4), so the pair does not flip every frame.
    let back = layer
        .transitions
        .iter()
        .find(|t| t.from == to_name && t.to == from_name && !t.conditions.is_empty())
        .and_then(|t| {
            t.conditions
                .iter()
                .map(|c| {
                    let kind = kinds.iter().find(|(n, _)| *n == c.parameter)?.1;
                    let op = match (kind, c.op) {
                        (ParamKind::Trigger, _) => return None,
                        (_, ConditionOp::Greater) => ConditionOp::Less,
                        (_, ConditionOp::Less) => ConditionOp::Greater,
                        (_, ConditionOp::Equal) => ConditionOp::NotEqual,
                        (_, ConditionOp::NotEqual) => ConditionOp::Equal,
                        (_, ConditionOp::IsTrue) => ConditionOp::IsFalse,
                        (_, ConditionOp::IsFalse) => ConditionOp::IsTrue,
                    };
                    Some(AnimCondition { op, ..c.clone() })
                })
                .collect::<Option<Vec<_>>>()
        });
    let (conditions, exit_time) = match (back, condition) {
        (Some(back), _) => (back, None),
        (None, Some(c)) => (vec![c], None),
        (None, None) => (Vec::new(), Some(1.0)),
    };
    layer.transitions.push(AnimTransition {
        from: from_name,
        to: to_name,
        conditions,
        exit_time,
        ..AnimTransition::default()
    });
    Some(layer.transitions.len() - 1)
}

/// Deletes the selected state (with its transitions) or transition. Entry and Any State
/// cannot be deleted. Returns whether anything changed.
pub fn delete(layer: &mut AnimLayer, selection: Selection) -> bool {
    match selection {
        Selection::Node(Node::State(i)) => match layer.states.get(i) {
            Some(s) => {
                let name = s.name.clone();
                layer.remove_state(&name);
                if layer.entry.is_empty()
                    && let Some(first) = layer.states.first()
                {
                    layer.entry = first.name.clone();
                }
                true
            }
            None => false,
        },
        Selection::Transition(i) if i < layer.transitions.len() => {
            layer.transitions.remove(i);
            true
        }
        _ => false,
    }
}

/// Duplicates state `i` (motion and settings, not its transitions) next to it; returns the
/// copy's index.
pub fn duplicate_state(layer: &mut AnimLayer, i: usize) -> Option<usize> {
    let mut copy = layer.states.get(i)?.clone();
    copy.name = layer.unique_state_name(&copy.name);
    copy.position += GVec2::new(30.0, 30.0);
    layer.states.push(copy);
    Some(layer.states.len() - 1)
}

/// Moves transition `i` one place earlier (`up`) or later among the transitions leaving
/// the same node, which changes which one wins when several could fire. Returns its new
/// index.
pub fn reorder_transition(layer: &mut AnimLayer, i: usize, up: bool) -> usize {
    let Some(t) = layer.transitions.get(i) else {
        return i;
    };
    let same = |o: &AnimTransition| {
        o.is_any_state() == t.is_any_state() && (t.is_any_state() || o.from == t.from)
    };
    let other = if up {
        (0..i).rev().find(|&j| same(&layer.transitions[j]))
    } else {
        (i + 1..layer.transitions.len()).find(|&j| same(&layer.transitions[j]))
    };
    match other {
        Some(j) => {
            layer.transitions.swap(i, j);
            j
        }
        None => i,
    }
}

/// The transitions leaving `node` (indices), in priority order.
#[must_use]
pub fn outgoing(layer: &AnimLayer, node: Node) -> Vec<usize> {
    (0..layer.transitions.len())
        .filter(|&i| transition_source(layer, &layer.transitions[i]) == Some(node))
        .collect()
}

/// A short text for a condition ("speed > 0.5", "jump").
#[must_use]
pub fn condition_text(graph: &AnimGraph, c: &AnimCondition) -> String {
    let kind = graph.parameter(&c.parameter).map(|p| p.kind);
    match (kind, c.op) {
        (Some(ParamKind::Trigger), _) => c.parameter.clone(),
        (_, ConditionOp::IsTrue) => c.parameter.clone(),
        (_, ConditionOp::IsFalse) => format!("not {}", c.parameter),
        (Some(ParamKind::Int), op) => format!("{} {} {}", c.parameter, op.label(), c.value.round()),
        (_, op) => format!("{} {} {}", c.parameter, op.label(), trim(c.value)),
    }
}

/// `v` without trailing zeros ("0.5", "2").
#[must_use]
pub fn trim(v: f32) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

/// A one-line summary of a transition's conditions ("speed > 0.5 · after 90%").
#[must_use]
pub fn transition_summary(graph: &AnimGraph, t: &AnimTransition) -> String {
    let mut parts: Vec<String> = t
        .conditions
        .iter()
        .map(|c| condition_text(graph, c))
        .collect();
    if let Some(e) = t.exit_time {
        parts.push(format!("at {}%", trim(e * 100.0)));
    }
    if parts.is_empty() {
        "never (add a condition or an exit time)".into()
    } else {
        parts.join(" · ")
    }
}

/// The blend-space editor's mapping between parameter space and a plot rectangle: the
/// points' extent with a margin (at least -1..1 around them), y up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlendPlot {
    /// Smallest parameter values shown.
    pub min: GVec2,
    /// Largest parameter values shown.
    pub max: GVec2,
}

impl BlendPlot {
    /// The plot range for `positions` (1D spaces pass y = 0).
    #[must_use]
    pub fn around(positions: &[GVec2], two_d: bool) -> Self {
        let mut min = GVec2::splat(f32::INFINITY);
        let mut max = GVec2::splat(f32::NEG_INFINITY);
        for p in positions.iter().filter(|p| p.is_finite()) {
            min = min.min(*p);
            max = max.max(*p);
        }
        if !min.is_finite() {
            min = GVec2::splat(-1.0);
            max = GVec2::splat(1.0);
        }
        let span = (max - min).max(GVec2::splat(1.0));
        let pad = span * 0.15;
        let (mut min, mut max) = (min - pad, max + pad);
        if !two_d {
            min.y = -1.0;
            max.y = 1.0;
        }
        Self { min, max }
    }

    /// Screen position of parameter `v` in `rect`.
    #[must_use]
    pub fn to_screen(&self, rect: Rect, v: GVec2) -> Pos2 {
        let t = (v - self.min) / (self.max - self.min);
        pos2(
            rect.left() + t.x * rect.width(),
            rect.bottom() - t.y * rect.height(),
        )
    }

    /// Parameter value at screen position `p` in `rect`.
    #[must_use]
    pub fn to_value(&self, rect: Rect, p: Pos2) -> GVec2 {
        let t = GVec2::new(
            (p.x - rect.left()) / rect.width().max(1.0),
            (rect.bottom() - p.y) / rect.height().max(1.0),
        );
        self.min + t * (self.max - self.min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer() -> AnimLayer {
        let mut l = AnimLayer::default();
        add_state(
            &mut l,
            "Idle",
            AnimMotion::default(),
            GVec2::new(88.0, 25.0),
        );
        add_state(
            &mut l,
            "Walk",
            AnimMotion::default(),
            GVec2::new(388.0, 25.0),
        );
        l
    }

    #[test]
    fn states_added_at_one_spot_never_stack() {
        let mut l = AnimLayer::default();
        let at = GVec2::new(300.0, 200.0);
        for name in ["Idle", "Walk", "Run", "Jump"] {
            add_state(&mut l, name, AnimMotion::default(), at);
        }
        let rects = all_rects(&l);
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                assert!(!a.intersects(*b), "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn views_round_trip_zoom_around_the_pointer_and_frame() {
        let origin = pos2(100.0, 50.0);
        let mut v = GraphView::default();
        let g = GVec2::new(12.0, -7.0);
        let s = v.to_screen(origin, g);
        assert!((v.to_graph(origin, s) - g).length() < 1e-4);
        let pointer = pos2(400.0, 300.0);
        let under = v.to_graph(origin, pointer);
        v.zoom_at(origin, pointer, 1.5);
        assert!((v.to_graph(origin, pointer) - under).length() < 1e-3);
        v.zoom_at(origin, pointer, 100.0);
        assert_eq!(v.zoom, ZOOM_RANGE.1);
        v.zoom_at(origin, pointer, f32::NAN);
        assert_eq!(v.zoom, ZOOM_RANGE.1);
        let l = layer();
        let f = GraphView::framing(&all_rects(&l), vec2(800.0, 400.0));
        for r in all_rects(&l) {
            let a = f.to_screen(Pos2::ZERO, GVec2::new(r.left(), r.top()));
            let b = f.to_screen(Pos2::ZERO, GVec2::new(r.right(), r.bottom()));
            assert!(
                a.x >= 0.0 && a.y >= 0.0 && b.x <= 800.0 && b.y <= 400.0,
                "{a:?} {b:?}"
            );
        }
        assert_eq!(
            GraphView::framing(&[], vec2(10.0, 10.0)),
            GraphView::default()
        );
    }

    #[test]
    fn new_states_snap_and_the_first_is_the_entry() {
        let l = layer();
        assert_eq!(l.entry, "Idle");
        assert_eq!(l.states[0].position, GVec2::new(0.0, 0.0));
        assert_eq!(l.states[1].position, GVec2::new(300.0, 0.0));
        assert_eq!(node_at(&l, GVec2::new(10.0, 10.0)), Some(Node::State(0)));
        assert_eq!(node_at(&l, GVec2::new(250.0, 10.0)), None);
        assert_eq!(
            node_at(&l, l.entry_position + GVec2::new(5.0, 5.0)),
            Some(Node::Entry)
        );
    }

    #[test]
    fn connecting_picks_a_condition_and_two_way_arrows_sit_side_by_side() {
        let mut g = AnimGraph {
            layers: vec![layer()],
            ..AnimGraph::default()
        };
        // Without parameters a transition waits for the end of the state.
        let t = connect(&mut g, 0, Node::State(0), Node::State(1)).unwrap();
        assert_eq!(g.layers[0].transitions[t].exit_time, Some(1.0));
        g.parameters
            .push(ember_runtime::core::anim_graph::AnimParameter {
                name: "jump".into(),
                kind: ParamKind::Trigger,
                default: 0.0,
            });
        let back = connect(&mut g, 0, Node::State(1), Node::State(0)).unwrap();
        assert_eq!(
            g.layers[0].transitions[back].conditions[0].op,
            ConditionOp::IsTrue
        );
        assert!(connect(&mut g, 0, Node::State(0), Node::State(0)).is_none());
        assert!(connect(&mut g, 0, Node::State(0), Node::AnyState).is_none());
        // Entry → state sets the entry.
        assert!(connect(&mut g, 0, Node::Entry, Node::State(1)).is_none());
        assert_eq!(g.layers[0].entry, "Walk");
        // A way back of a float condition starts inverted.
        g.parameters.insert(
            0,
            ember_runtime::core::anim_graph::AnimParameter {
                name: "speed".into(),
                kind: ParamKind::Float,
                default: 0.0,
            },
        );
        let mut h = g.clone();
        h.layers[0].transitions.clear();
        let there = connect(&mut h, 0, Node::State(0), Node::State(1)).unwrap();
        h.layers[0].transitions[there].conditions[0].value = 4.0;
        let back2 = connect(&mut h, 0, Node::State(1), Node::State(0)).unwrap();
        let c = &h.layers[0].transitions[back2].conditions[0];
        assert_eq!(
            (c.parameter.as_str(), c.op, c.value),
            ("speed", ConditionOp::Less, 4.0)
        );
        let any = connect(&mut g, 0, Node::AnyState, Node::State(1)).unwrap();
        assert!(g.layers[0].transitions[any].is_any_state());

        let l = &g.layers[0];
        let (a, b) = transition_segment(l, t).unwrap();
        let (c, d) = transition_segment(l, back).unwrap();
        // Opposite directions, offset to either side of the centre line.
        assert!((a.y - c.y).abs() > 2.0 * PAIR_OFFSET - 0.1, "{a:?} {c:?}");
        assert!(b.x > a.x && d.x < c.x);
        // Ends sit on the node edges.
        assert!((a.x - 176.0).abs() < 0.1 && (b.x - 300.0).abs() < 0.1);
        let mid = a + (b - a) * 0.5;
        assert_eq!(transition_at(l, GVec2::new(mid.x, mid.y), 3.0), Some(t));
        assert_eq!(transition_at(l, GVec2::new(mid.x, mid.y + 40.0), 3.0), None);
        assert_eq!(outgoing(l, Node::State(0)), vec![t]);
        assert_eq!(outgoing(l, Node::AnyState), vec![any]);
        assert_eq!(
            transition_summary(&g, &g.layers[0].transitions[back]),
            "jump"
        );
        assert!(transition_summary(&g, &g.layers[0].transitions[t]).contains("at 100%"));
    }

    #[test]
    fn deleting_duplicating_and_reordering() {
        let mut g = AnimGraph {
            layers: vec![layer()],
            ..AnimGraph::default()
        };
        let a = connect(&mut g, 0, Node::State(0), Node::State(1)).unwrap();
        let b = connect(&mut g, 0, Node::AnyState, Node::State(1)).unwrap();
        let mut copy = g.layers[0].clone();
        copy.transitions.push(copy.transitions[a].clone());
        assert_eq!(reorder_transition(&mut copy, 2, true), 0);
        assert_eq!(reorder_transition(&mut copy, 0, true), 0);
        assert_eq!(
            reorder_transition(&mut copy, 1, false),
            1,
            "any-state order is separate"
        );
        let l = &mut g.layers[0];
        let d = duplicate_state(l, 0).unwrap();
        assert_eq!(l.states[d].name, "Idle 2");
        assert!(!delete(l, Selection::Node(Node::AnyState)));
        assert!(delete(l, Selection::Transition(b)));
        assert!(delete(l, Selection::Node(Node::State(0))));
        assert!(l.transitions.is_empty());
        assert_eq!(l.entry, "Walk", "the entry moves to the first state left");
        assert!(!delete(l, Selection::Node(Node::State(9))));
    }

    #[test]
    fn new_blend_spaces_create_their_parameters() {
        let mut g = AnimGraph::default();
        let clips = vec!["Idle".to_string(), "Walk".into(), "Run".into()];
        let AnimMotion::Blend1D { parameter, points } = new_blend(&mut g, false, &clips) else {
            panic!()
        };
        assert_eq!(parameter, "speed");
        assert_eq!(points.len(), 3);
        assert_eq!(g.parameters.len(), 1);
        let AnimMotion::Blend2D { x, y, points } = new_blend(&mut g, true, &clips) else {
            panic!()
        };
        assert_eq!((x.as_str(), y.as_str()), ("speed", "move_y"));
        assert_eq!(points[1].position, GVec2::new(0.0, 1.0));
    }

    #[test]
    fn blend_plots_map_both_ways() {
        let plot = BlendPlot::around(&[GVec2::ZERO, GVec2::new(4.0, 0.0)], false);
        assert_eq!((plot.min.y, plot.max.y), (-1.0, 1.0));
        assert!(plot.min.x < 0.0 && plot.max.x > 4.0);
        let r = Rect::from_min_size(pos2(10.0, 10.0), vec2(200.0, 100.0));
        let v = GVec2::new(2.0, 0.5);
        assert!((plot.to_value(r, plot.to_screen(r, v)) - v).length() < 1e-4);
        let empty = BlendPlot::around(&[], true);
        assert!(empty.min.x < -1.0 && empty.max.y > 1.0);
        assert_eq!(trim(0.5), "0.5");
        assert_eq!(trim(2.0), "2");
        assert_eq!(trim(-0.0001), "0");
    }
}
