//! End-to-end tests of the particle emitter's module stack and its curve and gradient
//! editors: the whole editor runs with real egui pointer events (see [`super::harness`]),
//! because the round-4 and round-5 testers could not drag curve keys although every
//! geometry function had unit tests. Two of these tests reproduce the round-5 failure exactly: the
//! tester grabbed the middle of the curve line (no key there), and the key at age 1 sat
//! under the inspector's floating scroll bar, which took the drag and scrolled the panel.

use egui::{Key, Modifiers, PointerButton, Pos2, Rect};
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::particles::CurveInterpolation;
use ember_runtime::core::{EntityId, ParticleCurve, ParticleEmitter, ParticleGradient};

use super::harness::Harness;
use super::state::Tab;

fn emitter_harness(curve: ParticleCurve) -> (Harness, EntityId) {
    emitter_harness_with(ParticleEmitter {
        size_over_lifetime: curve,
        ..ParticleEmitter::default()
    })
}

fn emitter_harness_with(emitter: ParticleEmitter) -> (Harness, EntityId) {
    // A 1366×768 laptop: the smallest screen the editor is tested on.
    let mut h = Harness::with_screen(egui::vec2(1366.0, 768.0));
    let id = h.core.create_entity("Smoke", None, None).unwrap();
    h.core.active_world_mut().insert(id, emitter).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    (h, id)
}

fn emitter(h: &Harness, id: EntityId) -> ParticleEmitter {
    h.core
        .active_world()
        .get::<ParticleEmitter>(id)
        .map(|e| (*e).clone())
        .expect("emitter")
}

/// Runs frames until animations (smooth scrolling, opening sections) are over.
fn settle(h: &mut Harness) {
    for _ in 0..30 {
        h.idle();
    }
}

/// Opens a collapsed section (or module card) of the inspector by its header text,
/// scrolling the inspector until the header is on screen with room for the editor under
/// it. A card at the end of the inspector is opened where it is (the list cannot scroll
/// further), then scrolled up with its settings.
fn open_section(h: &mut Harness, title: &str) -> Rect {
    let panel = h.panel(&Tab::Inspector);
    let mut opened = false;
    let mut last = None;
    for _ in 0..60 {
        if let Some(r) = h.find_in(title, panel) {
            let roomy = r.bottom() < panel.bottom() - 220.0;
            if !opened && (roomy || last == Some(r)) {
                h.click(r.center());
                settle(h);
                opened = true;
                continue;
            }
            if opened && roomy {
                return h.find_in(title, panel).expect("header still shown");
            }
            last = Some(r);
        }
        h.hover(panel.center());
        h.frame(vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -120.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }]);
        settle(h);
    }
    panic!("section {title} not found: {:?}", h.texts_containing(title));
}

/// The area of the editor under the header `header`.
fn under(h: &Harness, header: Rect, height: f32) -> Rect {
    let panel = h.panel(&Tab::Inspector);
    Rect::from_min_max(
        egui::pos2(panel.left(), header.bottom()),
        egui::pos2(panel.right(), header.bottom() + height),
    )
}

/// The keys drawn in the graph under the header `header`, left to right.
fn graph_keys(h: &Harness, header: Rect) -> Vec<Pos2> {
    let mut keys = h.circles_in(under(h, header, 100.0));
    keys.sort_by(|a, b| a.x.total_cmp(&b.x));
    keys
}

/// A double click, then a pause so the next click is not counted with it.
fn double_click(h: &mut Harness, pos: Pos2) {
    h.click(pos);
    h.click(pos);
    settle(h);
}

#[test]
fn dragging_a_curve_key_moves_it() {
    let (mut h, id) = emitter_harness(ParticleCurve::from_keys(&[(0.0, 0.4), (0.5, 0.4)]));
    let header = open_section(&mut h, "Size over Life");
    let keys = graph_keys(&h, header);
    assert_eq!(keys.len(), 2, "two keys drawn: {keys:?}");
    // Drag the second key up and to the right, like a hand does.
    let from = keys[1];
    h.drag(from, from + egui::vec2(40.0, -20.0), 6);
    h.idle();
    let curve = emitter(&h, id).size_over_lifetime;
    assert_eq!(curve.keys.len(), 2);
    assert!(curve.keys[1].t > 0.55, "time moved: {:?}", curve.keys);
    assert!(curve.keys[1].value > 0.45, "value moved: {:?}", curve.keys);
    assert_eq!(curve.keys[0].t, 0.0, "the other key stays");
}

