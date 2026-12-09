//! Unit tests of input actions: evaluation edges, re-presses, re-baselining,
//! contexts, interactions, overrides and parsing.

use super::*;

const DT: f64 = 1.0 / 60.0;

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
fn four_way_vectors_follow_godots_get_vector() {
    let near = |a: Vec2, b: Vec2| (a - b).length() < 1e-5;
    // Digital: one key, opposite keys cancelling, a unit diagonal.
    assert_eq!(four_way_vector(0.0, 1.0, 0.0, 0.0, 0.0), Vec2::X);
    assert_eq!(four_way_vector(1.0, 1.0, 0.0, 1.0, 0.0), Vec2::Y);
    let diagonal = four_way_vector(1.0, 0.0, 0.0, 1.0, 0.0);
    assert!(
        near(diagonal, Vec2::new(-1.0, 1.0).normalize()),
        "{diagonal}"
    );
    // Analog strengths keep their deflection below length 1.
    assert!(near(
        four_way_vector(0.0, 0.3, 0.4, 0.0, 0.0),
        Vec2::new(0.3, -0.4)
    ));
    // A circular deadzone: inside it nothing, outside rescaled from 0.
    assert_eq!(four_way_vector(0.0, 0.1, 0.0, 0.1, 0.2), Vec2::ZERO);
    let v = four_way_vector(0.0, 0.6, 0.0, 0.0, 0.2);
    assert!(near(v, Vec2::new(0.5, 0.0)), "{v}");
    // Strengths outside 0..1 (axis actions, bad values) are clamped.
    assert_eq!(four_way_vector(-1.0, 2.0, f32::NAN, 0.0, 0.0), Vec2::X);
    assert_eq!(four_way_vector(0.0, 0.0, 0.0, 0.0, 0.0), Vec2::ZERO);
}

#[test]
fn keyboard_and_gamepad_union() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    let pad = input.connect_gamepad("pad").unwrap();
    a.update(&input, DT);
    assert!(!a.sample("jump", false).unwrap().down);

    input.press_key(Key::Space);
    a.update(&input, DT);
    let s = a.sample("jump", false).unwrap();
    assert!(s.down && s.pressed && s.value == 1.0);
    input.end_frame();

    // The pad joins while the key is held: still down, no second press.
    input
        .press_gamepad_button(pad, GamepadButton::South)
        .unwrap();
    a.update(&input, DT);
    let s = a.sample("jump", false).unwrap();
    assert!(s.down && !s.pressed);
    input.end_frame();

    // Releasing one of two keeps the action down.
    input.release_key(Key::Space);
    a.update(&input, DT);
    let s = a.sample("jump", false).unwrap();
    assert!(s.down && !s.released);
    input.end_frame();

    input
        .release_gamepad_button(pad, GamepadButton::South)
        .unwrap();
    a.update(&input, DT);
    let s = a.sample("jump", false).unwrap();
    assert!(!s.down && s.released);

    // Axis actions: the strongest binding wins, sign kept.
    input
        .set_gamepad_axis(pad, GamepadAxis::LeftX, -0.6)
        .unwrap();
    input.press_key(Key::D);
    a.update(&input, DT);
    assert_eq!(a.sample("steer", false).unwrap().value, 1.0);
    input.release_key(Key::D);
    a.update(&input, DT);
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
    a.update(&input, DT);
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
    a.update(&input, DT);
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
        a.update(input, DT);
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
    a.update(&input, DT);
    assert!(a.sample("jump", false).unwrap().pressed);
    input.end_frame();
    // Frame N+1 runs two fixed steps: only the first sees the press.
    a.update(&input, DT);
    assert!(!a.sample("jump", false).unwrap().pressed);
    let mut fixed_presses = 0;
    for _ in 0..2 {
        input.set_fixed_context(true);
        a.update(&input, DT);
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
    a.update(&input, DT);
    input.end_fixed_step();
    input.press_key(Key::Space);
    input.release_key(Key::Space);
    a.update(&input, DT);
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
    a.update(&input, DT);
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
    let err =
        ActionMap::from_ron("(\n  actions: {\n    \"jump\": (bindings: [Key(Spase)]),\n  },\n)")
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
        ActionMap::from_ron("(actions: {\"a\": (bindings: [Axis(axis: LeftX, deadzone: 2.0)])})")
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
        "chord:Control+S",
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
        "chord:Control",
        "chord:Shift+Shift",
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
    a.update(&input, DT);
    assert!(!a.sample("jump", false).unwrap().down, "old key unbound");
    input.press_key(Key::J);
    a.update(&input, DT);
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

/// One frame: evaluates the frame layer, then ends the frame.
fn frame(a: &mut ActionSet, input: &mut InputState, name: &str) -> ActionSample {
    a.update(input, DT);
    let s = a.sample(name, false).unwrap();
    input.end_frame();
    s
}

#[test]
fn re_press_of_a_held_key_within_one_frame_is_a_press() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    input.press_key(Key::Space);
    assert!(frame(&mut a, &mut input, "jump").pressed);
    assert!(!frame(&mut a, &mut input, "jump").pressed, "held");
    // A slow frame: the key goes up and down again before the next
    // evaluation. Raw input sees the press; the action must too.
    input.release_key(Key::Space);
    input.press_key(Key::Space);
    assert!(input.key_pressed(Key::Space));
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && s.pressed && s.released, "{s:?}");
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && !s.pressed && !s.released, "{s:?}");

    // The fixed layer detects it too.
    input.set_fixed_context(true);
    a.update(&input, DT);
    input.end_fixed_step();
    input.release_key(Key::Space);
    input.press_key(Key::Space);
    a.update(&input, DT);
    let s = a.sample("jump", true).unwrap();
    assert!(s.pressed && s.released && s.down, "{s:?}");
    input.end_fixed_step();
    input.set_fixed_context(false);

    // Released, pressed and released again: a full extra tap.
    input.release_key(Key::Space);
    input.press_key(Key::Space);
    input.release_key(Key::Space);
    let s = frame(&mut a, &mut input, "jump");
    assert!(!s.down && s.pressed && s.released, "{s:?}");
}

