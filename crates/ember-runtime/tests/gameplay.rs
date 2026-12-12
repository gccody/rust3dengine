//! Gameplay services seen from scripts: input edges in fixed steps, input
//! actions, gamepads, typed text, save games and preferences, entity
//! activation, real time and display settings.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::core::input::{GamepadAxis, GamepadButton, Key};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::save::{MemorySaveBackend, SaveBackend, StoreKind};
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, Collider, ColliderShape, EntityId, Inactive, RigidBody, Script, Transform, World,
};
use ember_runtime::render::SceneContents;
use ember_runtime::spark::Value;
use ember_runtime::window_settings::FullscreenMode;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

fn assets(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn scene_with(build: impl FnOnce(&mut World)) -> SceneFile {
    let mut w = World::new();
    build(&mut w);
    SceneFile::from_world(&w, "Test", SceneSettings::default())
}

fn scripted(w: &mut World, name: &str, path: &str) -> EntityId {
    let id = w.spawn_named(name);
    w.insert(id, Script::new(path)).unwrap();
    id
}

fn try_sim(scene: &SceneFile, files: &[(&str, &str)]) -> Result<Simulation, String> {
    Simulation::new(
        scene,
        assets(files),
        Audio::silent(),
        &SimulationSettings::default(),
    )
}

fn sim(scene: &SceneFile, files: &[(&str, &str)]) -> Simulation {
    try_sim(scene, files).unwrap()
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

fn export(sim: &Simulation, id: EntityId, name: &str) -> Value {
    sim.state
        .script_export(id, name)
        .unwrap_or_else(|| panic!("no export {name}"))
}

fn int(sim: &Simulation, id: EntityId, name: &str) -> i64 {
    export(sim, id, name).as_int().unwrap()
}

const ACTIONS: &str = r#"(
    version: 1,
    actions: {
        "jump": (bindings: [Key(Space), Button(South)]),
        "throttle": (kind: Axis, bindings: [KeyAxis(negative: S, positive: W), Axis(axis: RightTrigger, deadzone: 0.1)]),
        "move": (kind: Vector, bindings: [Keys(up: Up, down: Down, left: Left, right: Right), Stick(stick: Left, deadzone: 0.2)]),
    },
)"#;

#[test]
fn fixed_update_sees_each_edge_exactly_once() {
    let src = r#"
        export var frame_presses: int = 0
        export var fixed_presses: int = 0
        export var fixed_releases: int = 0
        export var fixed_jumps: int = 0
        export var frame_jumps: int = 0
        fn on_update(dt: float) {
            if input.key_pressed("Space") { frame_presses += 1 }
            if input.action_pressed("jump") { frame_jumps += 1 }
        }
        fn on_fixed_update(dt: float) {
            if input.key_pressed("Space") { fixed_presses += 1 }
            if input.key_released("Space") { fixed_releases += 1 }
            if input.action_pressed("jump") { fixed_jumps += 1 }
        }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Probe", "probe.spk"));
    let mut s = sim(&scene, &[("probe.spk", src), ("input.ron", ACTIONS)]);
    s.start();
    s.frame(DT); // settle the accumulator

    // A press during a short frame (no fixed step): on_update sees it now,
    // on_fixed_update in the next frame that steps.
    s.state.input.press_key(Key::Space);
    s.frame(0.004);
    assert_eq!(int(&s, id, "frame_presses"), 1);
    assert_eq!(int(&s, id, "frame_jumps"), 1);
    for _ in 0..6 {
        s.frame(0.004);
    }
    assert_eq!(int(&s, id, "frame_presses"), 1);
    assert_eq!(int(&s, id, "fixed_presses"), 1, "carried to the next step");
    assert_eq!(int(&s, id, "fixed_jumps"), 1);

    // A long frame running several fixed steps sees the release once.
    s.state.input.release_key(Key::Space);
    s.frame(0.06);
    assert_eq!(int(&s, id, "fixed_releases"), 1);
    s.state.input.press_key(Key::Space);
    s.frame(0.06);
    assert_eq!(int(&s, id, "fixed_presses"), 2, "not once per step");
    assert_eq!(int(&s, id, "fixed_jumps"), 2);
    assert_eq!(int(&s, id, "frame_presses"), 2);

    // A tap shorter than a fixed step is not lost.
    s.state.input.release_key(Key::Space);
    s.frame(0.004);
    s.state.input.press_key(Key::Space);
    s.state.input.release_key(Key::Space);
    s.frame(0.03);
    assert_eq!(int(&s, id, "fixed_presses"), 3);
    assert_eq!(int(&s, id, "fixed_jumps"), 3);

    // While gameplay time is stopped, presses belong to on_update (a pause
    // menu) and are not delivered to gameplay on resume.
    s.state.time.time_scale = 0.0;
    s.state.input.press_key(Key::Space);
    s.frame(DT);
    s.state.input.release_key(Key::Space);
    s.frame(DT);
    assert_eq!(int(&s, id, "frame_presses"), 4);
    s.state.time.time_scale = 1.0;
    s.step_frames(5, DT);
    assert_eq!(
        int(&s, id, "fixed_presses"),
        3,
        "pause-menu presses discarded"
    );
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn actions_union_keyboard_and_gamepads() {
    let src = r#"
        export var throttle: float = 0.0
        export var mv: vec2 = vec2(0, 0)
        export var jumping: bool = false
        export var jump_presses: int = 0
        export var bindings: int = 0
        fn on_update(dt: float) {
            throttle = input.action_value("throttle")
            mv = input.action_vector("move")
            jumping = input.action_down("jump")
            if input.action_pressed("jump") { jump_presses += 1 }
            bindings = input.action_bindings("jump").len()
        }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Probe", "probe.spk"));
    let mut s = sim(&scene, &[("probe.spk", src), ("input.ron", ACTIONS)]);
    let pad = s.state.input.connect_gamepad("Test Pad").unwrap();
    s.frame(DT);
    assert_eq!(int(&s, id, "bindings"), 2);

    s.state.input.press_key(Key::W);
    s.frame(DT);
    assert_eq!(export(&s, id, "throttle"), Value::Float(1.0));
    s.state.input.release_key(Key::W);
    s.state
        .input
        .set_gamepad_axis(pad, GamepadAxis::RightTrigger, 0.55)
        .unwrap();
    s.frame(DT);
    let t = export(&s, id, "throttle").as_float().unwrap();
    assert!((t - 0.5).abs() < 1e-5, "deadzoned trigger: {t}");

    s.state
        .input
        .set_gamepad_axis(pad, GamepadAxis::LeftX, 1.0)
        .unwrap();
    s.state.input.press_key(Key::Up);
    s.frame(DT);
    let mv = export(&s, id, "mv").as_vec2().unwrap();
    assert!(
        (mv.length() - 1.0).abs() < 1e-5 && mv.x > 0.5 && mv.y > 0.5,
        "{mv}"
    );

    // Jump on the pad, then on the keyboard while the pad still holds it.
    s.state
        .input
        .press_gamepad_button(pad, GamepadButton::South)
        .unwrap();
    s.frame(DT);
    s.state.input.press_key(Key::Space);
    s.frame(DT);
    assert_eq!(export(&s, id, "jumping"), Value::Bool(true));
    assert_eq!(int(&s, id, "jump_presses"), 1, "one press for the union");

    // Unplugging the pad while the keyboard still holds jump keeps it down;
    // releasing the key then releases the action.
    s.state.input.disconnect_gamepad(pad).unwrap();
    s.frame(DT);
    assert_eq!(export(&s, id, "jumping"), Value::Bool(true));
    s.state.input.release_key(Key::Space);
    s.frame(DT);
    assert_eq!(export(&s, id, "jumping"), Value::Bool(false));
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn four_actions_combine_into_a_vector() {
    let actions = r#"(
        version: 1,
        actions: {
            "left": (bindings: [Key(A), Axis(axis: LeftX, half: Negative, deadzone: 0.0)]),
            "right": (bindings: [Key(D), Axis(axis: LeftX, half: Positive, deadzone: 0.0)]),
            "forward": (bindings: [Key(W)]),
            "back": (bindings: [Key(S)]),
        },
    )"#;
    // Plain (not exported) variables: the test reads them directly.
    let src = r#"
        var mv = vec2(0, 0)
        var soft = vec2(0, 0)
        var bad_deadzone = false
        fn on_update(dt: float) {
            mv = input.vector("left", "right", "forward", "back")
            soft = input.vector_deadzone("left", "right", "forward", "back", 0.5)
            if bad_deadzone {
                soft = input.vector_deadzone("left", "right", "forward", "back", 2.0)
            }
        }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Probe", "probe.spk"));
    let mut s = sim(&scene, &[("probe.spk", src), ("input.ron", actions)]);
    let pad = s.state.input.connect_gamepad("Test Pad").unwrap();
    let vec =
        |s: &Simulation, name: &str| s.state.script_global(id, name).unwrap().as_vec2().unwrap();
    let near = |a: Vec2, b: Vec2| (a - b).length() < 1e-5;

    s.frame(DT);
    assert_eq!(vec(&s, "mv"), Vec2::ZERO);
    // Two keys: a unit diagonal (Godot's y grows towards `back`).
    s.state.input.press_key(Key::D);
    s.state.input.press_key(Key::S);
    s.frame(DT);
    assert!(
        near(vec(&s, "mv"), Vec2::ONE.normalize()),
        "{}",
        vec(&s, "mv")
    );
    // Opposite keys cancel.
    s.state.input.press_key(Key::A);
    s.state.input.release_key(Key::S);
    s.frame(DT);
    assert_eq!(vec(&s, "mv"), Vec2::ZERO);
    s.state.input.release_key(Key::A);
    s.state.input.release_key(Key::D);
    // A partial stick deflection stays partial; the circular deadzone
    // rescales what lies outside it.
    s.state
        .input
        .set_gamepad_axis(pad, GamepadAxis::LeftX, -0.6)
        .unwrap();
    s.frame(DT);
    assert!(
        near(vec(&s, "mv"), Vec2::new(-0.6, 0.0)),
        "{}",
        vec(&s, "mv")
    );
    assert!(
        near(vec(&s, "soft"), Vec2::new(-0.2, 0.0)),
        "{}",
        vec(&s, "soft")
    );
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));

    // A test switches the error path on through a plain variable.
    s.state
        .set_script_global(id, "bad_deadzone", Value::Bool(true))
        .unwrap();
    s.frame(DT);
    let errs = errors(&s).join("\n");
    assert!(
        errs.contains("deadzone must be between 0 and 0.95"),
        "{errs}"
    );
}