/// Round 5 (dmitri/82): keys at both ends, the tester grabbed the middle of the line.
#[test]
fn dragging_the_curve_line_between_keys_bends_it() {
    let (mut h, id) = emitter_harness(ParticleCurve::from_keys(&[(0.0, 0.4), (1.0, 2.2)]));
    let header = open_section(&mut h, "Size over Life");
    let keys = graph_keys(&h, header);
    assert_eq!(keys.len(), 2, "two keys drawn: {keys:?}");
    let mid = keys[0] + (keys[1] - keys[0]) * 0.5;
    let before = emitter(&h, id).size_over_lifetime.evaluate(0.5);
    h.drag(mid, mid + egui::vec2(0.0, -20.0), 6);
    h.idle();
    let curve = emitter(&h, id).size_over_lifetime;
    assert_eq!(
        curve.keys.len(),
        3,
        "a key was added on the line: {:?}",
        curve.keys
    );
    assert!((curve.keys[1].t - 0.5).abs() < 0.05, "{:?}", curve.keys);
    assert!(
        curve.evaluate(0.5) > before + 0.3,
        "the curve rose under the pointer: {:?}",
        curve.keys
    );
}

/// Round 5: the key at age 1 sat under the inspector's scroll bar, which took the drag.
#[test]
fn the_last_key_can_be_dragged() {
    let (mut h, id) = emitter_harness(ParticleCurve::from_keys(&[(0.0, 0.4), (1.0, 0.4)]));
    let header = open_section(&mut h, "Size over Life");
    let keys = graph_keys(&h, header);
    assert_eq!(keys.len(), 2, "two keys drawn: {keys:?}");
    h.drag(keys[1], keys[1] + egui::vec2(-30.0, -20.0), 6);
    h.idle();
    assert_eq!(
        h.find("Size over Life"),
        Some(header),
        "the inspector did not scroll"
    );
    let curve = emitter(&h, id).size_over_lifetime;
    assert!(curve.keys[1].t < 0.98, "time moved: {:?}", curve.keys);
    assert!(curve.keys[1].value > 0.45, "value moved: {:?}", curve.keys);
}

#[test]
fn double_clicks_add_and_remove_keys() {
    let (mut h, id) = emitter_harness(ParticleCurve::from_keys(&[(0.0, 0.2), (1.0, 0.2)]));
    let header = open_section(&mut h, "Size over Life");
    let keys = graph_keys(&h, header);
    // Empty space well above the line, a quarter of the way along.
    let spot = egui::pos2(keys[0].x + (keys[1].x - keys[0].x) * 0.25, keys[0].y - 30.0);
    double_click(&mut h, spot);
    let curve = emitter(&h, id).size_over_lifetime;
    assert_eq!(curve.keys.len(), 3, "{:?}", curve.keys);
    assert!((curve.keys[1].t - 0.25).abs() < 0.05, "{:?}", curve.keys);
    assert!(curve.keys[1].value > 0.3, "{:?}", curve.keys);
    let keys = graph_keys(&h, header);
    assert_eq!(keys.len(), 3);
    double_click(&mut h, keys[1]);
    assert_eq!(emitter(&h, id).size_over_lifetime.keys.len(), 2);
}

#[test]
fn selected_keys_are_deleted_with_the_keyboard_and_the_menu() {
    let (mut h, id) = emitter_harness(ParticleCurve::from_keys(&[
        (0.0, 0.2),
        (0.5, 0.8),
        (1.0, 0.2),
    ]));
    let header = open_section(&mut h, "Size over Life");
    let keys = graph_keys(&h, header);
    h.click(keys[1]);
    h.idle();
    assert!(h.find("Key 2/3").is_some(), "the clicked key is selected");
    h.key(Key::Delete, Modifiers::NONE);
    h.idle();
    let curve = emitter(&h, id).size_over_lifetime;
    assert_eq!(curve.keys.len(), 2, "{:?}", curve.keys);
    assert!(
        h.core.selection.primary().is_some(),
        "Delete did not delete the entity"
    );

    let keys = graph_keys(&h, header);
    h.click_with(keys[1], PointerButton::Secondary);
    settle(&mut h);
    let item = h.find_containing("Delete key").expect("context menu");
    h.click(item.center());
    h.idle();
    assert_eq!(emitter(&h, id).size_over_lifetime.keys.len(), 1);
}

