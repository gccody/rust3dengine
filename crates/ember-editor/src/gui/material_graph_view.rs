//! Geometry and pure edit helpers of the material graph panel
//! ([`super::material_graph_ui`]): node and pin layout, hit testing, wire curves, box
//! selection, comment boxes, the searchable add-node menu and which pins a dragged wire
//! can connect to. The panel feeds pointer positions to these and draws their results, so
//! what a click or drag does is tested without a window. Pan and zoom reuse the animation
//! graph's [`GraphView`](super::anim_graph_view::GraphView).

use std::collections::BTreeSet;

use egui::{Pos2, Rect, Vec2, pos2, vec2};
use ember_runtime::core::glam::Vec2 as GVec2;
use ember_runtime::core::material_graph::{
    CatalogEntry, MaterialGraph, NodeKind, OutputSpec, PinClass, PinSpec, ValueType, catalog,
    node_inputs, node_outputs,
};

/// Width of a node (graph units).
pub const NODE_WIDTH: f32 = 184.0;
/// Height of a node's title bar.
pub const HEADER: f32 = 26.0;
/// Height of one pin row.
pub const ROW: f32 = 20.0;
/// Extra height of nodes that show a value (constants, parameters) under their pins.
pub const BODY_LINE: f32 = 18.0;
/// Pointer distance (graph units) within which a pin is hit.
pub const PIN_GRAB: f32 = 9.0;
/// Height of a comment box's title bar.
pub const COMMENT_HEADER: f32 = 24.0;
/// Size of a comment box's resize corner.
pub const COMMENT_CORNER: f32 = 14.0;

/// One pin of a node.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PinRef {
    /// The node.
    pub node: u32,
    /// The pin name.
    pub pin: String,
    /// Whether it is an input (else an output).
    pub input: bool,
}

/// Whether `kind` shows a value line under its pins.
#[must_use]
pub fn has_body(kind: &NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Scalar(_)
            | NodeKind::Vector2(_)
            | NodeKind::Vector3(_)
            | NodeKind::Vector4(_)
            | NodeKind::Color(_)
            | NodeKind::ScalarParameter { .. }
            | NodeKind::VectorParameter { .. }
            | NodeKind::ColorParameter { .. }
            | NodeKind::TextureParameter { .. }
    )
}

/// The size of a node of `kind` (graph units).
#[must_use]
pub fn node_size(kind: &NodeKind) -> Vec2 {
    let rows = node_inputs(kind).len().max(node_outputs(kind).len()).max(1);
    let body = if has_body(kind) { BODY_LINE } else { 0.0 };
    vec2(NODE_WIDTH, HEADER + rows as f32 * ROW + body + 6.0)
}

/// The rectangle of node `id` (graph units).
#[must_use]
pub fn node_rect(graph: &MaterialGraph, id: u32) -> Option<Rect> {
    let n = graph.node(id)?;
    Some(Rect::from_min_size(
        pos2(n.pos.x, n.pos.y),
        node_size(&n.kind),
    ))
}

/// Where input pin `index` of a node at `pos` sits.
#[must_use]
pub fn input_pos(pos: GVec2, index: usize) -> Pos2 {
    pos2(pos.x, pos.y + HEADER + (index as f32 + 0.5) * ROW)
}

/// Where output pin `index` of a node at `pos` sits.
#[must_use]
pub fn output_pos(pos: GVec2, index: usize) -> Pos2 {
    pos2(
        pos.x + NODE_WIDTH,
        pos.y + HEADER + (index as f32 + 0.5) * ROW,
    )
}

/// Where pin `pin` is (graph units).
#[must_use]
pub fn pin_pos(graph: &MaterialGraph, pin: &PinRef) -> Option<Pos2> {
    let n = graph.node(pin.node)?;
    if pin.input {
        let i = node_inputs(&n.kind)
            .iter()
            .position(|p| p.name == pin.pin)?;
        Some(input_pos(n.pos, i))
    } else {
        let i = node_outputs(&n.kind)
            .iter()
            .position(|p| p.name == pin.pin)?;
        Some(output_pos(n.pos, i))
    }
}

/// The pin under graph point `g` (nodes drawn last first).
#[must_use]
pub fn pin_at(graph: &MaterialGraph, g: GVec2) -> Option<PinRef> {
    let p = pos2(g.x, g.y);
    for n in graph.nodes.iter().rev() {
        for (i, spec) in node_inputs(&n.kind).iter().enumerate() {
            if input_pos(n.pos, i).distance(p) <= PIN_GRAB {
                return Some(PinRef {
                    node: n.id,
                    pin: spec.name.to_string(),
                    input: true,
                });
            }
        }
        for (i, spec) in node_outputs(&n.kind).iter().enumerate() {
            if output_pos(n.pos, i).distance(p) <= PIN_GRAB {
                return Some(PinRef {
                    node: n.id,
                    pin: spec.name.to_string(),
                    input: false,
                });
            }
        }
    }
    None
}