#[test]
fn re_press_while_another_binding_holds_the_action_is_not_a_press() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    let pad = input.connect_gamepad("pad").unwrap();
    input.press_key(Key::Space);
    input
        .press_gamepad_button(pad, GamepadButton::South)
        .unwrap();
    assert!(frame(&mut a, &mut input, "jump").pressed);
    // Space bounces while the pad button keeps the action down.
    input.release_key(Key::Space);
    input.press_key(Key::Space);
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && !s.pressed && !s.released, "{s:?}");
    // A second pad pressing the same button is one press for the union.
    let pad2 = input.connect_gamepad("pad2").unwrap();
    input
        .press_gamepad_button(pad2, GamepadButton::South)
        .unwrap();
    assert!(!frame(&mut a, &mut input, "jump").pressed);
    // The key of a composite bouncing on its own re-presses a Vector.
    input.press_key(Key::W);
    assert!(frame(&mut a, &mut input, "move").pressed);
    input.release_key(Key::W);
    input.press_key(Key::W);
    assert!(frame(&mut a, &mut input, "move").pressed);
}

#[test]
fn binding_the_held_key_does_not_fire_a_press() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    frame(&mut a, &mut input, "jump");
    // A rebinding screen: J goes down, the screen reads it and binds it.
    input.press_key(Key::J);
    a.update(&input, DT);
    let chosen = pressed_binding(&input).unwrap();
    a.clear_bindings("jump").unwrap();
    a.add_binding("jump", chosen).unwrap();
    input.end_frame();
    // J is still held on the next frame and fixed step: down, no press.
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && !s.pressed, "{s:?}");
    input.set_fixed_context(true);
    a.update(&input, DT);
    let s = a.sample("jump", true).unwrap();
    assert!(s.down && !s.pressed, "fixed layer: {s:?}");
    input.end_fixed_step();
    input.set_fixed_context(false);
    // Releasing reports a release; the next press is a press.
    input.release_key(Key::J);
    assert!(frame(&mut a, &mut input, "jump").released);
    input.press_key(Key::J);
    assert!(frame(&mut a, &mut input, "jump").pressed);
    // Resetting while held re-baselines too.
    input.press_key(Key::Space);
    a.update(&input, DT);
    input.end_frame();
    a.reset_bindings();
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && !s.pressed, "{s:?}");
    // But a key first pressed after a change is an ordinary press, in both
    // layers.
    input.release_key(Key::Space);
    input.release_key(Key::J);
    frame(&mut a, &mut input, "jump");
    a.clear_bindings("jump").unwrap();
    a.add_binding("jump", Binding::Key(Key::K)).unwrap();
    input.press_key(Key::K);
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && s.pressed, "{s:?}");
    input.release_key(Key::K);
    frame(&mut a, &mut input, "jump");
    input.set_fixed_context(true);
    a.update(&input, DT);
    input.end_fixed_step();
    a.reset_bindings();
    input.press_key(Key::Space);
    a.update(&input, DT);
    let s = a.sample("jump", true).unwrap();
    assert!(s.down && s.pressed, "fixed layer: {s:?}");
    input.end_fixed_step();
    input.set_fixed_context(false);
}

#[test]
fn context_changes_only_suppress_controls_held_before_them() {
    let mut a = set(CONTEXTS);
    let mut input = InputState::new();
    frame(&mut a, &mut input, "jump");
    // Opening the menu, then pressing Space (which the menu does not use):
    // `jump` fires.
    a.set_context_enabled("menu", true).unwrap();
    input.press_key(Key::Space);
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && s.pressed, "{s:?}");
    // The same on the fixed layer.
    input.release_key(Key::Space);
    frame(&mut a, &mut input, "jump");
    input.set_fixed_context(true);
    a.update(&input, DT);
    input.end_fixed_step();
    a.set_context_enabled("menu", false).unwrap();
    input.press_key(Key::Space);
    a.update(&input, DT);
    let s = a.sample("jump", true).unwrap();
    assert!(s.down && s.pressed, "fixed layer: {s:?}");
    input.end_fixed_step();
    input.set_fixed_context(false);
    frame(&mut a, &mut input, "peek");
    // Actions whose inputs the change does not touch keep their edges: a
    // bounce of Space while the menu (Escape, Enter) opens re-presses `peek`.
    a.set_context_enabled("menu", true).unwrap();
    input.release_key(Key::Space);
    input.press_key(Key::Space);
    let s = frame(&mut a, &mut input, "peek");
    assert!(s.down && s.pressed && s.released, "{s:?}");
    // An action of the context that is enabled while its key is held does
    // not fire; one pressed afterwards does.
    a.set_context_enabled("menu", false).unwrap();
    input.press_key(Key::Escape);
    frame(&mut a, &mut input, "pause");
    a.set_context_enabled("menu", true).unwrap();
    input.press_key(Key::Enter);
    a.update(&input, DT);
    assert!(!a.sample("back", false).unwrap().pressed);
    assert!(a.sample("confirm", false).unwrap().pressed);
    input.end_frame();
}

#[test]
fn a_bounce_after_a_rebaseline_is_a_new_press() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    input.press_key(Key::Space);
    assert!(frame(&mut a, &mut input, "jump").pressed);
    // A rebinding while Space is held, then Space bounces before the next
    // evaluation: the player released and pressed it again after the
    // change, so that is a release and a new press.
    a.add_binding("jump", Binding::Key(Key::K)).unwrap();
    input.release_key(Key::Space);
    input.press_key(Key::Space);
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && s.pressed && s.released, "{s:?}");
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && !s.pressed && !s.released, "{s:?}");
    // Held through a change without a bounce: no edge.
    a.add_binding("jump", Binding::Key(Key::L)).unwrap();
    let s = frame(&mut a, &mut input, "jump");
    assert!(s.down && !s.pressed && !s.released, "{s:?}");
}

#[test]
fn a_press_before_a_change_is_not_a_press_in_a_later_fixed_step() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    // K goes down in a frame that runs no fixed step; the frame layer
    // evaluates, then the game binds K. The fixed layer still holds the
    // press edge from before the change, which must not fire.
    input.press_key(Key::K);
    a.update(&input, DT);
    input.end_frame();
    a.add_binding("jump", Binding::Key(Key::K)).unwrap();
    input.set_fixed_context(true);
    a.update(&input, DT);
    let s = a.sample("jump", true).unwrap();
    assert!(s.down && !s.pressed, "{s:?}");
    input.end_fixed_step();
    // A real bounce later in the fixed layer is a press.
    input.release_key(Key::K);
    input.press_key(Key::K);
    a.update(&input, DT);
    assert!(a.sample("jump", true).unwrap().pressed);
}

