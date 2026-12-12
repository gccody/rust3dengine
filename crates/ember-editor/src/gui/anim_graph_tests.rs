//! End-to-end tests of the animation graph panel: the whole editor runs with real egui
//! pointer and key events (see [`super::harness`]) on the Fox model of `many_foxes`, so
//! what a drag, a Shift+drag, a click and Delete do to the graph file is what an animator
//! gets, undo included.

use egui::{Event, Key, Modifiers, Pos2, Rect, pos2, vec2};
use ember_runtime::core::EntityId;
use ember_runtime::core::anim_graph::AnimGraph;

use super::harness::Harness;
use super::state::Tab;

const GRAPH: &str = "assets/animation/fox.animgraph.ron";

fn fox_graph() -> (Harness, EntityId) {
    fox_graph_on(vec2(1600.0, 1000.0))
}

/// [`fox_graph`] on a screen of the given size (a tall one shows the whole details column).
fn fox_graph_on(screen: egui::Vec2) -> (Harness, EntityId) {
    let mut h = Harness::with_screen(screen);
    let models = h.core.project_dir.join("assets/models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/many_foxes/assets/models/Fox.glb"),
        models.join("Fox.glb"),
    )
    .unwrap();
    let fox = h
        .core
        .import_model("assets/models/Fox.glb", None, None)
        .unwrap();
    h.core
        .create_anim_graph(GRAPH, Some("assets/models/Fox.glb"))
        .unwrap();
    h.core.assign_anim_graph(fox, GRAPH).unwrap();
    h.ui.open_tab(Tab::AnimGraph(GRAPH.into()));
    for _ in 0..4 {
        h.idle();
    }
    (h, fox)
}

fn graph(h: &Harness) -> AnimGraph {
    h.core.read_anim_graph(GRAPH).unwrap()
}

/// The canvas node labelled `name`: the leftmost text with that label (the details
/// column on the right repeats state names).
fn node(h: &Harness, name: &str) -> Rect {
    h.texts()
        .iter()
        .filter(|(t, _)| t == name)
        .map(|(_, r)| *r)
        .min_by(|a, b| a.left().total_cmp(&b.left()))
        .unwrap_or_else(|| panic!("no node {name}: {:?}", h.texts()))
}