/// The node under graph point `g` (the one drawn on top).
#[must_use]
pub fn node_at(graph: &MaterialGraph, g: GVec2) -> Option<u32> {
    let p = pos2(g.x, g.y);
    graph
        .nodes
        .iter()
        .rev()
        .find(|n| Rect::from_min_size(pos2(n.pos.x, n.pos.y), node_size(&n.kind)).contains(p))
        .map(|n| n.id)
}

/// Nodes whose rectangle intersects `rect` (graph units): what a box selection picks.
#[must_use]
pub fn nodes_in_rect(graph: &MaterialGraph, rect: Rect) -> BTreeSet<u32> {
    graph
        .nodes
        .iter()
        .filter(|n| {
            Rect::from_min_size(pos2(n.pos.x, n.pos.y), node_size(&n.kind)).intersects(rect)
        })
        .map(|n| n.id)
        .collect()
}

/// The rectangle of comment `index`.
#[must_use]
pub fn comment_rect(graph: &MaterialGraph, index: usize) -> Option<Rect> {
    let c = graph.comments.get(index)?;
    Some(Rect::from_min_size(
        pos2(c.pos.x, c.pos.y),
        vec2(c.size.x.max(60.0), c.size.y.max(COMMENT_HEADER + 10.0)),
    ))
}

/// What part of a comment box a graph point hits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentHit {
    /// The title bar (drag moves the box and the nodes inside it).
    Header(usize),
    /// The bottom-right corner (drag resizes).
    Corner(usize),
}

/// The comment part under graph point `g` (the box body itself is not hit, so nodes and
/// empty space inside a comment stay clickable).
#[must_use]
pub fn comment_at(graph: &MaterialGraph, g: GVec2) -> Option<CommentHit> {
    let p = pos2(g.x, g.y);
    (0..graph.comments.len()).rev().find_map(|i| {
        let r = comment_rect(graph, i)?;
        let corner = Rect::from_min_max(r.max - vec2(COMMENT_CORNER, COMMENT_CORNER), r.max);
        if corner.contains(p) {
            return Some(CommentHit::Corner(i));
        }
        let header = Rect::from_min_size(r.min, vec2(r.width(), COMMENT_HEADER));
        header.contains(p).then_some(CommentHit::Header(i))
    })
}

/// Nodes lying entirely inside comment `index` (they move with it).
#[must_use]
pub fn nodes_in_comment(graph: &MaterialGraph, index: usize) -> Vec<u32> {
    let Some(r) = comment_rect(graph, index) else {
        return Vec::new();
    };
    graph
        .nodes
        .iter()
        .filter(|n| {
            r.contains_rect(Rect::from_min_size(
                pos2(n.pos.x, n.pos.y),
                node_size(&n.kind),
            ))
        })
        .map(|n| n.id)
        .collect()
}

/// A comment box around `ids` (with a margin and room for its title), or a default box at
/// `at` when nothing is selected.
#[must_use]
pub fn comment_around(graph: &MaterialGraph, ids: &BTreeSet<u32>, at: GVec2) -> (GVec2, GVec2) {
    let bounds = ids
        .iter()
        .filter_map(|id| node_rect(graph, *id))
        .reduce(|a, b| a.union(b));
    match bounds {
        Some(b) => {
            let r = b.expand2(vec2(20.0, 20.0));
            let min = r.min - vec2(0.0, COMMENT_HEADER);
            (
                GVec2::new(min.x, min.y),
                GVec2::new(r.width(), r.height() + COMMENT_HEADER),
            )
        }
        None => (at, GVec2::new(320.0, 200.0)),
    }
}

/// Every node rectangle and comment box (for framing).
#[must_use]
pub fn all_rects(graph: &MaterialGraph) -> Vec<Rect> {
    graph
        .nodes
        .iter()
        .map(|n| Rect::from_min_size(pos2(n.pos.x, n.pos.y), node_size(&n.kind)))
        .chain((0..graph.comments.len()).filter_map(|i| comment_rect(graph, i)))
        .collect()
}

/// Points of the wire from output position `a` to input position `b` (a cubic curve
/// leaving and entering horizontally, like every node editor's wires).
#[must_use]
pub fn wire_points(a: Pos2, b: Pos2, segments: usize) -> Vec<Pos2> {
    let dx = ((b.x - a.x).abs() * 0.5).max(40.0);
    let c1 = a + vec2(dx, 0.0);
    let c2 = b - vec2(dx, 0.0);
    (0..=segments)
        .map(|i| {
            let t = i as f32 / segments.max(1) as f32;
            let u = 1.0 - t;
            let p = a.to_vec2() * (u * u * u)
                + c1.to_vec2() * (3.0 * u * u * t)
                + c2.to_vec2() * (3.0 * u * t * t)
                + b.to_vec2() * (t * t * t);
            p.to_pos2()
        })
        .collect()
}