#[test]
fn releases_caused_by_changes_are_no_taps() {
    let mut a = set(r#"(
        contexts: {"menu": (priority: 10, enabled: false)},
        actions: {
            "dash": (bindings: [Key(Q)], interaction: Tap(max_time: 0.5)),
            "close": (context: "menu", bindings: [Key(Q)]),
        },
    )"#);
    let mut input = InputState::new();
    input.press_key(Key::Q);
    assert!(frame(&mut a, &mut input, "dash").pressed);
    // The menu takes Q: `dash` is released, but that is not a tap.
    a.set_context_enabled("menu", true).unwrap();
    let s = frame(&mut a, &mut input, "dash");
    assert!(s.released && !s.triggered, "{s:?}");
    // Unbinding the held key is no tap either.
    a.set_context_enabled("menu", false).unwrap();
    input.release_key(Key::Q);
    frame(&mut a, &mut input, "dash");
    input.press_key(Key::Q);
    frame(&mut a, &mut input, "dash");
    a.clear_bindings("dash").unwrap();
    let s = frame(&mut a, &mut input, "dash");
    assert!(s.released && !s.triggered, "{s:?}");
    // A genuine release in the evaluation after a change is still a tap.
    a.reset_bindings();
    input.release_key(Key::Q);
    frame(&mut a, &mut input, "dash");
    input.press_key(Key::Q);
    frame(&mut a, &mut input, "dash");
    a.add_binding("dash", Binding::Key(Key::E)).unwrap();
    input.release_key(Key::Q);
    let s = frame(&mut a, &mut input, "dash");
    assert!(s.released && s.triggered, "{s:?}");
    // So is a tap within one frame right after a change.
    a.reset_bindings();
    input.press_key(Key::Q);
    input.release_key(Key::Q);
    let s = frame(&mut a, &mut input, "dash");
    assert!(s.pressed && s.released && s.triggered, "{s:?}");
}

#[test]
fn tap_time_counts_from_the_press_evaluation() {
    // One frame (1/60 s) between press and release is longer than 0.01 s.
    let mut a =
        set(r#"(actions: {"dash": (bindings: [Key(Q)], interaction: Tap(max_time: 0.01))})"#);
    let mut input = InputState::new();
    input.press_key(Key::Q);
    frame(&mut a, &mut input, "dash");
    input.release_key(Key::Q);
    let s = frame(&mut a, &mut input, "dash");
    assert!(s.released && !s.triggered, "{s:?}");
    // Within one evaluation it is a tap.
    input.press_key(Key::Q);
    input.release_key(Key::Q);
    assert!(frame(&mut a, &mut input, "dash").triggered);
}

#[test]
fn settle_tracks_state_without_edges() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    input.set_fixed_context(true);
    a.update(&input, DT);
    input.end_fixed_step();
    // Time is stopped: the key goes down; the fixed layer only settles.
    input.press_key(Key::Space);
    input.end_fixed_step();
    a.settle(&input);
    let s = a.sample("jump", true).unwrap();
    assert!(s.down && !s.pressed, "{s:?}");
    // Time resumes with the key still held: no press.
    a.update(&input, DT);
    assert!(!a.sample("jump", true).unwrap().pressed);
    input.release_key(Key::Space);
    a.settle(&input);
    let s = a.sample("jump", true).unwrap();
    assert!(!s.down && !s.released, "{s:?}");
}

