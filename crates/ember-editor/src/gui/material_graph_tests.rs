//! End-to-end tests of the material graph panel: the whole editor runs with real egui
//! pointer and key events (see [`super::harness`]), so what a right-click, a typed search,
//! a drag between pins, Ctrl+C/V and Delete do to the `.matgraph` file is what a technical
//! artist gets, undo included.

use egui::{Key, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use ember_runtime::core::glam::Vec2;
use ember_runtime::core::material_graph::{MaterialGraph, MathOp, NodeKind};

use super::harness::Harness;
use super::state::Tab;

const GRAPH: &str = "assets/materials/lava.matgraph";

fn open(graph: Option<&MaterialGraph>) -> Harness {
    let mut h = Harness::with_screen(vec2(1600.0, 1000.0));
    h.core.create_material_graph(GRAPH, graph).unwrap();
    h.ui.open_tab(Tab::MaterialGraph(GRAPH.into()));
    for _ in 0..4 {
        h.idle();
    }
    h
}

fn graph(h: &Harness) -> MaterialGraph {
    h.core.read_material_graph(GRAPH).unwrap()
}

fn zoom(h: &Harness) -> f32 {
    h.ui.material_graphs[GRAPH].view.as_ref().unwrap().zoom
}

/// The canvas text `label` (leftmost: the details column repeats some names).
fn canvas_text(h: &Harness, label: &str) -> Rect {
    h.texts()
        .iter()
        .filter(|(t, _)| t == label)
        .map(|(_, r)| *r)
        .min_by(|a, b| a.left().total_cmp(&b.left()))
        .unwrap_or_else(|| panic!("no text {label}: {:?}", h.texts()))
}

/// Screen position of the output pin labelled `label` (labels sit 10 points inside it).
fn output_pin(h: &Harness, label: &str) -> Pos2 {
    let r = canvas_text(h, label);
    pos2(r.right() + 10.0 * zoom(h), r.center().y)
}

/// Screen position of the input pin labelled `label`.
fn input_pin(h: &Harness, label: &str) -> Pos2 {
    let r = h
        .texts()
        .iter()
        // Unconnected inputs show their default after two spaces ("Scale  1").
        .filter(|(t, _)| t == label || t.starts_with(&format!("{label}  ")))
        .map(|(_, r)| *r)
        .min_by(|a, b| a.left().total_cmp(&b.left()))
        .unwrap_or_else(|| panic!("no pin {label}: {:?}", h.texts()));
    pos2(r.left() - 10.0 * zoom(h), r.center().y)
}

/// An empty spot of the canvas (its lower-left corner, away from the starter nodes).
fn empty_spot(h: &Harness) -> Pos2 {
    let panel = h.panel(&Tab::MaterialGraph(GRAPH.into()));
    pos2(panel.left() + 60.0, panel.bottom() - 60.0)
}

fn count(g: &MaterialGraph, f: impl Fn(&NodeKind) -> bool) -> usize {
    g.nodes.iter().filter(|n| f(&n.kind)).count()
}

fn is_multiply(k: &NodeKind) -> bool {
    matches!(k, NodeKind::Math(MathOp::Multiply))
}

#[test]
fn nodes_are_added_wired_copied_and_deleted_with_undo() {
    let mut h = open(None);
    let before = graph(&h);
    assert_eq!(
        before.nodes.len(),
        3,
        "the starter graph: output + two parameters"
    );
    assert!(h.find_containing("Compiles").is_some());

    // Right-click the canvas, type, Enter: the node lands under the click.
    h.click_with(empty_spot(&h), PointerButton::Secondary);
    h.idle();
    assert!(h.find("Add node").is_some(), "the add menu opens");
    h.type_text("multiply");
    h.idle();
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    h.idle();
    let g = graph(&h);
    assert_eq!(count(&g, is_multiply), 1, "{:?}", g.nodes);
    assert_eq!(h.core.history.undo_label(), Some("Add Multiply"));

    // Drag from its Result pin to the Emissive input of the output node.
    let from = output_pin(&h, "Result");
    let to = input_pin(&h, "Emissive");
    h.drag(from, to, 10);
    h.idle();
    h.idle();
    let g = graph(&h);
    let mul = g.nodes.iter().find(|n| is_multiply(&n.kind)).unwrap().id;
    let out = g.output_node().unwrap();
    assert!(
        g.links
            .iter()
            .any(|l| l.from == mul && l.to == out && l.input == "emissive"),
        "{:?}",
        g.links
    );
    assert_eq!(h.core.history.undo_label(), Some("Connect"));

    // Ctrl+C / Ctrl+V duplicates the selected node through the clipboard.
    h.click(canvas_text(&h, "Multiply").center());
    h.idle();
    h.key(Key::C, Modifiers::COMMAND);
    assert!(
        h.clipboard.starts_with("// ember material graph nodes"),
        "{}",
        h.clipboard
    );
    h.hover(empty_spot(&h) + vec2(200.0, -40.0));
    h.key(Key::V, Modifiers::COMMAND);
    h.idle();
    h.idle();
    assert_eq!(count(&graph(&h), is_multiply), 2);

    // Delete removes the (pasted, selected) node; undo restores it, the panel reloads.
    h.key(Key::Delete, Modifiers::NONE);
    h.idle();
    h.idle();
    assert_eq!(count(&graph(&h), is_multiply), 1);
    h.key(Key::Z, Modifiers::COMMAND);
    h.idle();
    h.idle();
    assert_eq!(count(&graph(&h), is_multiply), 2);
    assert_eq!(
        count(
            &h.ui.material_graphs[GRAPH].graph.clone().unwrap(),
            is_multiply
        ),
        2
    );
}

#[test]
fn dragging_a_wire_into_empty_space_offers_matching_nodes() {
    let mut h = open(None);
    // From the colour parameter's RGB output into nothing: the menu opens for the wire.
    let from = output_pin(&h, "RGB");
    h.drag(from, empty_spot(&h), 10);
    h.idle();
    assert!(
        h.find("Add a node for this wire").is_some(),
        "{:?}",
        h.texts()
    );
    h.type_text("one minus");
    h.idle();
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    h.idle();
    let g = graph(&h);
    let n = g
        .nodes
        .iter()
        .find(|n| matches!(n.kind, NodeKind::Math(MathOp::OneMinus)))
        .unwrap_or_else(|| panic!("{:?}", g.nodes));
    let param = g
        .nodes
        .iter()
        .find(|n| matches!(n.kind, NodeKind::ColorParameter { .. }))
        .unwrap()
        .id;
    assert!(
        g.links.iter().any(|l| l.from == param && l.to == n.id),
        "{:?}",
        g.links
    );
}

#[test]
fn type_errors_are_shown_on_the_node_and_in_the_toolbar() {
    // A UV (vec2) cannot become a colour (vec3): the compiler refuses to guess a channel.
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    let uv = g.add_node(NodeKind::TexCoord, Vec2::new(0.0, 0.0)).unwrap();
    g.connect(uv, "uv", out, "base_color").unwrap();
    let mut h = open(Some(&g));
    assert!(h.find_containing("1 error").is_some(), "{:?}", h.texts());
    let message = h.texts_containing("Base Color:");
    assert!(
        message.iter().any(|t| t.contains("vec2")),
        "the node says what is wrong: {message:?}"
    );
    // Alt+click on the input pin cuts the wire; the graph compiles again.
    let pin = input_pin(&h, "Base Color");
    h.frame(vec![egui::Event::ModifiersChanged(Modifiers::ALT)]);
    h.click(pin);
    h.frame(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
    h.idle();
    h.idle();
    assert!(graph(&h).links.is_empty(), "{:?}", graph(&h).links);
    assert!(h.find_containing("Compiles").is_some(), "{:?}", h.texts());
}

#[test]
fn a_wire_dropped_on_a_node_connects_to_its_first_free_input() {
    // A UV output and a Multiply node: dropping the wire anywhere on the node (here its
    // title) wires the first free input, then the next one.
    let mut g = MaterialGraph::default();
    let uv = g
        .add_node(NodeKind::TexCoord, Vec2::new(-150.0, 260.0))
        .unwrap();
    let mul = g
        .add_node(NodeKind::Math(MathOp::Multiply), Vec2::new(150.0, 260.0))
        .unwrap();
    let mut h = open(Some(&g));
    let title = canvas_text(&h, "Multiply").center();
    h.drag(output_pin(&h, "UV"), title, 10);
    h.idle();
    h.idle();
    let wired = |h: &Harness| -> Vec<String> {
        graph(h)
            .links
            .iter()
            .filter(|l| l.from == uv && l.to == mul)
            .map(|l| l.input.clone())
            .collect()
    };
    assert_eq!(wired(&h), ["a"], "{:?}", graph(&h).links);
    assert_eq!(h.core.history.undo_label(), Some("Connect"));
    h.drag(output_pin(&h, "UV"), title, 10);
    h.idle();
    h.idle();
    assert_eq!(wired(&h), ["a", "b"], "{:?}", graph(&h).links);
    // No add menu opened: the drop found its pin.
    assert!(h.find("Add a node for this wire").is_none());
}

/// Nodes added one after another from the toolbar's Add node button (or at one
/// pointer position) never land on each other or on the starter nodes.
#[test]
fn new_nodes_never_stack_on_other_nodes() {
    use super::material_graph_view::node_rect;
    let mut h = open(None);
    for query in ["voronoi", "multiply", "lerp", "noise"] {
        let button = h
            .find_containing("Add node")
            .expect("the toolbar's Add node");
        h.click(button.center());
        h.idle();
        h.type_text(query);
        h.idle();
        h.key(Key::Enter, Modifiers::NONE);
        h.idle();
        h.idle();
    }
    let g = graph(&h);
    assert_eq!(g.nodes.len(), 7, "{:?}", g.nodes);
    let rects: Vec<_> = g
        .nodes
        .iter()
        .map(|n| node_rect(&g, n.id).unwrap())
        .collect();
    for (i, a) in rects.iter().enumerate() {
        for b in &rects[i + 1..] {
            assert!(!a.intersects(*b), "{a:?} overlaps {b:?}");
        }
    }
}

#[test]
fn a_project_function_is_added_from_the_menu_and_shows_its_own_pin_names() {
    let dir_fn = "assets/functions/wet_rock.matfunc";
    let mut h = Harness::with_screen(vec2(1600.0, 1000.0));
    h.core.create_material_function(dir_fn, true).unwrap();
    h.core.create_material_graph(GRAPH, None).unwrap();
    h.ui.open_tab(Tab::MaterialGraph(GRAPH.into()));
    for _ in 0..4 {
        h.idle();
    }
    h.click_with(empty_spot(&h), PointerButton::Secondary);
    h.idle();
    h.type_text("wet rock");
    h.idle();
    assert!(
        h.find_containing("Layer · wet_rock").is_some(),
        "{:?}",
        h.texts()
    );
    h.key(Key::Enter, Modifiers::NONE);
    h.idle();
    h.idle();
    let g = graph(&h);
    assert_eq!(
        count(
            &g,
            |k| matches!(k, NodeKind::Function(c) if c.path == dir_fn)
        ),
        1,
        "{:?}",
        g.nodes
    );
    // The call shows the function's own input and output names.
    assert!(h.find_containing("Tint").is_some(), "{:?}", h.texts());
    assert!(h.find("Layer").is_some(), "{:?}", h.texts());
    // Wire the layer into the Material Attributes: the graph still compiles.
    let from = output_pin(&h, "Layer");
    let to = input_pin(&h, "Material Attributes");
    h.drag(from, to, 10);
    h.idle();
    h.idle();
    assert!(h.find_containing("Compiles").is_some(), "{:?}", h.texts());
    let g = graph(&h);
    assert!(
        g.links.iter().any(|l| l.input == "attributes"),
        "{:?}",
        g.links
    );
}