#[test]
fn presets_and_interpolation_apply_from_the_toolbar() {
    let (mut h, id) = emitter_harness(ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 1.0)]));
    open_section(&mut h, "Size over Life");
    let presets = h.find_containing("Presets").expect("presets button");
    h.click(presets.center());
    settle(&mut h);
    let pulse = h.find("Pulse (in and out)").expect("preset listed");
    h.click(pulse.center());
    h.idle();
    let curve = emitter(&h, id).size_over_lifetime;
    assert_eq!(curve, super::curve_graph::CurvePreset::Pulse.curve());

    let combo = h.find("Smooth").expect("interpolation shown");
    h.click(combo.center());
    settle(&mut h);
    let linear = h
        .texts_containing("Linear")
        .first()
        .and_then(|t| h.find(t))
        .expect("interpolation listed");
    h.click(linear.center());
    h.idle();
    let curve = emitter(&h, id).size_over_lifetime;
    assert_eq!(curve.interpolation, CurveInterpolation::Linear);
}

#[test]
fn gradient_markers_drag_sideways() {
    let gradient = ParticleGradient::from_keys(&[
        (0.0, Vec4::ONE),
        (0.5, Vec4::new(1.0, 0.0, 0.0, 1.0)),
        (1.0, Vec4::ZERO),
    ]);
    let (mut h, id) = emitter_harness_with(ParticleEmitter {
        color_over_lifetime: gradient,
        ..ParticleEmitter::default()
    });
    let header = open_section(&mut h, "Color over Life");
    let mut markers = h.triangles_in(under(&h, header, 50.0));
    markers.sort_by(|a, b| a.x.total_cmp(&b.x));
    assert_eq!(markers.len(), 3, "{markers:?}");
    let grab = markers[1] + egui::vec2(0.0, 6.0);
    h.drag(grab, grab + egui::vec2(-60.0, 0.0), 6);
    h.idle();
    let g = emitter(&h, id).color_over_lifetime;
    assert!(g.keys[1].t < 0.4, "moved earlier: {:?}", g.keys);
    assert_eq!(
        g.keys[1].color,
        Vec4::new(1.0, 0.0, 0.0, 1.0),
        "with its colour"
    );
    // The last marker is grabbable too (not under the scroll bar).
    let last = markers[2] + egui::vec2(0.0, 6.0);
    h.drag(last, last + egui::vec2(-20.0, 0.0), 4);
    h.idle();
    assert_eq!(h.find("Color over Life"), Some(header));
    let g = emitter(&h, id).color_over_lifetime;
    assert!(g.keys[2].t < 0.99, "{:?}", g.keys);
}

// ------------------------------------------------------------------ undo, focus, typing

/// Ctrl (Cmd on macOS): the harness reports both, like egui-winit.
fn ctrl() -> Modifiers {
    Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    }
}

#[test]
fn ctrl_z_undoes_a_drag_after_the_key_was_clicked() {
    // Regression: clicking a key gave the graph egui focus. With a widget focused the
    // inspector never closed its undo step and Ctrl+Z was treated as text editing, so the
    // drag after the click could not be undone.
    let start = ParticleCurve::from_keys(&[(0.0, 0.4), (0.5, 0.4)]);
    let (mut h, id) = emitter_harness(start.clone());
    let header = open_section(&mut h, "Size over Life");
    let keys = graph_keys(&h, header);
    let before = h.core.history.undo_len();
    h.click(keys[1]);
    settle(&mut h);
    assert!(h.find("Key 2/2").is_some(), "the clicked key is selected");
    assert_eq!(h.ctx.memory(|m| m.focused()), None, "no egui focus taken");
    h.drag(keys[1], keys[1] + egui::vec2(40.0, -20.0), 12);
    settle(&mut h);
    assert_ne!(emitter(&h, id).size_over_lifetime, start);
    assert!(!h.core.is_editing(), "the drag's undo step is closed");
    assert_eq!(h.core.history.undo_len(), before + 1, "one step per drag");
    h.key(Key::Z, ctrl());
    settle(&mut h);
    assert_eq!(emitter(&h, id).size_over_lifetime, start, "Ctrl+Z restores");
    // Delete still removes the selected key: the graph owns the keyboard after a press.
    let keys = graph_keys(&h, header);
    h.click(keys[1]);
    h.idle();
    h.key(Key::Delete, Modifiers::NONE);
    h.idle();
    assert_eq!(emitter(&h, id).size_over_lifetime.keys.len(), 1);
    assert!(h.core.selection.primary().is_some(), "not the entity");
}