/// Whether a value of type `ty` (`None`: a generic output, anything numeric) may go into
/// an input of class `class` (the promotion rules, see
/// [`ValueType::convert`]).
#[must_use]
pub fn accepts(class: PinClass, ty: Option<ValueType>) -> bool {
    let Some(ty) = ty else {
        return !matches!(class, PinClass::Fixed(ValueType::Texture));
    };
    match class {
        PinClass::Fixed(target) => ty.convert("x", target).is_ok(),
        PinClass::Generic | PinClass::Any | PinClass::Coords => ty != ValueType::Texture,
    }
}

/// The type an output pin delivers: its fixed type, else what the last check found.
#[must_use]
pub fn output_type(
    spec: &OutputSpec,
    node: u32,
    types: &std::collections::BTreeMap<(u32, String), ValueType>,
) -> Option<ValueType> {
    spec.ty
        .or_else(|| types.get(&(node, spec.name.to_string())).copied())
}

/// The first input of `kind` a value of type `ty` can go into (where a wire dropped on a
/// new node connects).
#[must_use]
pub fn first_input(kind: &NodeKind, ty: Option<ValueType>) -> Option<&'static str> {
    let ins: Vec<PinSpec> = node_inputs(kind);
    // Prefer an exact type match, then anything that accepts it.
    ins.iter()
        .find(|p| matches!((p.class, ty), (PinClass::Fixed(a), Some(b)) if a == b))
        .or_else(|| ins.iter().find(|p| accepts(p.class, ty)))
        .map(|p| p.name)
}

/// The first output of `kind` that can go into an input of class `class`.
#[must_use]
pub fn first_output(kind: &NodeKind, class: PinClass) -> Option<&'static str> {
    node_outputs(kind)
        .iter()
        .find(|o| accepts(class, o.ty))
        .map(|o| o.name)
}

/// The add-node menu's entries for `query` (case-insensitive; titles starting with the
/// query first, then titles containing it, then category or keyword matches), limited to
/// nodes that can connect to `from` when a wire is being dropped.
#[must_use]
pub fn search(
    query: &str,
    from: Option<(&PinRef, Option<ValueType>, Option<PinClass>)>,
) -> Vec<CatalogEntry> {
    let q = query.trim().to_lowercase();
    let fits = |e: &CatalogEntry| match from {
        None => true,
        Some((pin, ty, _)) if !pin.input => first_input(&e.kind, ty).is_some(),
        Some((_, _, Some(class))) => first_output(&e.kind, class).is_some(),
        Some(_) => true,
    };
    let mut ranked: Vec<(u8, usize, CatalogEntry)> = catalog()
        .into_iter()
        .enumerate()
        .filter(|(_, e)| fits(e))
        .filter_map(|(i, e)| {
            let title = e.title.to_lowercase();
            let category = e.category.to_lowercase();
            // Every word of a multi-word query must match the title, the category or a
            // keyword ("tex coord" finds Texture Coordinate).
            let word_matches = |w: &str| {
                title.split_whitespace().any(|t| t.starts_with(w))
                    || category.contains(w)
                    || e.keywords.split_whitespace().any(|k| k.starts_with(w))
            };
            let rank = if q.is_empty() || title.starts_with(&q) {
                0
            } else if title.contains(&q) {
                1
            } else if q.split_whitespace().all(word_matches) {
                2
            } else {
                return None;
            };
            Some((rank, i, e))
        })
        .collect();
    ranked.sort_by_key(|(rank, i, _)| (*rank, *i));
    ranked.into_iter().map(|(_, _, e)| e).collect()
}