fn shift_drag(h: &mut Harness, from: Pos2, to: Pos2) {
    h.frame(vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
    h.drag(from, to, 8);
    h.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    h.idle();
}

#[test]
fn nodes_move_transitions_draw_and_delete_with_undo() {
    let (mut h, _) = fox_graph();
    let before = graph(&h);
    assert_eq!(before.layers[0].entry, "Locomotion");
    let loco = before.layers[0].state_index("Locomotion").unwrap();
    let y0 = before.layers[0].states[loco].position.y;

    // Dragging a node moves it (snapped to the grid) as one undo step.
    let at = node(&h, "Locomotion").center();
    h.drag(at, at + vec2(0.0, 120.0), 8);
    h.idle();
    let moved = graph(&h);
    let y1 = moved.layers[0].states[loco].position.y;
    assert!(y1 > y0 + 60.0, "{y0} -> {y1}");
    assert_eq!(y1 % 10.0, 0.0, "nodes snap to the grid");
    assert_eq!(h.core.history.undo_label(), Some("Move node"));

    // Shift+drag from a node to another draws a transition.
    let from = node(&h, "Locomotion").center();
    let to = node(&h, "Run").center();
    shift_drag(&mut h, from, to);
    let g = graph(&h);
    assert_eq!(
        g.layers[0].transitions.len(),
        1,
        "{:?}",
        g.layers[0].transitions
    );
    let t = &g.layers[0].transitions[0];
    assert_eq!((t.from.as_str(), t.to.as_str()), ("Locomotion", "Run"));
    assert_eq!(t.conditions[0].parameter, "speed");
    // The new transition is selected: the details column edits it.
    assert!(h.find("Conditions (all must hold)").is_some());

    // Click a state, Delete removes it with its transitions; undo brings both back.
    let run = node(&h, "Run").center();
    h.click(run);
    h.idle();
    assert!(
        h.find("Transitions out").is_some(),
        "the state's details show"
    );
    h.key(Key::Delete, Modifiers::NONE);
    h.idle();
    let g = graph(&h);
    assert!(g.layers[0].state_index("Run").is_none());
    assert!(g.layers[0].transitions.is_empty());
    h.key(Key::Z, Modifiers::COMMAND);
    h.idle();
    h.idle();
    let g = graph(&h);
    assert!(g.layers[0].state_index("Run").is_some());
    assert_eq!(g.layers[0].transitions.len(), 1);
    assert!(
        h.texts().iter().any(|(t, _)| t == "Run"),
        "the panel reloads the file"
    );
}

#[test]
fn parameters_are_added_and_the_blend_editor_previews_weights() {
    let (mut h, _) = fox_graph();
    // The + of the Parameters column adds a parameter of the chosen type.
    let header = h.find("Parameters").unwrap();
    let plus = h
        .texts()
        .iter()
        .filter(|(t, r)| t == super::icons::PLUS && (r.center().y - header.center().y).abs() < 8.0)
        .map(|(_, r)| *r)
        .next()
        .unwrap();
    h.click(plus.center());
    h.idle();
    let bool_item = h.find("bool").unwrap();
    h.click(bool_item.center());
    h.idle();
    h.idle();
    let g = graph(&h);
    assert!(
        g.parameters
            .iter()
            .any(|p| p.name == "grounded"
                && p.kind == ember_runtime::core::anim_graph::ParamKind::Bool),
        "{:?}",
        g.parameters
    );
    assert_eq!(h.core.history.undo_label(), Some("Add parameter"));

    // Click the Locomotion state: its blend space editor shows each clip's weight.
    let at = node(&h, "Locomotion").center();
    h.click(at);
    h.idle();
    assert!(h.find("Blend space").is_some(), "{:?}", h.texts());
    // At the preview point 0 the first clip plays alone.
    assert!(
        h.texts().iter().any(|(t, _)| t.ends_with("100%")),
        "{:?}",
        h.texts()
    );
    // Clicking the plot moves the preview point: two clips share the weight.
    let walk = h.find_containing("Walk").unwrap();
    let run = h
        .texts()
        .iter()
        .filter(|(t, _)| t == "Run")
        .map(|(_, r)| *r)
        .max_by(|a, b| a.left().total_cmp(&b.left()))
        .unwrap();
    // Labels sit just above or below their dot on the line.
    let line_y = (walk.center().y + run.center().y) * 0.5;
    let mid = pos2((walk.center().x + run.center().x) * 0.5, line_y);
    h.click(mid);
    h.idle();
    let shared = h
        .texts()
        .iter()
        .filter(|(t, _)| (t.starts_with("Walk ") || t.starts_with("Run ")) && t.ends_with('%'))
        .count();
    assert_eq!(shared, 2, "{:?}", h.texts());
    assert!(
        h.ui.anim_graphs[GRAPH].blend_cursor.x > 1.5,
        "the preview point moved between Walk and Run"
    );
}

#[test]
fn play_mode_shows_the_running_graph_live() {
    let (mut h, fox) = fox_graph();
    h.core.start_play().unwrap();
    // The window steps the game between frames; the harness draws only.
    h.core.step(3, 1.0 / 60.0).unwrap();
    h.idle();
    assert!(h.find_containing("Live").is_some(), "{:?}", h.texts());
    let snap = h.ui.anim_graphs[GRAPH]
        .snapshot
        .clone()
        .expect("live state");
    assert_eq!(snap.layers[0].state.as_deref(), Some("Locomotion"));
    // A value set from the parameters column reaches the running graph.
    h.core.set_anim_graph_parameter(fox, "speed", 3.0).unwrap();
    h.core.step(1, 1.0 / 60.0).unwrap();
    h.idle();
    let snap = h.ui.anim_graphs[GRAPH].snapshot.clone().unwrap();
    let speed = snap.parameters.iter().find(|p| p.name == "speed").unwrap();
    assert_eq!(speed.value, 3.0);
    assert!(
        h.texts().iter().any(|(t, _)| t == "3.000"),
        "{:?}",
        h.texts()
    );
    h.core.stop_play();
    h.idle();
    assert!(h.ui.anim_graphs[GRAPH].snapshot.is_none());
}

/// Review item: with the preview open, Play shows the debugged character's live values,
/// never the preview's stale hand-set ones, and the preview plays what the character
/// plays; stopping gives the preview its own values back.
#[test]
fn the_preview_never_masks_the_live_character() {
    let (mut h, fox) = fox_graph();
    {
        let doc = h.ui.anim_graphs.get_mut(GRAPH).unwrap();
        super::anim_preview_ui::toggle(&mut h.core, doc);
    }
    h.idle();
    h.idle();
    // Set by hand in the preview: 4.
    assert!(super::anim_preview_ui::set_param(&mut h.core, GRAPH, "speed", 4.0).is_some());
    h.idle();
    let speed = |s: &ember_runtime::anim_graph::GraphSnapshot| {
        s.parameters
            .iter()
            .find(|p| p.name == "speed")
            .unwrap()
            .value
    };
    assert_eq!(
        speed(h.ui.anim_graphs[GRAPH].snapshot.as_ref().unwrap()),
        4.0
    );

    h.core.start_play().unwrap();
    h.core.set_anim_graph_parameter(fox, "speed", 0.75).unwrap();
    h.core.step(2, 1.0 / 60.0).unwrap();
    h.idle();
    h.idle();
    let shown = h.ui.anim_graphs[GRAPH]
        .snapshot
        .clone()
        .expect("live state");
    assert_eq!(
        speed(&shown),
        0.75,
        "the panels show the character, not the preview"
    );
    assert!(
        h.texts().iter().any(|(t, _)| t == "0.750"),
        "{:?}",
        h.texts()
    );
    assert!(
        !h.texts().iter().any(|(t, _)| t == "4.000"),
        "no stale preview value"
    );
    // The preview mirrors the character.
    let preview = h.core.anim_preview(GRAPH).unwrap();
    assert!(preview.mirroring());
    assert_eq!(speed(&preview.graph_state().unwrap()), 0.75);
    assert!(
        h.find_containing("While the game runs the preview plays what")
            .is_some()
    );

    h.core.stop_play();
    h.idle();
    h.idle();
    let preview = h.core.anim_preview(GRAPH).unwrap();
    assert!(!preview.mirroring());
    assert_eq!(
        speed(&preview.graph_state().unwrap()),
        4.0,
        "the hand-set value is back"
    );
    assert_eq!(
        speed(h.ui.anim_graphs[GRAPH].snapshot.as_ref().unwrap()),
        4.0
    );
}

#[test]
fn montage_slots_are_added_masked_and_deleted() {
    let (mut h, _) = fox_graph_on(vec2(1600.0, 2200.0));
    // With nothing selected the details column edits the layer and the graph's slots.
    let add = h
        .find_containing("Add slot")
        .unwrap_or_else(|| panic!("{:?}", h.texts()));
    h.click(add.center());
    h.idle();
    h.idle();
    let g = graph(&h);
    assert_eq!(g.slots.len(), 1, "{:?}", g.slots);
    assert_eq!(g.slots[0].name, "UpperBody");
    assert!(g.slots[0].mask.is_empty());
    assert_eq!(h.core.history.undo_label(), Some("Change montage slots"));

    // The slot's mask picker (the base layer has none) adds a bone.
    let picker = h
        .texts()
        .iter()
        .filter(|(t, _)| t == "Every bone (add one…)")
        .map(|(_, r)| *r)
        .max_by(|a, b| a.top().total_cmp(&b.top()))
        .unwrap();
    // The column keeps its width from frame to frame (a too-wide row would grow it).
    for _ in 0..3 {
        h.idle();
        assert_eq!(h.find("Every bone (add one…)"), Some(picker));
    }
    h.click(picker.center());
    h.idle();
    let spine = h
        .texts()
        .iter()
        .find(|(t, r)| t.contains("Spine") && r.top() > 0.0)
        .map(|(t, r)| (t.clone(), *r))
        .unwrap_or_else(|| panic!("{:?}", h.texts()));
    h.click(spine.1.center());
    h.idle();
    h.idle();
    let g = graph(&h);
    assert_eq!(g.slots[0].mask, vec![spine.0.clone()]);
    assert!(g.layers[0].mask.is_empty(), "the layer mask is separate");
    // The graph still validates and compiles with the slot.
    assert!(g.validate().is_empty(), "{:?}", g.validate());

    // Undo takes the bone back off; the trash button deletes the slot.
    h.key(Key::Z, Modifiers::COMMAND);
    h.idle();
    h.idle();
    assert!(graph(&h).slots[0].mask.is_empty());
    let trash = h
        .texts()
        .iter()
        .filter(|(t, _)| t == super::icons::TRASH)
        .map(|(_, r)| *r)
        .max_by(|a, b| a.top().total_cmp(&b.top()))
        .unwrap();
    h.click(trash.center());
    h.idle();
    h.idle();
    assert!(graph(&h).slots.is_empty());
}