#[test]
fn separate_gestures_are_separate_undo_steps() {
    let start = ParticleCurve::from_keys(&[(0.0, 0.2), (1.0, 0.2)]);
    let (mut h, id) = emitter_harness(start.clone());
    let header = open_section(&mut h, "Size over Life");
    let keys = graph_keys(&h, header);
    let before = h.core.history.undo_len();
    // Double-click empty space adds a key...
    let spot = egui::pos2(keys[0].x + (keys[1].x - keys[0].x) * 0.25, keys[0].y - 30.0);
    double_click(&mut h, spot);
    assert_eq!(emitter(&h, id).size_over_lifetime.keys.len(), 3);
    // ...then dragging another key is a second step.
    let keys = graph_keys(&h, header);
    h.drag(keys[2], keys[2] + egui::vec2(-20.0, -20.0), 8);
    settle(&mut h);
    assert_eq!(
        h.core.history.undo_len(),
        before + 2,
        "add + drag = two steps"
    );
    h.key(Key::Z, ctrl());
    settle(&mut h);
    assert_eq!(
        emitter(&h, id).size_over_lifetime.keys.len(),
        3,
        "drag undone"
    );
    h.key(Key::Z, ctrl());
    settle(&mut h);
    assert_eq!(emitter(&h, id).size_over_lifetime, start, "add undone");
}

#[test]
fn gradient_clicks_take_no_focus_and_undo_works() {
    let gradient = ParticleGradient::from_keys(&[(0.0, Vec4::ONE), (1.0, Vec4::ZERO)]);
    let (mut h, id) = emitter_harness_with(ParticleEmitter {
        color_over_lifetime: gradient.clone(),
        ..ParticleEmitter::default()
    });
    let header = open_section(&mut h, "Color over Life");
    let mut markers = h.triangles_in(under(&h, header, 50.0));
    markers.sort_by(|a, b| a.x.total_cmp(&b.x));
    let grab = markers[1] + egui::vec2(0.0, 6.0);
    h.click(grab);
    settle(&mut h);
    assert_eq!(h.ctx.memory(|m| m.focused()), None);
    h.drag(grab, grab + egui::vec2(-60.0, 0.0), 6);
    settle(&mut h);
    assert_ne!(emitter(&h, id).color_over_lifetime, gradient);
    h.key(Key::Z, ctrl());
    settle(&mut h);
    assert_eq!(emitter(&h, id).color_over_lifetime, gradient);
}

#[test]
fn typed_key_values_must_be_finite() {
    let (mut h, id) = emitter_harness(ParticleCurve::from_keys(&[(0.0, 0.4), (1.0, 0.4)]));
    let header = open_section(&mut h, "Size over Life");
    let keys = graph_keys(&h, header);
    h.click(keys[1]);
    settle(&mut h);
    let row = h.find("Key 2/2").expect("key row");
    let value = h
        .texts_containing("0.4")
        .into_iter()
        .filter_map(|t| h.find(&t))
        .filter(|r| (r.center().y - row.center().y).abs() < 4.0 && r.left() > row.right())
        .max_by(|a, b| a.left().total_cmp(&b.left()))
        .expect("value field");
    for garbage in ["NaN", "inf", "-inf"] {
        h.click(value.center());
        settle(&mut h);
        h.key(Key::A, ctrl());
        h.type_text(garbage);
        h.key(Key::Enter, Modifiers::NONE);
        settle(&mut h);
        let c = emitter(&h, id).size_over_lifetime;
        assert_eq!(c.keys[1].value, 0.4, "{garbage} refused: {:?}", c.keys);
    }
    h.click(value.center());
    settle(&mut h);
    h.key(Key::A, ctrl());
    h.type_text("2.5");
    h.key(Key::Enter, Modifiers::NONE);
    settle(&mut h);
    assert_eq!(emitter(&h, id).size_over_lifetime.keys[1].value, 2.5);
}