#[test]
fn tests_read_and_write_plain_script_variables() {
    let src = r#"
        export var shown: int = 1
        var speed = 2.0
        var names: [str] = []
        let LIMIT = 3
        var seen = 0.0
        fn on_update(dt: float) { seen = speed }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Probe", "probe.spk"));
    let mut s = sim(&scene, &[("probe.spk", src)]);
    s.frame(DT);
    let st = &mut s.state;
    assert_eq!(st.script_global(id, "speed"), Some(Value::Float(2.0)));
    assert_eq!(st.script_global(id, "LIMIT"), Some(Value::Int(3)));
    assert_eq!(
        st.script_global(id, "shown"),
        Some(Value::Int(1)),
        "exports too"
    );
    assert_eq!(st.script_global(id, "nope"), None);
    // An int is accepted for a float, like exports.
    st.set_script_global(id, "speed", Value::Int(5)).unwrap();
    st.set_script_global(id, "names", Value::array(vec![Value::str("a")]))
        .unwrap();
    let e = st
        .set_script_global(id, "LIMIT", Value::Int(4))
        .unwrap_err();
    assert!(e.contains("LIMIT"), "{e}");
    let e = st
        .set_script_global(id, "speed", Value::str("fast"))
        .unwrap_err();
    assert!(e.contains("speed"), "{e}");
    assert!(st.set_script_global(id, "nope", Value::Int(1)).is_err());
    assert!(
        st.set_script_global(EntityId::INVALID, "speed", Value::Int(1))
            .unwrap_err()
            .contains("no running script")
    );
    s.frame(DT);
    assert_eq!(s.state.script_global(id, "seen"), Some(Value::Float(5.0)));
    assert_eq!(
        s.state.script_global(id, "names").unwrap().to_string(),
        "[\"a\"]"
    );
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn malformed_input_actions_fail_with_a_location() {
    let scene = scene_with(|_| {});
    let bad = "(\n  actions: {\n    \"jump\": (bindings: [Key(Spcae)]),\n  },\n)";
    let err = try_sim(&scene, &[("input.ron", bad)]).unwrap_err();
    assert!(err.starts_with("input.ron:3:"), "{err}");
    assert!(err.contains("Spcae"), "{err}");
    // No file: no actions, no error.
    assert!(try_sim(&scene, &[]).is_ok());
}

#[test]
fn unknown_actions_and_bad_bindings_are_script_errors() {
    let src = r#"
        export var reached: bool = false
        fn on_update(dt: float) {
            reached = true
            let x = input.action_down("does_not_exist")
        }
        fn on_fixed_update(dt: float) {
            input.add_binding("jump", "key:NotAKey")
        }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Probe", "probe.spk"));
    let mut s = sim(&scene, &[("probe.spk", src), ("input.ron", ACTIONS)]);
    s.step_frames(3, DT);
    assert_eq!(export(&s, id, "reached"), Value::Bool(true));
    let errs = errors(&s).join("\n");
    assert!(
        errs.contains("unknown input action `does_not_exist`"),
        "{errs}"
    );
    assert!(errs.contains("unknown key `NotAKey`"), "{errs}");
}

#[test]
fn gamepads_from_scripts() {
    let src = r#"
        export var pads: int = 0
        export var south: bool = false
        export var released: int = 0
        export var lx: float = 0.0
        export var stick_len: float = 0.0
        export var name: str = ""
        fn on_update(dt: float) {
            pads = gamepad.connected().len()
            if gamepad.is_connected(1) {
                south = gamepad.button_down(1, "A")
                lx = gamepad.axis(1, "LeftX")
                stick_len = gamepad.stick(1, "left", 0.2).length()
                name = gamepad.name(1)
                gamepad.rumble(1, 0.5, 0.2)
            }
            if gamepad.button_released(1, "South") { released += 1 }
        }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Probe", "probe.spk"));
    let mut s = sim(&scene, &[("probe.spk", src)]);
    let p0 = s.state.input.connect_gamepad("Pad Zero").unwrap();
    let p1 = s.state.input.connect_gamepad("Pad One").unwrap();
    s.state
        .input
        .press_gamepad_button(p1, GamepadButton::South)
        .unwrap();
    s.state
        .input
        .set_gamepad_axis(p1, GamepadAxis::LeftX, 0.1)
        .unwrap();
    s.state
        .input
        .set_gamepad_axis(p0, GamepadAxis::LeftX, 1.0)
        .unwrap();
    s.frame(DT);
    assert_eq!(int(&s, id, "pads"), 2);
    assert_eq!(export(&s, id, "south"), Value::Bool(true));
    assert!((export(&s, id, "lx").as_float().unwrap() - 0.1).abs() < 1e-6);
    assert_eq!(
        export(&s, id, "stick_len"),
        Value::Float(0.0),
        "inside the deadzone"
    );
    assert_eq!(export(&s, id, "name"), Value::str("Pad One"));
    assert_eq!(s.state.rumble_requests.len(), 1);
    assert_eq!(s.state.rumble_requests[0].pad, p1);

    // Disconnect while held: scripts see the release exactly once.
    s.state.input.disconnect_gamepad(p1).unwrap();
    s.step_frames(3, DT);
    assert_eq!(int(&s, id, "released"), 1);
    assert_eq!(int(&s, id, "pads"), 1);
    assert!(s.state.rumble_requests.is_empty(), "requests are per frame");
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));

    // Invalid arguments are script errors, not panics.
    let bad = r#"
        fn on_update(dt: float) { let x = gamepad.button_down(99, "A") }
        fn on_fixed_update(dt: float) { let y = gamepad.axis(0, "Sideways") }
    "#;
    let scene = scene_with(|w| {
        scripted(w, "Bad", "bad.spk");
    });
    let mut s = sim(&scene, &[("bad.spk", bad)]);
    s.step_frames(2, DT);
    let errs = errors(&s).join("\n");
    assert!(errs.contains("gamepad id must be"), "{errs}");
    assert!(errs.contains("unknown gamepad axis `Sideways`"), "{errs}");
}