#[test]
fn duplicate_names_are_located_errors() {
    let err = ActionMap::from_ron(
        "(\n  actions: {\n    \"jump\": (bindings: [Key(Space)]),\n    \"jump\": (bindings: [Key(J)]),\n  },\n)",
    )
    .unwrap_err();
    match &err {
        ActionsError::Parse { line, message, .. } => {
            assert_eq!(*line, 4, "{err}");
            assert!(
                message.contains("jump") && message.contains("twice"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
    let err = ActionMap::from_ron("(contexts: {\"ui\": (), \"ui\": ()}, actions: {})").unwrap_err();
    assert!(matches!(err, ActionsError::Parse { .. }), "{err}");
}

#[test]
fn conflicts_see_inside_composites() {
    let a = set(SAMPLE);
    let w = Binding::parse("key:W").unwrap();
    assert_eq!(
        a.conflicts(&w),
        vec![("move".to_string(), Binding::parse("keys:W,S,A,D").unwrap())]
    );
    let names = |b: &str| -> Vec<String> {
        a.conflicts(&Binding::parse(b).unwrap())
            .into_iter()
            .map(|(n, _)| n)
            .collect()
    };
    assert_eq!(names("key:A"), vec!["move", "steer"]);
    assert_eq!(names("axis:LeftX+"), vec!["menu", "move", "steer"]);
    assert_eq!(names("button:DPadUp"), vec!["menu"]);
    assert_eq!(names("chord:Control+Space"), vec!["jump"]);
    assert!(names("key:Q").is_empty());
    assert!(
        !Binding::parse("axis:LeftX+")
            .unwrap()
            .conflicts_with(&Binding::parse("axis:LeftX-").unwrap())
    );
}

#[test]
fn chords_need_the_modifier_first() {
    let mut a = set(r#"(actions: {"save": (bindings: [Chord(modifier: Control, key: S)])})"#);
    let mut input = InputState::new();
    input.press_key(Key::S);
    assert!(!frame(&mut a, &mut input, "save").down, "S alone");
    // Control pressed while S is held: wrong order, nothing fires.
    input.press_key(Key::Control);
    let s = frame(&mut a, &mut input, "save");
    assert!(!s.down && !s.pressed, "S then Control: {s:?}");
    assert!(!frame(&mut a, &mut input, "save").down);
    // Pressing S again while Control is held fires, and stays down.
    input.release_key(Key::S);
    assert!(!frame(&mut a, &mut input, "save").down, "Control alone");
    input.press_key(Key::S);
    let s = frame(&mut a, &mut input, "save");
    assert!(s.down && s.pressed);
    let s = frame(&mut a, &mut input, "save");
    assert!(s.down && !s.pressed, "latched: {s:?}");
    input.release_key(Key::Control);
    assert!(frame(&mut a, &mut input, "save").released);
    // Both held again (Control back while S is still down): no press.
    input.press_key(Key::Control);
    assert!(!frame(&mut a, &mut input, "save").down);
    // A bounce of S within one frame while Control is down counts.
    input.release_key(Key::S);
    input.press_key(Key::S);
    assert!(frame(&mut a, &mut input, "save").pressed);
    assert!(Binding::parse("chord:A+A").is_err());
    assert!(Binding::parse("chord:A").is_err());
}

#[test]
fn interactions_hold_tap_double_tap() {
    let mut a = set(r#"(actions: {
            "charge": (bindings: [Key(E)], interaction: Hold(time: 0.1)),
            "dash": (bindings: [Key(Q)], interaction: Tap(max_time: 0.05)),
            "roll": (bindings: [Key(R)], interaction: DoubleTap(max_gap: 0.1)),
        })"#);
    let mut input = InputState::new();
    // Hold: fires once, after 0.1 s of holding.
    input.press_key(Key::E);
    let mut fired_at = Vec::new();
    for i in 0..20 {
        let s = frame(&mut a, &mut input, "charge");
        if s.triggered {
            fired_at.push(i);
        }
        assert!(s.down);
    }
    assert_eq!(fired_at, vec![6], "0.1 s at 60 Hz");
    assert!(a.sample("charge", false).unwrap().hold_time > 0.3);
    input.release_key(Key::E);
    let s = frame(&mut a, &mut input, "charge");
    assert!(!s.triggered && s.hold_time == 0.0);

    // Tap: a short press triggers on release, a long one does not.
    input.press_key(Key::Q);
    assert!(!frame(&mut a, &mut input, "dash").triggered, "not on press");
    frame(&mut a, &mut input, "dash");
    input.release_key(Key::Q);
    assert!(frame(&mut a, &mut input, "dash").triggered);
    input.press_key(Key::Q);
    for _ in 0..10 {
        frame(&mut a, &mut input, "dash");
    }
    input.release_key(Key::Q);
    assert!(
        !frame(&mut a, &mut input, "dash").triggered,
        "held too long"
    );
    // A tap within one frame triggers.
    input.press_key(Key::Q);
    input.release_key(Key::Q);
    assert!(frame(&mut a, &mut input, "dash").triggered);

    // DoubleTap: two presses within 0.1 s.
    let tap = |input: &mut InputState, a: &mut ActionSet| {
        input.press_key(Key::R);
        let s = frame(a, input, "roll");
        input.release_key(Key::R);
        frame(a, input, "roll");
        s.triggered
    };
    assert!(!tap(&mut input, &mut a));
    assert!(tap(&mut input, &mut a), "second tap 2 frames later");
    assert!(!tap(&mut input, &mut a), "a third tap starts a new pair");
    for _ in 0..10 {
        frame(&mut a, &mut input, "roll");
    }
    assert!(!tap(&mut input, &mut a), "too late: starts a new pair");
    assert!(tap(&mut input, &mut a));

    for bad in [
        "Hold(time: 0.0)",
        "Hold(time: -1.0)",
        "Tap(max_time: NaN)",
        "DoubleTap(max_gap: 11.0)",
    ] {
        let text = format!(r#"(actions: {{"a": (bindings: [Key(A)], interaction: {bad})}})"#);
        assert!(ActionMap::from_ron(&text).is_err(), "{bad}");
    }
}

const CONTEXTS: &str = r#"(
    contexts: {
        "menu": (priority: 10, enabled: false),
        "overlay": (priority: 5, consume: false),
    },
    actions: {
        "pause": (bindings: [Key(Escape)]),
        "jump": (bindings: [Key(Space), Key(Enter)]),
        "back": (context: "menu", bindings: [Key(Escape)]),
        "confirm": (context: "menu", bindings: [Key(Enter)]),
        "peek": (context: "overlay", bindings: [Key(Space)]),
    },
)"#;

#[test]
fn contexts_enable_and_consume() {
    let mut a = set(CONTEXTS);
    let mut input = InputState::new();
    assert_eq!(a.map().context_names(), vec!["menu", "overlay"]);
    assert_eq!(a.context_enabled("menu"), Ok(false));
    assert_eq!(a.context_enabled(""), Ok(true));
    assert!(a.context_enabled("nope").is_err());
    // Menu disabled: Escape pauses, `back` reads up.
    input.press_key(Key::Escape);
    assert!(frame(&mut a, &mut input, "pause").pressed);
    assert!(!a.sample("back", false).unwrap().down);
    // The pause opens the menu while Escape is still held: `back` does
    // not fire, and `pause` loses Escape to the menu (a release).
    a.set_context_enabled("menu", true).unwrap();
    a.update(&input, DT);
    assert!(!a.sample("back", false).unwrap().pressed);
    assert!(a.sample("back", false).unwrap().down);
    assert!(a.sample("pause", false).unwrap().released);
    input.end_frame();
    // While the menu is open, Enter belongs to it, not to `jump`.
    input.press_key(Key::Enter);
    a.update(&input, DT);
    assert!(a.sample("confirm", false).unwrap().pressed);
    assert!(!a.sample("jump", false).unwrap().down);
    input.end_frame();
    input.release_key(Key::Enter);
    // Space is bound in a non-consuming context: both see it.
    input.press_key(Key::Space);
    a.update(&input, DT);
    assert!(a.sample("peek", false).unwrap().pressed);
    assert!(a.sample("jump", false).unwrap().pressed);
    input.end_frame();
    input.release_key(Key::Space);
    input.release_key(Key::Escape);
    frame(&mut a, &mut input, "back");
    // Escape closes the menu: the press goes to `back`, and the still-held
    // key does not pause the game again on the next frame.
    input.press_key(Key::Escape);
    a.update(&input, DT);
    assert!(a.sample("back", false).unwrap().pressed);
    assert!(!a.sample("pause", false).unwrap().pressed);
    a.set_context_enabled("menu", false).unwrap();
    input.end_frame();
    let s = frame(&mut a, &mut input, "pause");
    assert!(s.down && !s.pressed, "{s:?}");
    let s = a.sample("back", false).unwrap();
    assert!(
        !s.down && s.released,
        "a disabled action reports its release"
    );
    // Priorities can change at run time.
    a.set_context_priority("overlay", 20).unwrap();
    assert_eq!(a.context_priority("overlay"), Ok(20));
    assert!(a.set_context_priority("overlay", 5000).is_err());
    assert!(a.set_context_enabled("nope", true).is_err());
    // Undeclared contexts are rejected when loading.
    assert!(ActionMap::from_ron(r#"(actions: {"a": (context: "ghost", bindings: [])})"#).is_err());
    assert!(ActionMap::from_ron(r#"(contexts: {"x": (priority: 9999)})"#).is_err());
}

#[test]
fn overrides_round_trip_and_tolerate_game_updates() {
    let mut a = set(SAMPLE);
    assert_eq!(a.export_overrides(), "{}");
    a.clear_bindings("jump").unwrap();
    a.add_binding("jump", Binding::parse("key:J").unwrap())
        .unwrap();
    a.add_binding("jump", Binding::parse("button:North").unwrap())
        .unwrap();
    let doc = a.export_overrides();
    assert!(doc.contains("key:J") && !doc.contains("move"), "{doc}");

    let mut b = set(SAMPLE);
    assert!(b.import_overrides(&doc).unwrap().is_empty());
    assert_eq!(b.bindings("jump").unwrap(), a.bindings("jump").unwrap());
    assert_eq!(b.bindings("move").unwrap().len(), 2, "untouched");

    // Old preferences after a game update: removed actions, a changed
    // kind and a binding this engine cannot parse are skipped.
    let old = r#"{"jump":["key:K"],"gone":["key:G"],"move":["key:M"],"fire":["warp:9"]}"#;
    let warnings = b.import_overrides(old).unwrap();
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    assert_eq!(b.bindings("jump").unwrap(), &[Binding::Key(Key::K)]);
    assert_eq!(b.bindings("move").unwrap().len(), 2, "kept the defaults");
    // Garbage is an error and changes nothing.
    assert!(b.import_overrides("not ron at all [").is_err());
    assert_eq!(b.bindings("jump").unwrap(), &[Binding::Key(Key::K)]);
    let huge = "x".repeat(MAX_ACTIONS_FILE + 1);
    assert_eq!(b.import_overrides(&huge), Err(ActionsError::TooLarge));
}

#[test]
fn hot_reloaded_defaults_keep_the_players_rebinding() {
    let mut a = set(CONTEXTS);
    a.set_context_enabled("menu", true).unwrap();
    a.clear_bindings("jump").unwrap();
    a.add_binding("jump", Binding::Key(Key::J)).unwrap();
    let reloaded = ActionMap::from_ron(
        r#"(
            contexts: {"menu": (priority: 10, enabled: false), "hud": ()},
            actions: {
                "jump": (bindings: [Key(Space)]),
                "crouch": (bindings: [Key(C)]),
                "back": (context: "menu", bindings: [Key(Escape)]),
            },
        )"#,
    )
    .unwrap();
    let warnings = a.replace_defaults(reloaded);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(a.bindings("jump").unwrap(), &[Binding::Key(Key::J)]);
    assert_eq!(a.bindings("crouch").unwrap(), &[Binding::Key(Key::C)]);
    assert!(a.bindings("pause").is_err(), "removed");
    assert_eq!(a.context_enabled("menu"), Ok(true), "runtime state kept");
    assert_eq!(a.context_enabled("hud"), Ok(true));
    assert!(a.context_enabled("overlay").is_err());
    a.reset_bindings();
    assert_eq!(a.bindings("jump").unwrap(), &[Binding::Key(Key::Space)]);
}

#[test]
fn pressed_binding_skips_exclusions() {
    let mut input = InputState::new();
    input.press_key(Key::Escape);
    let cancel = [Binding::Key(Key::Escape)];
    assert_eq!(pressed_binding_excluding(&input, &cancel), None);
    input.press_mouse(MouseButton::Left);
    assert_eq!(
        pressed_binding_excluding(&input, &cancel),
        Some(Binding::Mouse(MouseButton::Left))
    );
    assert_eq!(pressed_binding(&input), Some(Binding::Key(Key::Escape)));
    // Composite exclusions exclude their keys.
    input.end_frame();
    input.press_key(Key::A);
    assert_eq!(
        pressed_binding_excluding(&input, &[Binding::parse("keys:W,S,A,D").unwrap()]),
        None
    );
}

/// Taps at human rates on frames of 1-70 ms: actions see every press
/// raw input sees, in both layers.
#[test]
fn human_paced_taps_are_never_lost() {
    use crate::time::FixedStepper;
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for hz in [30.0, 50.0, 60.0, 120.0] {
        let mut stepper = FixedStepper::new(1.0 / hz, 8);
        // Press/release events: taps at least 45 ms apart, held 15-60 ms.
        let mut events: Vec<(f64, bool)> = Vec::new();
        let mut t = 0.1;
        for _ in 0..400 {
            let hold = 0.015 + (rand() % 45) as f64 / 1000.0;
            events.push((t, true));
            events.push((t + hold, false));
            t += hold + 0.045 + (rand() % 60) as f64 / 1000.0;
        }
        let end = t + 0.2;
        let (mut now, mut next) = (0.0, 0usize);
        let (mut raw_frame, mut act_frame, mut raw_fixed, mut act_fixed) = (0, 0, 0, 0);
        while now < end {
            let dt = (1 + rand() % 70) as f64 / 1000.0;
            now += dt;
            while next < events.len() && events[next].0 <= now {
                if events[next].1 {
                    input.press_key(Key::Space);
                } else {
                    input.release_key(Key::Space);
                }
                next += 1;
            }
            a.update(&input, dt);
            raw_frame += usize::from(input.key_pressed(Key::Space));
            act_frame += usize::from(a.sample("jump", false).unwrap().pressed);
            for _ in 0..stepper.advance(dt) {
                stepper.step();
                input.set_fixed_context(true);
                a.update(&input, 1.0 / hz);
                raw_fixed += usize::from(input.key_pressed(Key::Space));
                act_fixed += usize::from(a.sample("jump", true).unwrap().pressed);
                input.end_fixed_step();
                input.set_fixed_context(false);
            }
            input.end_frame();
        }
        assert!(raw_frame >= 390, "{hz} Hz frames: {raw_frame}");
        assert_eq!(act_frame, raw_frame, "{hz} Hz frame layer");
        assert_eq!(act_fixed, raw_fixed, "{hz} Hz fixed layer");
        assert!(raw_fixed >= 390, "{hz} Hz: {raw_fixed}");
    }
}

#[test]
fn modifiers_shape_analog_bindings() {
    let mut a = set(r#"(
        version: 1,
        actions: {
            "look": (kind: Vector, bindings: [Stick(stick: Right, deadzone: 0.0, modifiers: (invert_y: true, sensitivity: 2.0))]),
            "steer": (kind: Axis, bindings: [Axis(axis: LeftX, deadzone: 0.0, modifiers: (invert_x: true, curve: 2.0))]),
        },
    )"#);
    let mut input = InputState::new();
    let pad = input.connect_gamepad("pad").unwrap();
    input
        .set_gamepad_axis(pad, GamepadAxis::RightX, 0.2)
        .unwrap();
    input
        .set_gamepad_axis(pad, GamepadAxis::RightY, 0.1)
        .unwrap();
    input
        .set_gamepad_axis(pad, GamepadAxis::LeftX, 0.5)
        .unwrap();
    a.update(&input, DT);
    let look = a.sample("look", false).unwrap().vector;
    assert!((look - Vec2::new(0.4, -0.2)).length() < 1e-5, "{look}");
    let steer = a.sample("steer", false).unwrap().value;
    assert!((steer + 0.25).abs() < 1e-5, "{steer}");
    // Sensitivity saturates at full deflection.
    input
        .set_gamepad_axis(pad, GamepadAxis::RightX, 0.9)
        .unwrap();
    a.update(&input, DT);
    assert!(a.sample("look", false).unwrap().vector.length() <= 1.0 + 1e-5);
    // The identity is not serialized, so old files round-trip unchanged.
    let ron = a.map().to_ron().unwrap();
    assert!(ron.contains("invert_y: true") && !ron.contains("invert_x: false"));
    assert_eq!(ActionMap::from_ron(&ron).unwrap(), *a.map());
    // Validation.
    for bad in [
        "Axis(axis: LeftX, modifiers: (invert_y: true))",
        "Axis(axis: LeftX, modifiers: (sensitivity: 0.0))",
        "Stick(stick: Left, modifiers: (curve: 9.0))",
        "Stick(stick: Left, modifiers: (sensitivity: inf))",
    ] {
        let kind = if bad.starts_with("Stick") {
            "Vector"
        } else {
            "Axis"
        };
        let text = format!("(actions: {{\"x\": (kind: {kind}, bindings: [{bad}])}})");
        assert!(ActionMap::from_ron(&text).is_err(), "{bad}");
    }
}

#[test]
fn modifier_text_form_round_trips() {
    for text in [
        "axis:LeftX@0.2~invert",
        "axis:RightTrigger+@0.1~sens=1.5~curve=2",
        "stick:Right@0.15:radial~invert_y",
        "stick:Left@0.1:axial~invert_x~sens=0.5",
        "stick:Right@0.15:radial~invert",
    ] {
        let b = Binding::parse(text).unwrap();
        assert_eq!(b.to_string(), text);
        assert_eq!(Binding::parse(&b.to_string()).unwrap(), b);
    }
    let b = Binding::parse("stick:Right~INVERT_Y~sensitivity=2").unwrap();
    assert_eq!(
        b.modifiers(),
        Some(Modifiers {
            invert_y: true,
            sensitivity: 2.0,
            ..Modifiers::IDENTITY
        })
    );
    // Plain bindings print as before.
    assert_eq!(
        Binding::parse("stick:Left").unwrap().to_string(),
        "stick:Left@0.15:radial"
    );
    for bad in [
        "key:Space~invert",
        "axis:LeftX~invert_y",
        "axis:LeftX~sens=0",
        "axis:LeftX~sens=abc",
        "stick:Left~curve=100",
        "stick:Left~wobble",
        "axis:LeftX~what=1",
    ] {
        assert!(Binding::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn set_modifiers_changes_analog_bindings_and_is_exported() {
    let mut a = set(SAMPLE);
    let change = ModifierChange {
        invert_y: Some(true),
        sensitivity: Some(1.5),
        ..ModifierChange::default()
    };
    assert_eq!(
        a.set_modifiers("move", change).unwrap(),
        1,
        "only the stick"
    );
    assert_eq!(a.set_modifiers("move", change).unwrap(), 0, "already set");
    let stick = a.bindings("move").unwrap()[1];
    assert_eq!(
        stick.modifiers().unwrap(),
        Modifiers {
            invert_y: true,
            sensitivity: 1.5,
            ..Modifiers::IDENTITY
        }
    );
    // Axis bindings ignore invert_y.
    assert_eq!(a.set_modifiers("steer", change).unwrap(), 1);
    assert!(
        !a.bindings("steer").unwrap()[1]
            .modifiers()
            .unwrap()
            .invert_y
    );
    assert!(
        a.set_modifiers("jump", change).unwrap() == 0,
        "no analog bindings"
    );
    let bad = ModifierChange {
        sensitivity: Some(f32::NAN),
        ..ModifierChange::default()
    };
    assert!(a.set_modifiers("move", bad).is_err());
    assert!(a.set_modifiers("nope", change).is_err());
    // The player's rebinding carries the modifiers.
    let doc = a.export_overrides();
    assert!(doc.contains("~invert_y~sens=1.5"), "{doc}");
    let mut b = set(SAMPLE);
    b.import_overrides(&doc).unwrap();
    assert_eq!(b.map(), a.map());
}

#[test]
fn input_buffer_remembers_presses_until_consumed() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    assert!(!a.buffered(None, "jump", false, 0.2).unwrap());
    input.press_key(Key::Space);
    frame(&mut a, &mut input, "jump");
    input.release_key(Key::Space);
    // Within the window for a few frames, then no longer.
    for _ in 0..5 {
        frame(&mut a, &mut input, "jump");
    }
    assert!(
        a.buffered(None, "jump", false, 0.1).unwrap(),
        "5 frames < 0.1 s"
    );
    assert!(
        !a.buffered(None, "jump", false, 0.05).unwrap(),
        "but > 0.05 s"
    );
    assert!(a.consume(None, "jump", false).unwrap());
    assert!(!a.buffered(None, "jump", false, 1.0).unwrap(), "consumed");
    assert!(!a.consume(None, "jump", false).unwrap());
    // Layers are independent: the fixed layer has its own press.
    input.set_fixed_context(true);
    input.press_key(Key::Space);
    a.update(&input, DT);
    assert!(a.buffered(None, "jump", true, 0.0).unwrap());
    assert!(!a.buffered(None, "jump", false, 1.0).unwrap());
    input.end_fixed_step();
    input.set_fixed_context(false);
    // A rebinding drops the buffered press.
    a.add_binding("jump", Binding::Key(Key::J)).unwrap();
    input.set_fixed_context(true);
    a.update(&input, DT);
    assert!(!a.buffered(None, "jump", true, 1.0).unwrap());
    input.set_fixed_context(false);
    // Validation.
    assert!(a.buffered(None, "jump", false, -1.0).is_err());
    assert!(a.buffered(None, "jump", false, f64::NAN).is_err());
    assert!(a.buffered(None, "jump", false, 11.0).is_err());
    assert!(a.buffered(None, "nope", false, 0.1).is_err());
    assert!(a.buffered(Some(3), "jump", false, 0.1).is_err());
}

#[test]
fn players_read_only_their_devices() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    let pad0 = input.connect_gamepad("a").unwrap();
    let pad1 = input.connect_gamepad("b").unwrap();
    let p0 = a.add_player().unwrap();
    let p1 = a.add_player().unwrap();
    assert_eq!((p0, p1), (0, 1));
    a.assign_device(p0, Device::KeyboardMouse).unwrap();
    a.assign_device(p0, Device::Gamepad(pad0)).unwrap();
    a.assign_device(p1, Device::Gamepad(pad1)).unwrap();
    assert_eq!(
        a.player_devices(p0).unwrap(),
        vec![Device::KeyboardMouse, Device::Gamepad(pad0)]
    );
    input
        .press_gamepad_button(pad1, GamepadButton::South)
        .unwrap();
    input
        .set_gamepad_axis(pad0, GamepadAxis::LeftX, 1.0)
        .unwrap();
    a.update(&input, DT);
    assert!(a.sample("jump", false).unwrap().pressed, "merged sees all");
    assert!(a.player_sample(p1, "jump", false).unwrap().pressed);
    assert!(!a.player_sample(p0, "jump", false).unwrap().down);
    assert!((a.player_sample(p0, "steer", false).unwrap().value - 1.0).abs() < 1e-5);
    assert_eq!(a.player_sample(p1, "steer", false).unwrap().value, 0.0);
    input.end_frame();
    // Moving pad 1 to player 0 while South is held: no press for anyone.
    a.assign_device(p0, Device::Gamepad(pad1)).unwrap();
    assert_eq!(a.device_player(Device::Gamepad(pad1)), Some(p0));
    a.update(&input, DT);
    let s = a.player_sample(p0, "jump", false).unwrap();
    assert!(s.down && !s.pressed, "{s:?}");
    let s = a.player_sample(p1, "jump", false).unwrap();
    assert!(!s.down && s.released, "{s:?}");
    // Errors and removal.
    assert!(a.player_sample(7, "jump", false).is_err());
    assert!(a.assign_device(7, Device::KeyboardMouse).is_err());
    assert_eq!(a.unassign_device(Device::KeyboardMouse), Some(p0));
    assert_eq!(a.unassign_device(Device::KeyboardMouse), None);
    assert!(a.remove_player(p1) && !a.remove_player(p1));
    assert_eq!(a.players(), vec![p0]);
    for _ in 0..MAX_PLAYERS - 1 {
        a.add_player().unwrap();
    }
    assert_eq!(a.add_player(), Err(ActionsError::TooManyPlayers));
}

#[test]
fn devices_parse_and_print() {
    assert_eq!(Device::parse("keyboard").unwrap(), Device::KeyboardMouse);
    assert_eq!(Device::parse(" Mouse ").unwrap(), Device::KeyboardMouse);
    assert_eq!(Device::parse("gamepad:3").unwrap(), Device::Gamepad(3));
    assert_eq!(Device::Gamepad(3).to_string(), "gamepad:3");
    assert_eq!(Device::KeyboardMouse.to_string(), "keyboard");
    for bad in [
        "",
        "pad:1",
        "gamepad:",
        "gamepad:-1",
        "gamepad:99",
        "joystick",
    ] {
        assert!(Device::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn devices_join_by_pressing_and_the_join_press_does_nothing_else() {
    let mut a = set(SAMPLE);
    let mut input = InputState::new();
    let pad0 = input.connect_gamepad("a").unwrap();
    let pad1 = input.connect_gamepad("b").unwrap();
    a.set_joining(2, None).unwrap();
    // Pad 1 presses South (= jump): it joins as player 0 without jumping.
    input
        .press_gamepad_button(pad1, GamepadButton::South)
        .unwrap();
    a.update(&input, DT);
    assert_eq!(a.players(), vec![0]);
    assert_eq!(a.device_player(Device::Gamepad(pad1)), Some(0));
    assert!(a.player_joined(0, false));
    let s = a.player_sample(0, "jump", false).unwrap();
    assert!(s.down && !s.pressed, "{s:?}");
    // The fixed layer sees the join once and no jump either.
    input.set_fixed_context(true);
    a.update(&input, DT);
    assert!(a.player_joined(0, true));
    assert!(!a.player_sample(0, "jump", true).unwrap().pressed);
    input.end_fixed_step();
    a.update(&input, DT);
    assert!(!a.player_joined(0, true));
    input.set_fixed_context(false);
    input.end_frame();
    a.update(&input, DT);
    assert!(!a.player_joined(0, false));
    // A second press of the same pad is a jump, not a join.
    input
        .release_gamepad_button(pad1, GamepadButton::South)
        .unwrap();
    input
        .press_gamepad_button(pad1, GamepadButton::South)
        .unwrap();
    input.end_frame();
    input
        .release_gamepad_button(pad1, GamepadButton::South)
        .unwrap();
    input
        .press_gamepad_button(pad1, GamepadButton::South)
        .unwrap();
    a.update(&input, DT);
    assert!(a.player_sample(0, "jump", false).unwrap().pressed);
    assert_eq!(a.players(), vec![0]);
    input.end_frame();
    // With a join action, only its bindings join: Start (not bound to
    // jump) on pad 0 does not, South does.
    a.set_joining(2, Some("jump")).unwrap();
    input
        .press_gamepad_button(pad0, GamepadButton::Start)
        .unwrap();
    a.update(&input, DT);
    assert_eq!(a.players(), vec![0]);
    input.end_frame();
    input
        .press_gamepad_button(pad0, GamepadButton::South)
        .unwrap();
    // The keyboard presses Space in the same frame, but the limit is 2.
    input.press_key(Key::Space);
    a.update(&input, DT);
    assert_eq!(a.players(), vec![0, 1]);
    assert_eq!(
        a.device_player(Device::KeyboardMouse),
        Some(1),
        "keyboard first"
    );
    assert_eq!(
        a.device_player(Device::Gamepad(pad0)),
        None,
        "limit reached"
    );
    assert!(a.set_joining(9, None).is_err());
    assert!(a.set_joining(2, Some("nope")).is_err());
    a.set_joining(0, None).unwrap();
    assert_eq!(a.joining(), (0, None));
}

#[test]
fn interaction_and_kind_text_forms() {
    for text in ["press", "hold:0.5", "tap:0.2", "double_tap:0.3"] {
        let i = Interaction::parse(text).unwrap();
        assert_eq!(i.to_string(), text);
    }
    assert_eq!(
        Interaction::parse(" DoubleTap: 0.25 ").unwrap(),
        Interaction::DoubleTap { max_gap: 0.25 }
    );
    for bad in [
        "", "hold", "press:1", "hold:0", "hold:11", "tap:x", "wiggle:1",
    ] {
        assert!(Interaction::parse(bad).is_err(), "{bad}");
    }
    for k in [ActionKind::Button, ActionKind::Axis, ActionKind::Vector] {
        assert_eq!(ActionKind::from_name(k.name()), Some(k));
    }
    assert_eq!(ActionKind::from_name("Vector"), Some(ActionKind::Vector));
    assert_eq!(ActionKind::from_name("stick"), None);
}

#[test]
fn actions_and_contexts_can_be_removed() {
    let mut map = ActionMap::from_ron(
        r#"(contexts: {"menu": (), "spare": ()}, actions: {"back": (bindings: [Key(Escape)], context: "menu"), "jump": ()})"#,
    )
    .unwrap();
    assert!(map.remove_context("menu").is_err(), "in use");
    assert!(map.remove_context("spare").unwrap().is_some());
    assert!(map.remove_context("spare").unwrap().is_none());
    assert!(map.remove("back").is_some() && map.remove("back").is_none());
    assert!(map.remove_context("menu").unwrap().is_some());
    assert_eq!(map.names(), vec!["jump".to_string()]);
}

const PLAYER_MENU: &str = r#"(
    contexts: {
        "menu": (priority: 10, enabled: false),
    },
    actions: {
        "jump": (bindings: [Button(South)]),
        "confirm": (context: "menu", bindings: [Button(South)]),
    },
)"#;

#[test]
fn players_open_contexts_for_themselves() {
    let mut a = set(PLAYER_MENU);
    let mut input = InputState::new();
    let pads = [
        input.connect_gamepad("a").unwrap(),
        input.connect_gamepad("b").unwrap(),
    ];
    let p = [a.add_player().unwrap(), a.add_player().unwrap()];
    for (id, pad) in p.iter().zip(pads) {
        a.assign_device(*id, Device::Gamepad(pad)).unwrap();
    }
    let edges = |a: &ActionSet, id: u32, name: &str| {
        let s = a.player_sample(id, name, false).unwrap();
        (s.down, s.pressed, s.released)
    };
    // Player 0 opens its menu: South confirms for it and still jumps for
    // player 1.
    a.set_player_context(p[0], "menu", true).unwrap();
    assert!(a.player_context_enabled(p[0], "menu").unwrap());
    assert!(!a.player_context_enabled(p[1], "menu").unwrap());
    assert!(
        !a.context_enabled("menu").unwrap(),
        "the shared state is unchanged"
    );
    for pad in pads {
        input
            .press_gamepad_button(pad, GamepadButton::South)
            .unwrap();
    }
    a.update(&input, DT);
    assert_eq!(edges(&a, p[0], "confirm"), (true, true, false));
    assert_eq!(
        edges(&a, p[0], "jump"),
        (false, false, false),
        "consumed by its menu"
    );
    assert_eq!(edges(&a, p[1], "jump"), (true, true, false));
    assert_eq!(edges(&a, p[1], "confirm"), (false, false, false));
    assert!(
        a.sample("jump", false).unwrap().pressed,
        "the merged actions follow the shared state"
    );
    input.end_frame();

    // Player 0 closes its menu with South held: its jump does not fire, and
    // player 1, whose contexts did not change, sees no edge at all.
    a.set_player_context(p[0], "menu", false).unwrap();
    a.update(&input, DT);
    assert_eq!(edges(&a, p[0], "jump"), (true, false, false));
    assert_eq!(edges(&a, p[0], "confirm"), (false, false, true));
    assert_eq!(edges(&a, p[1], "jump"), (true, false, false));
    input.end_frame();
    for pad in pads {
        input
            .release_gamepad_button(pad, GamepadButton::South)
            .unwrap();
    }
    a.update(&input, DT);
    input.end_frame();

    // A shared change reaches players without an override only.
    a.set_context_enabled("menu", true).unwrap();
    assert!(a.player_context_enabled(p[1], "menu").unwrap());
    assert!(
        !a.player_context_enabled(p[0], "menu").unwrap(),
        "overridden"
    );
    for pad in pads {
        input
            .press_gamepad_button(pad, GamepadButton::South)
            .unwrap();
    }
    a.update(&input, DT);
    assert_eq!(edges(&a, p[0], "jump"), (true, true, false));
    assert_eq!(edges(&a, p[1], "confirm"), (true, true, false));
    input.end_frame();
    for pad in pads {
        input
            .release_gamepad_button(pad, GamepadButton::South)
            .unwrap();
    }
    a.update(&input, DT);
    input.end_frame();

    // Resetting follows the shared state again.
    a.reset_player_contexts(p[0]).unwrap();
    assert!(a.player_context_enabled(p[0], "menu").unwrap());
    input
        .press_gamepad_button(pads[0], GamepadButton::South)
        .unwrap();
    a.update(&input, DT);
    assert_eq!(edges(&a, p[0], "confirm"), (true, true, false));
    input.end_frame();

    // Errors.
    assert_eq!(
        a.set_player_context(7, "menu", true),
        Err(ActionsError::UnknownPlayer(7))
    );
    assert!(matches!(
        a.set_player_context(p[0], "nope", true),
        Err(ActionsError::UnknownContext(_))
    ));
    assert!(
        a.set_player_context(p[0], "", false).is_err(),
        "the default context is always on"
    );
    assert!(a.player_context_enabled(p[0], "").unwrap());
    assert!(a.player_context_enabled(7, "menu").is_err());
    assert!(a.reset_player_contexts(7).is_err());
}

#[test]
fn player_context_overrides_end_with_their_context() {
    let mut a = set(PLAYER_MENU);
    let p = a.add_player().unwrap();
    a.set_player_context(p, "menu", true).unwrap();
    // Hot reload without the context drops the override; a context of that
    // name declared later starts from its declared state.
    let without =
        ActionMap::from_ron(r#"(actions: { "jump": (bindings: [Button(South)]) })"#).unwrap();
    a.replace_defaults(without);
    assert!(a.player_context_enabled(p, "menu").is_err());
    a.replace_defaults(ActionMap::from_ron(PLAYER_MENU).unwrap());
    assert!(!a.player_context_enabled(p, "menu").unwrap());
}