#[test]
fn one_drag_upwards_reaches_values_far_above_the_scale() {
    // Regression: the scale froze during a drag, so going from 1 to 10 took nine drags.
    let (mut h, id) = emitter_harness(ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 1.0)]));
    let header = open_section(&mut h, "Size over Life");
    let keys = graph_keys(&h, header);
    let k = keys[1];
    h.drag(k, k + egui::vec2(0.0, -400.0), 12);
    settle(&mut h);
    let value = emitter(&h, id).size_over_lifetime.keys[1].value;
    assert!(value >= 10.0, "one long drag reaches 10, got {value}");
    // The scale grew to show it: the key is drawn inside the graph, below its top.
    let keys = graph_keys(&h, header);
    assert_eq!(keys.len(), 2);
    assert!(keys[1].y > header.bottom() + 8.0, "{keys:?}");
}

/// Scrolls the inspector until a text containing `needle` is on screen with room under
/// it (or the inspector ends). Returns its rectangle.
fn scroll_to(h: &mut Harness, needle: &str) -> Rect {
    let panel = h.panel(&Tab::Inspector);
    let mut last = None;
    for _ in 0..40 {
        if let Some(r) = h
            .texts_containing(needle)
            .first()
            .and_then(|t| h.find_in(t, panel))
        {
            // Room under it, or the end of the list.
            if r.bottom() < panel.bottom() - 220.0 || last == Some(r) {
                return r;
            }
            last = Some(r);
        }
        h.hover(panel.center());
        h.frame(vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -120.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }]);
        settle(h);
    }
    panic!("{needle} not found: {:?}", h.texts_containing(needle));
}

/// The icon button `icon` on the header row of the module card whose title is at
/// `header`.
fn card_button(h: &Harness, header: Rect, icon: &str) -> Option<Rect> {
    h.texts()
        .iter()
        .filter(|(t, r)| t == icon && (r.center().y - header.center().y).abs() < 8.0)
        .map(|(_, r)| *r)
        .next()
}

fn stack_ids(e: &ParticleEmitter) -> Vec<&'static str> {
    e.module_stack()
        .iter()
        .map(|s| s.module.info().id)
        .collect()
}

/// Modules are added by searching (the card opens on its settings), their curves take
/// presets from the toolbar, and the card's bin removes them again. Cards start closed,
/// so a beginner's stack is a short list.
#[test]
fn modules_are_added_by_search_and_removed_from_their_card() {
    let (mut h, id) = emitter_harness_with(ParticleEmitter::default());
    assert!(
        h.texts_containing("Rate over time").is_empty(),
        "cards start closed"
    );
    open_section(&mut h, "Spawn Rate");
    assert!(!h.texts_containing("Rate over time  (off)").is_empty());
    assert!(h.find("Speed over Life").is_none(), "not in a new stack");

    let add = scroll_to(&mut h, "Add module");
    h.click(add.center());
    settle(&mut h);
    h.type_text("speed over");
    settle(&mut h);
    assert!(h.find("Speed over Life").is_some(), "found by its name");
    assert!(h.find("Spin over Life").is_none(), "filtered out");
    h.key(Key::Enter, Modifiers::NONE);
    settle(&mut h);
    let e = emitter(&h, id);
    assert!(
        stack_ids(&e).contains(&"speed_over_life"),
        "{:?}",
        stack_ids(&e)
    );
    assert!(
        !e.speed_over_lifetime.keys.is_empty(),
        "added with a working curve"
    );

    let header = scroll_to(&mut h, "Speed over Life");
    let presets = h
        .find_containing("Presets")
        .filter(|r| under(&h, header, 160.0).contains(r.center()))
        .expect("the new card is open on its curve");
    h.click(presets.center());
    settle(&mut h);
    let shrink = h.find("Shrink").expect("preset listed");
    h.click(shrink.center());
    h.idle();
    let e = emitter(&h, id);
    assert_eq!(
        e.speed_over_lifetime,
        super::curve_graph::CurvePreset::Shrink.curve()
    );
    assert!(
        e.alpha_over_lifetime.keys.is_empty(),
        "only that curve changed"
    );
    settle(&mut h);
    let header = h.find("Speed over Life").expect("card shown");
    let bin = card_button(&h, header, super::icons::TRASH).expect("remove button");
    h.click(bin.center());
    settle(&mut h);
    let e = emitter(&h, id);
    assert!(e.speed_over_lifetime.keys.is_empty());
    assert!(!stack_ids(&e).contains(&"speed_over_life"));
    assert!(h.find("Speed over Life").is_none());
}