#[test]
fn typed_text_edits_a_name_field() {
    let src = r#"
        export var name: str = "Ad"
        export var typed: str = ""
        fn on_update(dt: float) {
            name = input.edit_text(name, 5)
            typed = typed + input.text()
        }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Field", "field.spk"));
    let mut s = sim(&scene, &[("field.spk", src)]);
    s.state.input.push_text("x\u{8}a");
    s.frame(DT);
    assert_eq!(export(&s, id, "name"), Value::str("Ada"));
    s.state.input.push_text(" Lovelace");
    s.frame(DT);
    assert_eq!(export(&s, id, "name"), Value::str("Ada L"), "capped");
    s.frame(DT);
    assert_eq!(export(&s, id, "typed"), Value::str("xa Lovelace"));
}

#[test]
fn inactive_subtrees_get_no_hooks_draws_or_contacts() {
    let worker = r#"
        export var starts: int = 0
        export var updates: int = 0
        export var fixed: int = 0
        fn on_start() { starts += 1 }
        fn on_update(dt: float) { updates += 1 }
        fn on_fixed_update(dt: float) { fixed += 1 }
    "#;
    let floor_src = r#"
        export var hits: int = 0
        fn on_collision(other: entity) { hits += 1 }
    "#;
    let (mut group, mut ball, mut floor) =
        (EntityId::INVALID, EntityId::INVALID, EntityId::INVALID);
    let scene = scene_with(|w| {
        floor = scripted(w, "Floor", "floor.spk");
        w.insert(
            floor,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .unwrap();
        w.insert(
            floor,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(10.0, 0.5, 10.0),
                },
                ..Collider::default()
            },
        )
        .unwrap();
        w.insert(
            floor,
            Transform::from_translation(Vec3::new(0.0, -0.5, 0.0)),
        )
        .unwrap();
        group = w.spawn_named("Group");
        w.insert(group, Inactive {}).unwrap();
        ball = scripted(w, "Ball", "worker.spk");
        w.set_parent(ball, Some(group)).unwrap();
        w.insert(ball, Transform::from_translation(Vec3::new(0.0, 3.0, 0.0)))
            .unwrap();
        w.insert(ball, RigidBody::default()).unwrap();
        w.insert(
            ball,
            Collider {
                shape: ColliderShape::Sphere { radius: 0.5 },
                ..Collider::default()
            },
        )
        .unwrap();
        w.insert(
            ball,
            ember_runtime::core::MeshRenderer::primitive(
                ember_runtime::core::Primitive::Sphere,
                ember_runtime::core::Material::default(),
            ),
        )
        .unwrap();
    });
    let mut s = sim(&scene, &[("worker.spk", worker), ("floor.spk", floor_src)]);
    s.step_frames(60, DT);
    // Inactive from the start: the script never started, nothing moved,
    // nothing is drawn, nothing collided.
    assert!(
        s.state.script_export(ball, "starts").is_none(),
        "not instantiated"
    );
    assert_eq!(
        s.state.world.get::<Transform>(ball).unwrap().translation.y,
        3.0
    );
    assert!(SceneContents::gather(&s.state.world).meshes.is_empty());
    assert_eq!(int(&s, floor, "hits"), 0);
    assert!(!s.state.physics.has_body(ball));

    // Activate: on_start runs once, the ball falls and hits the floor.
    s.state.world.set_active(group, true).unwrap();
    s.step_frames(90, DT);
    assert_eq!(int(&s, ball, "starts"), 1);
    assert!(int(&s, ball, "updates") > 0 && int(&s, ball, "fixed") > 0);
    assert!(int(&s, floor, "hits") >= 1);
    assert_eq!(SceneContents::gather(&s.state.world).meshes.len(), 1);

    // Deactivate: hooks pause, state is kept, the body leaves the world.
    s.state.world.set_active(group, false).unwrap();
    s.frame(DT);
    let (updates, fixed) = (int(&s, ball, "updates"), int(&s, ball, "fixed"));
    let y = s.state.world.get::<Transform>(ball).unwrap().translation.y;
    s.step_frames(30, DT);
    assert_eq!(int(&s, ball, "updates"), updates);
    assert_eq!(int(&s, ball, "fixed"), fixed);
    assert_eq!(
        s.state.world.get::<Transform>(ball).unwrap().translation.y,
        y
    );
    assert!(!s.state.physics.has_body(ball));
    assert!(SceneContents::gather(&s.state.world).meshes.is_empty());

    // Reactivate: resumes without a second on_start.
    s.state.world.set_active(group, true).unwrap();
    s.step_frames(5, DT);
    assert_eq!(int(&s, ball, "starts"), 1);
    assert!(int(&s, ball, "updates") > updates);
    assert!(s.state.physics.has_body(ball));
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn scripts_toggle_activation() {
    let src = r#"
        export var seen: bool = true
        export var hierarchy: bool = true
        export var ticks: int = 0
        fn on_update(dt: float) {
            ticks += 1
            let target = world.find("Target")
            let child = world.find("Child")
            if ticks == 1 {
                target.active = false
                seen = target.active
                hierarchy = child.active_in_hierarchy
            }
        }
    "#;
    let child_src = r#"
        export var updates: int = 0
        fn on_update(dt: float) { updates += 1 }
    "#;
    let mut child = EntityId::INVALID;
    let scene = scene_with(|w| {
        scripted(w, "Controller", "ctrl.spk");
        let target = w.spawn_named("Target");
        child = scripted(w, "Child", "child.spk");
        w.set_parent(child, Some(target)).unwrap();
    });
    let mut s = sim(&scene, &[("ctrl.spk", src), ("child.spk", child_src)]);
    s.step_frames(5, DT);
    let ctrl = s.state.world.find_by_name("Controller").unwrap();
    assert_eq!(export(&s, ctrl, "seen"), Value::Bool(false));
    assert_eq!(export(&s, ctrl, "hierarchy"), Value::Bool(false));
    // Deactivated by an earlier script in the same frame: skipped already.
    assert_eq!(int(&s, child, "updates"), 0);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn save_games_round_trip_through_scripts() {
    let writer = r#"
        export var ok: bool = false
        fn on_start() {
            save.set_int("coins", 42)
            save.set_float("time", 61.25)
            save.set_bool("door_open", true)
            save.set_str("name", "Ada")
            save.set_vec2("aim", vec2(0.5, -0.5))
            save.set_vec3("checkpoint", vec3(1, 2, 3))
            // Two commits in one frame: the last one wins.
            save.commit("slot1")
            save.set_int("coins", 43)
            ok = save.commit("slot1")
            prefs.set_float("volume", 0.25)
            prefs.save()
        }
    "#;
    let reader = r#"
        export var loaded: bool = false
        export var coins: int = 0
        export var best: float = 0.0
        export var door: bool = false
        export var name: str = ""
        export var aim: vec2 = vec2(0, 0)
        export var checkpoint: vec3 = vec3(0, 0, 0)
        export var volume: float = 0.0
        export var missing: int = 0
        export var slots: int = 0
        export var exists: bool = false
        export var corrupt_loaded: bool = true
        fn on_start() {
            loaded = save.load("slot1")
            coins = save.get_int("coins", 0)
            best = save.get_float("time", 0.0)
            door = save.get_bool("door_open", false)
            name = save.get_str("name", "")
            aim = save.get_vec2("aim", vec2(0, 0))
            checkpoint = save.get_vec3("checkpoint", vec3(0, 0, 0))
            missing = save.get_int("nope", -1)
            volume = prefs.get_float("volume", 1.0)
            slots = save.list().len()
            exists = save.exists("slot1")
            corrupt_loaded = save.load("broken")
        }
    "#;
    let backend = MemorySaveBackend::new();
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Writer", "writer.spk"));
    let mut s = sim(&scene, &[("writer.spk", writer)]);
    s.set_save_backend(Arc::new(backend.clone()));
    s.step_frames(2, DT);
    assert_eq!(export(&s, id, "ok"), Value::Bool(true));
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    drop(s);

    // A corrupt slot written by something else.
    backend
        .write(StoreKind::Saves, "broken", b"EMBERSAVE 2 0 3\n{}")
        .unwrap();

    // A fresh run with the same storage (as after restarting the game).
    let scene = scene_with(|w| id = scripted(w, "Reader", "reader.spk"));
    let mut s = sim(&scene, &[("reader.spk", reader)]);
    s.set_save_backend(Arc::new(backend.clone()));
    s.step_frames(2, DT);
    assert!(
        !errors(&s).iter().any(|e| e.contains("error:")),
        "{:?}",
        errors(&s)
    );
    assert_eq!(export(&s, id, "loaded"), Value::Bool(true));
    assert_eq!(int(&s, id, "coins"), 43);
    assert_eq!(export(&s, id, "best"), Value::Float(61.25));
    assert_eq!(export(&s, id, "door"), Value::Bool(true));
    assert_eq!(export(&s, id, "name"), Value::str("Ada"));
    assert_eq!(export(&s, id, "aim"), Value::Vec2(Vec2::new(0.5, -0.5)));
    assert_eq!(
        export(&s, id, "checkpoint"),
        Value::Vec3(Vec3::new(1.0, 2.0, 3.0))
    );
    assert_eq!(int(&s, id, "missing"), -1);
    assert_eq!(export(&s, id, "volume"), Value::Float(0.25));
    assert_eq!(int(&s, id, "slots"), 2);
    assert_eq!(export(&s, id, "exists"), Value::Bool(true));
    // Corrupt save: false plus a logged reason, never a crash.
    assert_eq!(export(&s, id, "corrupt_loaded"), Value::Bool(false));
    let errs = errors(&s).join("\n");
    assert!(errs.contains("save.load(\"broken\") failed"), "{errs}");
    // The failed load left the loaded document intact.
    assert_eq!(
        s.state.saves.data.get("coins"),
        Some(&ember_runtime::core::save::SaveValue::Int(43))
    );
}

#[test]
fn hostile_save_input_is_a_script_error() {
    let src = r#"
        export var step: int = 0
        fn on_update(dt: float) {
            step += 1
            if step == 1 { save.commit("../../etc/passwd") }
            if step == 2 { save.load("CON") }
            if step == 3 { save.set_float("x", 0.0 / 0.0) }
        }
    "#;
    let scene = scene_with(|w| {
        scripted(w, "Bad", "bad.spk");
    });
    let mut s = sim(&scene, &[("bad.spk", src)]);
    s.step_frames(5, DT);
    let errs = errors(&s).join("\n");
    assert!(
        errs.contains("invalid save slot name `../../etc/passwd`"),
        "{errs}"
    );
    assert!(errs.contains("invalid save slot name `CON`"), "{errs}");
    assert!(errs.contains("not finite"), "{errs}");
    assert!(s.state.saves.list().unwrap().is_empty());
}

#[test]
fn real_time_runs_while_paused() {
    let src = r#"
        export var real: float = 0.0
        export var scaled: float = 0.0
        fn on_update(dt: float) {
            real += time.unscaled_delta()
            scaled += time.delta()
        }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Clock", "clock.spk"));
    let mut s = sim(&scene, &[("clock.spk", src)]);
    s.state.time.time_scale = 0.0;
    s.step_frames(30, 0.02);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    let real = export(&s, id, "real").as_float().unwrap();
    assert!((real - 0.6).abs() < 1e-9, "{real}");
    assert_eq!(export(&s, id, "scaled"), Value::Float(0.0));
    assert!((s.state.time.unscaled_elapsed - 0.6).abs() < 1e-9);
}

#[test]
fn display_settings_are_validated_and_recorded() {
    let src = r#"
        export var step: int = 0
        export var mode: str = ""
        export var size: vec2 = vec2(0, 0)
        export var scale: float = 0.0
        export var hud: vec2 = vec2(0, 0)
        fn on_update(dt: float) {
            step += 1
            if step == 1 {
                display.set_fullscreen("exclusive")
                display.set_size(1920, 1080)
                display.set_vsync(false)
                display.set_cursor_visible(false)
                mode = display.fullscreen()
                size = display.size()
                scale = ui.scale_factor()
                hud = ui.screen_size()
            }
            if step == 2 { display.set_size(10, 10) }
            if step == 3 { display.set_fullscreen("maximized") }
        }
    "#;
    let mut id = EntityId::INVALID;
    let scene = scene_with(|w| id = scripted(w, "Menu", "menu.spk"));
    let mut s = sim(&scene, &[("menu.spk", src)]);
    // A HiDPI host: 2560x1440 physical pixels at scale 2.
    s.state.scale_factor = 2.0;
    s.state.screen_size = Vec2::new(1280.0, 720.0);
    s.frame(DT);
    assert_eq!(export(&s, id, "mode"), Value::str("exclusive"));
    assert_eq!(
        export(&s, id, "size"),
        Value::Vec2(Vec2::new(1920.0, 1080.0))
    );
    assert_eq!(export(&s, id, "scale"), Value::Float(2.0));
    assert_eq!(export(&s, id, "hud"), Value::Vec2(Vec2::new(1280.0, 720.0)));
    let changes = s.state.window.take_changes();
    assert_eq!(changes.fullscreen, Some(FullscreenMode::Exclusive));
    assert_eq!(changes.size, Some((1920, 1080)));
    assert_eq!(changes.vsync, Some(false));
    assert_eq!(changes.cursor_visible, Some(false));
    s.step_frames(2, DT);
    let errs = errors(&s).join("\n");
    assert!(errs.contains("window size must be between"), "{errs}");
    assert!(
        errs.contains("unknown fullscreen mode `maximized`"),
        "{errs}"
    );
    assert!(
        s.state.window.take_changes().is_empty(),
        "rejected requests change nothing"
    );
}

/// Scripts list the scene's lighting scenarios and switch between them: the scenario's
/// environment and lights take over in the running game; an unknown name is an error
/// that names the ones there are.
#[test]
fn scripts_switch_lighting_scenarios() {
    use ember_runtime::core::DirectionalLight;
    let src = r#"
        export var before: str = ""
        export var count: int = 0
        export var after: str = ""
        fn on_start() {
            before = env.lighting_scenario()
            count = env.lighting_scenarios().len()
            env.set_lighting_scenario("Day")
            after = env.lighting_scenario()
        }
        fn on_update(dt: float) {
            env.set_lighting_scenario("Noon")
        }
    "#;
    let mut w = World::new();
    let id = scripted(&mut w, "Director", "director.spk");
    let sun = w.spawn_named("Sun");
    w.insert(sun, DirectionalLight::default()).unwrap();
    let mut settings = SceneSettings::default();
    let env = settings.environment.clone();
    settings.lighting_scenarios.add("Day", &w, &env).unwrap();
    settings.lighting_scenarios.add("Night", &w, &env).unwrap();
    // The night (active): dim sun, higher exposure; the scene is saved showing it.
    w.get_mut::<DirectionalLight>(sun).unwrap().intensity = 0.05;
    settings.environment.exposure_ev = 3.0;
    let scene = SceneFile::from_world(&w, "Test", settings);
    let mut s = sim(&scene, &[("director.spk", src)]);
    s.step_frames(2, DT);
    assert_eq!(export(&s, id, "before"), Value::str("Night"));
    assert_eq!(int(&s, id, "count"), 2);
    assert_eq!(export(&s, id, "after"), Value::str("Day"));
    assert_eq!(
        s.state
            .world
            .get::<DirectionalLight>(sun)
            .unwrap()
            .intensity,
        3.0
    );
    assert_eq!(
        s.state.settings.environment.exposure_ev,
        SceneSettings::default().environment.exposure_ev
    );
    let errs = errors(&s).join("\n");
    assert!(
        errs.contains("no lighting scenario named `Noon` (the scene has: Day, Night)"),
        "{errs}"
    );
}