/// Rounds a node position to the 8-unit grid.
#[must_use]
pub fn snap(p: GVec2) -> GVec2 {
    (p / 8.0).round() * 8.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::material_graph::MathOp;

    fn graph() -> (MaterialGraph, u32, u32) {
        let mut g = MaterialGraph::default();
        let a = g
            .add_node(NodeKind::Math(MathOp::Add), GVec2::new(0.0, 0.0))
            .unwrap();
        let t = g.add_node(NodeKind::Time, GVec2::new(-300.0, 0.0)).unwrap();
        (g, a, t)
    }

    #[test]
    fn pins_and_nodes_are_hit_where_they_are_drawn() {
        let (g, a, t) = graph();
        let first_in = input_pos(GVec2::ZERO, 0);
        let hit = pin_at(&g, GVec2::new(first_in.x + 2.0, first_in.y)).unwrap();
        assert_eq!(
            hit,
            PinRef {
                node: a,
                pin: "a".into(),
                input: true
            }
        );
        let out = output_pos(GVec2::new(-300.0, 0.0), 0);
        let hit = pin_at(&g, GVec2::new(out.x, out.y - 3.0)).unwrap();
        assert_eq!(
            hit,
            PinRef {
                node: t,
                pin: "time".into(),
                input: false
            }
        );
        assert_eq!(pin_pos(&g, &hit), Some(out));
        assert_eq!(node_at(&g, GVec2::new(20.0, 20.0)), Some(a));
        assert_eq!(node_at(&g, GVec2::new(-1000.0, 0.0)), None);
        let boxed = nodes_in_rect(
            &g,
            Rect::from_min_max(pos2(-400.0, -10.0), pos2(-200.0, 10.0)),
        );
        assert_eq!(boxed, BTreeSet::from([t]));
        // The output node has a row per pin.
        let out_node = g.output_node().unwrap();
        assert!(node_rect(&g, out_node).unwrap().height() > 9.0 * ROW);
    }

    #[test]
    fn comments_move_with_their_nodes_and_wrap_a_selection() {
        let (mut g, a, t) = graph();
        let (pos, size) = comment_around(&g, &BTreeSet::from([a, t]), GVec2::ZERO);
        g.comments
            .push(ember_runtime::core::material_graph::GraphComment {
                pos,
                size,
                ..Default::default()
            });
        let inside = nodes_in_comment(&g, 0);
        assert!(inside.contains(&a) && inside.contains(&t));
        let r = comment_rect(&g, 0).unwrap();
        assert_eq!(
            comment_at(&g, GVec2::new(r.min.x + 5.0, r.min.y + 5.0)),
            Some(CommentHit::Header(0))
        );
        assert_eq!(
            comment_at(&g, GVec2::new(r.max.x - 2.0, r.max.y - 2.0)),
            Some(CommentHit::Corner(0))
        );
        assert_eq!(comment_at(&g, GVec2::new(r.center().x, r.center().y)), None);
    }

    #[test]
    fn wires_start_and_end_on_the_pins() {
        let pts = wire_points(pos2(0.0, 0.0), pos2(200.0, 100.0), 16);
        assert_eq!(pts.len(), 17);
        assert!(pts[0].distance(pos2(0.0, 0.0)) < 1e-3);
        assert!(pts[16].distance(pos2(200.0, 100.0)) < 1e-3);
        // Leaves horizontally.
        assert!((pts[1].y - pts[0].y).abs() < (pts[1].x - pts[0].x));
    }

    #[test]
    fn the_add_menu_searches_and_filters_by_the_dragged_wire() {
        let all = search("", None);
        assert_eq!(all.len(), catalog().len());
        let mul = search("mul", None);
        assert_eq!(mul[0].title, "Multiply");
        let perlin = search("perlin", None);
        assert_eq!(perlin[0].title, "Gradient Noise");
        // Several words each match a word of the title or a keyword.
        assert_eq!(search("tex coord", None)[0].title, "Texture Coordinate");
        assert!(search("tex zebra", None).is_empty());
        // Dragging a texture output offers only nodes that take a texture.
        let from = PinRef {
            node: 1,
            pin: "texture".into(),
            input: false,
        };
        let tex = search("", Some((&from, Some(ValueType::Texture), None)));
        assert!(!tex.is_empty());
        assert!(
            tex.iter()
                .all(|e| matches!(e.kind, NodeKind::TextureSample | NodeKind::Triplanar))
        );
        // Dragging backwards from a texture input offers texture sources.
        let into = PinRef {
            node: 1,
            pin: "texture".into(),
            input: true,
        };
        let src = search(
            "",
            Some((&into, None, Some(PinClass::Fixed(ValueType::Texture)))),
        );
        assert!(src.iter().all(|e| matches!(
            e.kind,
            NodeKind::TextureParameter { .. } | NodeKind::MaterialTexture(_)
        )));
        assert_eq!(
            first_input(&NodeKind::TextureSample, Some(ValueType::Vec2)),
            Some("uv")
        );
        assert_eq!(
            first_input(&NodeKind::Math(MathOp::Add), Some(ValueType::Vec3)),
            Some("a")
        );
        assert_eq!(
            first_output(&NodeKind::TextureSample, PinClass::Fixed(ValueType::Float)),
            Some("rgba")
        );
    }

    #[test]
    fn promotion_rules_decide_what_connects() {
        use PinClass::Fixed;
        assert!(accepts(Fixed(ValueType::Vec3), Some(ValueType::Float)));
        assert!(accepts(Fixed(ValueType::Vec3), Some(ValueType::Vec4)));
        assert!(!accepts(Fixed(ValueType::Vec3), Some(ValueType::Vec2)));
        assert!(!accepts(Fixed(ValueType::Float), Some(ValueType::Texture)));
        assert!(accepts(PinClass::Generic, None));
        assert!(!accepts(Fixed(ValueType::Texture), None));
    }
}