/// A card's switch turns its module off (kept, greyed, not run) and the arrows reorder
/// modules within their stage; each is one undo step.
#[test]
fn cards_switch_modules_off_and_reorder_them() {
    let (mut h, id) = emitter_harness_with(ParticleEmitter {
        gravity: Vec3::new(0.0, -9.81, 0.0),
        drag: 1.0,
        ..ParticleEmitter::default()
    });
    let header = scroll_to(&mut h, "Drag");
    let before = h.core.history.undo_len();
    let up = card_button(&h, header, super::icons::ARROW_UP).expect("move up");
    h.click(up.center());
    settle(&mut h);
    let ids = stack_ids(&emitter(&h, id));
    let drag = ids.iter().position(|k| *k == "drag").unwrap();
    assert_eq!(ids[drag + 1], "gravity", "drag now runs first: {ids:?}");
    assert_eq!(h.core.history.undo_len(), before + 1);

    let header = h.find("Gravity").expect("gravity card");
    // The switch is the checkbox left of the title.
    let switch = egui::pos2(header.left() - 14.0, header.center().y);
    h.click(switch);
    settle(&mut h);
    let e = emitter(&h, id);
    let slot = e
        .module_stack()
        .into_iter()
        .find(|s| s.module.info().id == "gravity")
        .unwrap();
    assert!(!slot.enabled, "switched off");
    assert_eq!(e.gravity.y, -9.81, "settings kept");
    assert!(!e.module_enabled(&ember_runtime::core::particle_modules::ParticleModule::Gravity));
    h.key(Key::Z, ctrl());
    settle(&mut h);
    h.key(Key::Z, ctrl());
    settle(&mut h);
    assert!(emitter(&h, id).modules.is_empty(), "both undone");
}

/// The Turbulence card shows its settings, and the Sprite Renderer's Built-in combo puts
/// a generated texture (with its flipbook layout) on the emitter.
#[test]
fn turbulence_and_builtin_textures_are_edited_in_the_card() {
    let (mut h, id) = emitter_harness_with(ParticleEmitter {
        noise: ember_runtime::core::ParticleNoise {
            strength: 1.0,
            ..Default::default()
        },
        ..ParticleEmitter::default()
    });
    open_section(&mut h, "Turbulence");
    for label in ["Strength", "Frequency", "Evolution", "Detail"] {
        assert!(
            h.find(label).is_some(),
            "{label} shown: {:?}",
            h.texts_containing(&label[..4])
        );
    }
    let (mut h2, _) = emitter_harness_with(ParticleEmitter::default());
    assert!(
        h2.find("Turbulence").is_none(),
        "not in the stack while unused"
    );
    h2.idle();

    open_section(&mut h, "Sprite Renderer");
    let combo = h
        .find_containing("None (a file")
        .expect("built-in combo shows None");
    h.click(combo.center());
    settle(&mut h);
    let flame = h.find("Flame (flipbook)").expect("flame listed");
    h.click(flame.center());
    h.idle();
    let e = emitter(&h, id);
    assert_eq!(e.texture.as_deref(), Some("builtin:flame"));
    assert_eq!(e.flipbook.grid(), (4, 4));
    assert!(e.flipbook.fps > 0.0);
}
