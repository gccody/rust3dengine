//! Behavioural tests of the animation system: Spark bindings, events, crossfades, root
//! motion, morph weights, determinism, hot reload and robustness against destroyed entities
//! and bad input. Models are generated in memory by `ember_renderer::samples`.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Mat4, Quat, Vec3};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    AnimationEvent, Animator, EntityId, MorphWeights, Script, Skin, Transform, World,
};
use ember_runtime::ember_animation::{Easing, joint_palette};
use ember_runtime::render::{instantiate_model, load_model_nodes};
use ember_runtime::renderer::samples;
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;
const ARM: &str = "models/arm.glb";
const CUBE: &str = "models/cube.glb";

/// An in-memory project with the sample models and the given scripts.
fn assets(scripts: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    w.add(ARM, samples::rigged_arm_glb().unwrap()).unwrap();
    w.add(CUBE, samples::morph_cube_glb().unwrap()).unwrap();
    for (p, text) in scripts {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

/// A scene with the rigged arm instantiated (root named "Arm") and an optional script on
/// the root. Returns the scene and the arm's root id.
fn arm_scene(
    assets: &Arc<dyn AssetSource>,
    script: Option<&str>,
    configure: impl FnOnce(&mut Animator),
) -> (SceneFile, EntityId) {
    let mut w = World::new();
    let layout = load_model_nodes(assets.as_ref(), ARM).unwrap();
    let root = instantiate_model(&mut w, &layout, ARM, "Arm");
    let mut animator = (*w.get::<Animator>(root).unwrap()).clone();
    configure(&mut animator);
    w.insert(root, animator).unwrap();
    if let Some(path) = script {
        w.insert(root, Script::new(path)).unwrap();
    }
    (
        SceneFile::from_world(&w, "Anim", SceneSettings::default()),
        root,
    )
}

fn sim(scene: &SceneFile, assets: Arc<dyn AssetSource>) -> Simulation {
    let mut s = Simulation::new(
        scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.start();
    s
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect()
}

fn export(sim: &Simulation, id: EntityId, name: &str) -> Value {
    sim.state
        .script_export(id, name)
        .unwrap_or_else(|| panic!("no export {name}; errors: {:?}", errors(sim)))
}

fn node(sim: &Simulation, root: EntityId, index: usize) -> EntityId {
    sim.state.world.get::<Animator>(root).unwrap().nodes[index]
}

fn rotation(sim: &Simulation, id: EntityId) -> Quat {
    sim.state.world.get::<Transform>(id).unwrap().rotation
}

const BONE1: usize = 1;
const BONE0: usize = 2;

#[test]
fn autoplay_poses_the_hierarchy_after_on_update() {
    let assets = assets(&[]);
    let (scene, root) = arm_scene(&assets, None, |a| a.autoplay = "wave".into());
    let mut s = sim(&scene, assets);
    // Half of the first second of "wave": Bone1 at 22.5°.
    s.step_frames(30, DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    let bone1 = node(&s, root, BONE1);
    let expected = Quat::from_rotation_z(22.5f32.to_radians());
    assert!(rotation(&s, bone1).dot(expected).abs() > 0.9999);
    // Global transforms were refreshed after the pose was applied.
    let tip = node(&s, root, 0);
    let g = s.state.world.global_transform(tip).translation();
    let local = Quat::from_rotation_z(22.5f32.to_radians());
    let expected_tip = Vec3::Y + local * (Vec3::Y + local * Vec3::ZERO);
    assert!(g.abs_diff_eq(expected_tip, 1e-3), "{g} vs {expected_tip}");
}

const CONTROLLER: &str = r#"
export var events: int = 0
export var peaks: int = 0
export var starts: int = 0
export var clips: int = 0
export var length: float = 0.0
export var playing: bool = false
export var current: str = ""
export var time_after_seek: float = -1.0
export var frames: int = 0

fn on_start() {
    clips = self.animation_clips().len()
    self.add_animation_event("wave", "start", 0.0)
    self.add_animation_event("wave", "peak", 1.0)
    self.add_animation_event("wave", "late", 1.5)
    self.play_animation("wave")
    length = self.animation_length()
    current = self.animation_clip()
}

fn on_update(dt: float) {
    frames += 1
    playing = self.animation_playing()
}

fn on_animation_event(name: str) {
    events += 1
    if name == "peak" {
        peaks += 1
    }
    if name == "start" {
        starts += 1
    }
}
"#;

#[test]
fn bindings_and_events_fire_exactly_once_per_crossing() {
    let assets = assets(&[("scripts/c.spk", CONTROLLER)]);
    let (scene, root) = arm_scene(&assets, Some("scripts/c.spk"), |_| {});
    let mut s = sim(&scene, assets.clone());
    s.step_frames(1, DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert_eq!(export(&s, root, "clips"), Value::Int(3));
    assert_eq!(export(&s, root, "length"), Value::Float(2.0));
    assert_eq!(export(&s, root, "current"), Value::str("wave"));
    assert_eq!(export(&s, root, "playing"), Value::Bool(true));
    assert_eq!(
        export(&s, root, "starts"),
        Value::Int(1),
        "the marker at 0 fires"
    );
    // 4 s at 60 fps: two full loops. Every marker of every loop fires once.
    s.step_frames(239, DT);
    let events = export(&s, root, "events").as_int().unwrap();
    let peaks = export(&s, root, "peaks").as_int().unwrap();
    assert_eq!(peaks, 2);
    assert!((6..=7).contains(&events), "{events}");

    // The same 4 s in huge steps (each crossing several markers) fire the same events.
    let (scene, root) = arm_scene(&assets, Some("scripts/c.spk"), |_| {});
    let mut coarse = sim(&scene, assets.clone());
    // Allow frame deltas longer than the default 0.25 s clamp.
    coarse.state.time.max_delta = 5.0;
    coarse.step_frames(1, DT);
    for _ in 0..3 {
        coarse.frame(1.3);
    }
    let peaks = export(&coarse, root, "peaks").as_int().unwrap();
    assert_eq!(peaks, 2, "1/60 + 3.9 s crosses the 1 s marker twice");
    let starts = export(&coarse, root, "starts").as_int().unwrap();
    assert_eq!(starts, 2, "time 0 and time 2");
}

#[test]
fn crossfades_layers_and_seeking() {
    let src = r#"
export var mid_time: float = 0.0
export var after_seek: float = 0.0
export var speed: float = 0.0
fn on_start() {
    self.play_animation("wave")
}
fn on_update(dt: float) {
    if time.frame() == 30 {
        self.crossfade_animation("bend", 0.5)
    }
    if time.frame() == 60 {
        mid_time = self.animation_time
        self.animation_time = 0.25
        after_seek = self.animation_time
        self.animation_speed = 2.0
        speed = self.animation_speed
        self.play_animation_layer(1, "wave", true, 0.0)
        self.set_animation_layer(1, 0.5, true)
    }
    if time.frame() == 90 {
        self.stop_animation_layer(1, 0.0)
        self.stop_animation()
    }
}
"#;
    let assets = assets(&[("scripts/x.spk", src)]);
    let (scene, root) = arm_scene(&assets, Some("scripts/x.spk"), |_| {});
    let mut s = sim(&scene, assets);
    s.step_frames(45, DT);
    // Mid crossfade: two clips on the base layer whose weights sum to one.
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    let base = &snap.layers[0];
    assert!(base.fading);
    assert_eq!(base.clips.len(), 2);
    let total: f32 = base.clips.iter().map(|c| c.weight).sum();
    assert!((total - 1.0).abs() < 1e-4, "{total}");
    assert_eq!(base.clips[1].clip, "bend");
    s.step_frames(20, DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    assert_eq!(snap.layers.len(), 2);
    assert_eq!(snap.layers[1].mode, "additive");
    assert_eq!(snap.layers[1].weight, 0.5);
    assert_eq!(export(&s, root, "after_seek"), Value::Float(0.25));
    assert_eq!(export(&s, root, "speed"), Value::Float(2.0));
    assert_eq!(s.state.world.get::<Animator>(root).unwrap().speed, 2.0);
    s.step_frames(30, DT);
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    assert!(!snap.playing);
    assert!(snap.layers.iter().all(|l| l.clips.is_empty()));
}

#[test]
fn blend_spaces_play_by_name_in_phase_and_fire_member_events() {
    let src = r#"
export var peaks: int = 0
export var weight: float = 0.0
export var current: str = ""
export var length: float = 0.0
fn on_start() {
    // "wave" lasts 2 s, "bend" 1 s.
    self.define_blend_space("mix", ["wave", "bend"], [vec2(0, 0), vec2(1, 0)])
    self.add_animation_event("wave", "peak", 1.0)
    self.play_animation("mix")
    current = self.animation_clip()
    length = self.animation_length()
}
fn on_update(dt: float) {
    if time.frame() == 150 {
        self.set_blend_position("mix", vec2(0.5, 0.0))
        weight = self.blend_weight("mix", "bend")
    }
}
fn on_animation_event(name: str) {
    if name == "peak" {
        peaks += 1
    }
}
"#;
    let assets = assets(&[("scripts/b.spk", src)]);
    let (scene, root) = arm_scene(&assets, Some("scripts/b.spk"), |_| {});
    let mut s = sim(&scene, assets);
    // Only "wave" weighs at (0, 0): the phase cycles every 2 s and its marker fires.
    s.step_frames(90, DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert_eq!(export(&s, root, "current"), Value::str("mix"));
    assert_eq!(export(&s, root, "length"), Value::Float(1.0));
    assert_eq!(export(&s, root, "peaks").as_int(), Some(1));
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    let phase = snap.layers[0].clips[0].time;
    assert!((phase - 0.75).abs() < 0.01, "1.5 s of a 2 s cycle: {phase}");
    // Half-and-half: the cycle lasts 1.5 s, the bone pose mixes both clips.
    s.step_frames(60, DT);
    assert_eq!(export(&s, root, "weight"), Value::Float(0.5));
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    let before = snap.layers[0].clips[0].time;
    s.step_frames(45, DT);
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    let advanced = (snap.layers[0].clips[0].time - before).rem_euclid(1.0);
    assert!(
        (advanced - 0.5).abs() < 0.02,
        "0.75 s of a 1.5 s cycle: {advanced}"
    );
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn blend_space_errors_name_the_problem() {
    let cases = [
        (
            r#"self.define_blend_space("wave", ["bend"], [vec2(0, 0)])"#,
            "is a clip of the model",
        ),
        (
            r#"self.define_blend_space("b", ["wave", "bend"], [vec2(0, 0)])"#,
            "2 clips but 1 positions",
        ),
        (
            r#"self.define_blend_space("b", ["wave", "nope"], [vec2(0, 0), vec2(1, 0)])"#,
            "unknown animation clip `nope`",
        ),
        (
            r#"self.define_blend_space("b", ["wave", "bend"], [vec2(0, 0), vec2(0, 0)])"#,
            "are the same",
        ),
        (
            r#"self.set_blend_position("b", vec2(1, 0))"#,
            "no blend space `b`",
        ),
        (r#"self.play_animation("b")"#, "unknown animation clip `b`"),
    ];
    for (call, expected) in cases {
        let src = format!("fn on_start() {{\n    {call}\n}}\n");
        let assets = assets(&[("scripts/e.spk", &src)]);
        let (scene, _) = arm_scene(&assets, Some("scripts/e.spk"), |_| {});
        let mut s = sim(&scene, assets);
        s.step_frames(1, DT);
        let errs = errors(&s);
        assert!(
            errs.iter().any(|e| e.contains(expected)),
            "{call}: expected `{expected}` in {errs:?}"
        );
    }
}

#[test]
fn determinism_under_fixed_steps() {
    let assets = assets(&[("scripts/c.spk", CONTROLLER)]);
    let run = || {
        let (scene, root) = arm_scene(&assets, Some("scripts/c.spk"), |a| {
            a.root_motion = true;
        });
        let mut s = sim(&scene, assets.clone());
        let mut trace = Vec::new();
        for frame in 0..200 {
            if frame == 70 {
                ember_runtime::animation::seek(&mut s.state, root, "walk", 0.3).unwrap();
            }
            s.step_frames(1, DT);
            for i in 0..5 {
                let t = *s.state.world.get::<Transform>(node(&s, root, i)).unwrap();
                trace.push(t);
            }
            trace.push(*s.state.world.get::<Transform>(root).unwrap());
        }
        trace
    };
    let a = run();
    let b = run();
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(x.translation.to_array(), y.translation.to_array());
        assert_eq!(x.rotation.to_array(), y.rotation.to_array());
        assert_eq!(x.scale.to_array(), y.scale.to_array());
    }
}

#[test]
fn root_motion_moves_the_animator_entity() {
    let assets = assets(&[]);
    let (scene, root) = arm_scene(&assets, None, |a| {
        a.autoplay = "walk".into();
        a.root_motion = true;
    });
    let mut s = sim(&scene, assets.clone());
    let start = s.state.world.get::<Transform>(root).unwrap().translation;
    // Three loops of the 1 s walk clip (2 units of travel along +Z each).
    s.step_frames(180, DT);
    let moved = s.state.world.get::<Transform>(root).unwrap().translation - start;
    assert!(moved.abs_diff_eq(Vec3::new(0.0, 0.0, 6.0), 0.05), "{moved}");
    // The root bone keeps its horizontal position; its vertical bob still plays.
    let bone0 = *s
        .state
        .world
        .get::<Transform>(node(&s, root, BONE0))
        .unwrap();
    assert_eq!((bone0.translation.x, bone0.translation.z), (0.0, 0.0));

    // Without root motion the bone itself travels and the entity stays put.
    let (scene, root) = arm_scene(&assets, None, |a| a.autoplay = "walk".into());
    let mut s = sim(&scene, assets);
    s.step_frames(30, DT);
    assert_eq!(
        s.state.world.get::<Transform>(root).unwrap().translation,
        start
    );
    let bone0 = *s
        .state
        .world
        .get::<Transform>(node(&s, root, BONE0))
        .unwrap();
    assert!(bone0.translation.z > 0.9);
}

#[test]
fn scripts_configure_manual_root_motion() {
    let src = r#"
export var travelled: vec3 = vec3(0, 0, 0)
export var yaw: bool = false
export var manual: bool = false
export var node: str = ""
fn on_start() {
    self.root_motion = true
    self.root_motion_manual = true
    self.root_motion_rotation = true
    self.set_root_motion_node("Bone0")
    yaw = self.root_motion_rotation
    manual = self.root_motion_manual
    node = self.root_motion_node()
    self.play_animation("walk")
}
fn on_late_update(dt: float) {
    travelled = travelled + self.root_motion_delta()
}
"#;
    let assets = assets(&[("scripts/m.spk", src)]);
    let (scene, root) = arm_scene(&assets, Some("scripts/m.spk"), |_| {});
    let mut s = sim(&scene, assets.clone());
    let start = s.state.world.get::<Transform>(root).unwrap().translation;
    s.step_frames(180, DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert_eq!(export(&s, root, "yaw"), Value::Bool(true));
    assert_eq!(export(&s, root, "manual"), Value::Bool(true));
    assert_eq!(export(&s, root, "node"), Value::str("Bone0"));
    // Manual: the motion is reported (three 2-unit loops) but the entity stays put.
    let Value::Vec3(travelled) = export(&s, root, "travelled") else {
        panic!("vec3");
    };
    assert!(
        travelled.abs_diff_eq(Vec3::new(0.0, 0.0, 6.0), 0.1),
        "{travelled}"
    );
    assert_eq!(
        s.state.world.get::<Transform>(root).unwrap().translation,
        start
    );
    let animator = s.state.world.get::<Animator>(root).unwrap().clone();
    assert_eq!(animator.root_node, Some(BONE0));

    // Unknown nodes are errors naming the model's nodes; "" restores the default.
    let src = r#"
fn on_start() {
    self.set_root_motion_node("")
    self.set_root_motion_node("Tail")
}
"#;
    let assets = self::assets(&[("scripts/n.spk", src)]);
    let (scene, root) = arm_scene(&assets, Some("scripts/n.spk"), |a| a.root_node = Some(1));
    let mut s = sim(&scene, assets);
    s.step_frames(1, DT);
    let errs = errors(&s);
    assert!(
        errs.iter()
            .any(|e| e.contains("no node `Tail`") && e.contains("Bone0")),
        "{errs:?}"
    );
    assert_eq!(s.state.world.get::<Animator>(root).unwrap().root_node, None);
}

#[test]
fn morph_weight_channels_and_bindings() {
    let src = r#"
export var read_back: float = -1.0
fn on_start() {
    let cube = self.children()[0]
    cube.set_morph_weight(1, 0.75)
    read_back = cube.morph_weight(1)
}
"#;
    let assets = assets(&[("scripts/m.spk", src)]);
    let mut w = World::new();
    let layout = load_model_nodes(assets.as_ref(), CUBE).unwrap();
    let root = instantiate_model(&mut w, &layout, CUBE, "Cube");
    w.insert(root, Script::new("scripts/m.spk")).unwrap();
    let scene = SceneFile::from_world(&w, "Morph", SceneSettings::default());
    let mut s = sim(&scene, assets.clone());
    s.step_frames(1, DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert_eq!(export(&s, root, "read_back"), Value::Float(0.75));
    // Setting one weight keeps the asset's defaults for the others.
    let cube = s.state.world.children(root)[0];
    assert_eq!(
        s.state.world.get::<MorphWeights>(cube).unwrap().0,
        vec![0.0, 0.75]
    );
    // The "pulse" clip animates both weights: at 0.25 s they are halfway to (1, 0.5).
    ember_runtime::animation::seek(&mut s.state, root, "pulse", 0.25).unwrap();
    let cube = s.state.world.children(root)[0];
    let weights = s.state.world.get::<MorphWeights>(cube).unwrap().0.clone();
    assert!(
        (weights[0] - 0.5).abs() < 1e-5 && (weights[1] - 0.25).abs() < 1e-5,
        "{weights:?}"
    );
}

#[test]
fn set_morph_weight_keeps_the_asset_defaults() {
    use ember_runtime::renderer::glb::{GlbBuilder, GlbNode, PrimitiveAttributes};
    let mut b = GlbBuilder::new();
    let mesh = b.add_mesh(
        "M",
        &[(
            &samples::morph_cube_mesh(),
            None,
            PrimitiveAttributes::default(),
        )],
    );
    b.add_node(GlbNode {
        name: "Shape".into(),
        mesh: Some(mesh),
        weights: vec![0.3, 0.7],
        ..GlbNode::default()
    });
    let src = r#"
export var before: float = 0.0
export var other: float = 0.0
fn on_start() {
    let shape = world.find("Shape")
    before = shape.morph_weight(0)
    shape.set_morph_weight(1, 0.5)
    other = shape.morph_weight(0)
}
"#;
    let mut w = PakWriter::new();
    w.add("models/w.glb", b.to_glb().unwrap()).unwrap();
    w.add("scripts/w.spk", src.as_bytes().to_vec()).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
    let mut world = World::new();
    let layout = load_model_nodes(assets.as_ref(), "models/w.glb").unwrap();
    let root = instantiate_model(&mut world, &layout, "models/w.glb", "W");
    world.insert(root, Script::new("scripts/w.spk")).unwrap();
    let scene = SceneFile::from_world(&world, "W", SceneSettings::default());
    let mut s = sim(&scene, assets);
    s.step_frames(1, DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    let near = |v: Value, x: f64| (v.as_float().unwrap() - x).abs() < 1e-6;
    assert!(near(export(&s, root, "before"), 0.3));
    assert!(near(export(&s, root, "other"), 0.3));
    let shape = s.state.world.find_by_name("Shape").unwrap();
    assert_eq!(
        s.state.world.get::<MorphWeights>(shape).unwrap().0,
        vec![0.3, 0.5]
    );
}

#[test]
fn hot_reload_keeps_animation_state() {
    let v1 = "export var n: int = 0\nfn on_start() { self.play_animation(\"wave\") }\nfn on_update(dt: float) { n += 1 }\n";
    let v2 = "export var n: int = 0\nfn on_start() { self.play_animation(\"wave\") }\nfn on_update(dt: float) { n += 2 }\n";
    let assets = assets(&[("scripts/h.spk", v1)]);
    let (scene, root) = arm_scene(&assets, Some("scripts/h.spk"), |_| {});
    let mut s = sim(&scene, assets);
    s.step_frames(45, DT);
    let before = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    s.hot_reload("scripts/h.spk", v2).unwrap();
    let after = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    assert_eq!(before, after, "reloading a script does not touch playback");
    s.step_frames(15, DT);
    let later = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    let t = later.layers[0].clips[0].time;
    assert!((t - 1.0).abs() < 1e-3, "time kept running: {t}");
    assert_eq!(export(&s, root, "n"), Value::Int(45 + 30));
}

#[test]
fn destroying_joints_and_bound_nodes_mid_animation_is_safe() {
    let src = r#"
fn on_start() { self.play_animation("wave") }
fn on_update(dt: float) {
    if time.frame() == 10 {
        world.destroy(world.find("Bone2"))
    }
    if time.frame() == 20 {
        world.destroy(world.find("Bone1"))
    }
}
"#;
    let assets = assets(&[("scripts/d.spk", src)]);
    let (scene, root) = arm_scene(&assets, Some("scripts/d.spk"), |_| {});
    let mut s = sim(&scene, assets);
    s.step_frames(60, DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert!(s.state.world.find_by_name("Bone1").is_none());
    let mesh = node(&s, root, 3);
    let joints = s.state.world.get::<Skin>(mesh).unwrap().joints.clone();
    assert!(!s.state.world.contains(joints[1]) && !s.state.world.contains(joints[2]));
    // The joint palette falls back to the bind pose for the missing joints.
    let worlds: Vec<Option<Mat4>> = joints
        .iter()
        .map(|j| {
            s.state
                .world
                .contains(*j)
                .then(|| s.state.world.global_transform(*j).matrix())
        })
        .collect();
    let mut palette = Vec::new();
    joint_palette(
        &s.state.world.global_transform(mesh).matrix(),
        &worlds,
        &[Mat4::IDENTITY; 3],
        &mut palette,
    );
    assert_eq!(palette[2], Mat4::IDENTITY);
    // Destroying the animator itself drops its state.
    s.destroy_now(root);
    s.step_frames(2, DT);
    assert_eq!(s.state.animation.active_count(), 0);
}

#[test]
fn bad_input_is_reported_never_a_panic() {
    let src = r#"
fn on_start() {
    self.play_animation("does_not_exist")
}
"#;
    let assets = assets(&[
        ("scripts/bad.spk", src),
        (
            "scripts/nan.spk",
            "fn on_start() { self.crossfade_animation(\"wave\", 0.0 / 0.0) }\n",
        ),
        (
            "scripts/layer.spk",
            "fn on_start() { self.play_animation_layer(99, \"wave\", true, 0.0) }\n",
        ),
        (
            "scripts/plain.spk",
            "fn on_start() { self.play_animation(\"wave\") }\n",
        ),
        (
            "scripts/tween.spk",
            "fn on_start() { let x = tween.ease(\"wobble\", 0.5) }\n",
        ),
    ]);
    for (script, expected) in [
        ("scripts/bad.spk", "available: wave, bend, walk"),
        ("scripts/nan.spk", "must be finite"),
        ("scripts/layer.spk", "layer must be in"),
        ("scripts/tween.spk", "unknown easing"),
    ] {
        let (scene, _) = arm_scene(&assets, Some(script), |_| {});
        let mut s = sim(&scene, assets.clone());
        s.step_frames(2, DT);
        let errs = errors(&s);
        assert!(
            errs.iter().any(|e| e.contains(expected)),
            "{script}: {errs:?}"
        );
    }
    // An entity without an animator, or with a broken source.
    let mut w = World::new();
    let plain = w.spawn_named("Plain");
    w.insert(plain, Script::new("scripts/plain.spk")).unwrap();
    let broken = w.spawn_named("Broken");
    w.insert(broken, Animator::new("models/missing.glb", vec![]))
        .unwrap();
    w.insert(broken, Script::new("scripts/plain.spk")).unwrap();
    let autoplay = w.spawn_named("Autoplay");
    let mut a = Animator::new(ARM, vec![]);
    a.autoplay = "nope".into();
    a.events.push(AnimationEvent {
        clip: "wave".into(),
        name: "x".into(),
        time: f32::NAN,
    });
    w.insert(autoplay, a).unwrap();
    let scene = SceneFile::from_world(&w, "Bad", SceneSettings::default());
    let mut s = sim(&scene, assets);
    s.step_frames(5, DT);
    let messages: Vec<String> = s.state.log.entries().map(|e| e.message.clone()).collect();
    assert!(
        messages.iter().any(|m| m.contains("has no animator")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("missing.glb")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("autoplay unknown")),
        "{messages:?}"
    );
    // Errors are reported once, not every frame.
    let missing = messages
        .iter()
        .filter(|m| m.contains("models/missing.glb:"))
        .count();
    assert_eq!(missing, 1, "{messages:?}");
}

#[test]
fn tween_helpers() {
    let src = r#"
export var a: float = 0.0
export var b: float = 0.0
export var c: vec3 = vec3(0, 0, 0)
export var d: float = 0.0
export var n: int = 0
fn on_start() {
    a = tween.ease("quad_in", 0.5)
    b = tween.float(10.0, 20.0, 0.5, "linear")
    c = tween.vec3(vec3(0, 0, 0), vec3(2, 4, 6), 1.0, "bounce_out")
    let q = tween.quat(quat.identity(), quat.from_axis_angle(vec3(0, 1, 0), 1.0), 0.5, "smoothstep")
    d = q.to_euler().y
    n = tween.easings().len()
}
"#;
    let assets = assets(&[("scripts/t.spk", src)]);
    let mut w = World::new();
    let id = w.spawn_named("T");
    w.insert(id, Script::new("scripts/t.spk")).unwrap();
    let scene = SceneFile::from_world(&w, "Tween", SceneSettings::default());
    let mut s = sim(&scene, assets);
    s.step_frames(1, DT);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    assert_eq!(export(&s, id, "a"), Value::Float(0.25));
    assert_eq!(export(&s, id, "b"), Value::Float(15.0));
    assert_eq!(export(&s, id, "c"), Value::Vec3(Vec3::new(2.0, 4.0, 6.0)));
    let d = export(&s, id, "d").as_float().unwrap();
    assert!((d - 0.5).abs() < 1e-5, "{d}");
    assert_eq!(export(&s, id, "n"), Value::Int(Easing::ALL.len() as i64));
}

#[test]
fn scene_round_trip_keeps_animation_components() {
    let assets = assets(&[]);
    let (scene, root) = arm_scene(&assets, None, |a| {
        a.autoplay = "wave".into();
        a.events.push(AnimationEvent {
            clip: "wave".into(),
            name: "peak".into(),
            time: 1.0,
        });
    });
    let text = scene.to_ron().unwrap();
    let back = SceneFile::from_ron(&text).unwrap();
    let w = back.to_world().unwrap();
    let a = w.get::<Animator>(root).unwrap();
    assert_eq!(a.autoplay, "wave");
    assert_eq!(a.events.len(), 1);
    let mesh = a.nodes[3];
    assert_eq!(w.get::<Skin>(mesh).unwrap().joints.len(), 3);
}

/// The scene renderer builds palettes from the joint entities (GPU; skips without an
/// adapter): moving a joint entity bends the mesh, destroying one does not crash.
#[test]
fn scene_renderer_skins_meshes_from_joint_entities() {
    use ember_runtime::render::SceneRenderer;
    use ember_runtime::renderer::{CameraDesc, GpuContext, wgpu};
    let ctx = match GpuContext::new_headless() {
        Ok(ctx) => ctx,
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            return;
        }
    };
    let assets = assets(&[]);
    let mut world = World::new();
    let layout = load_model_nodes(assets.as_ref(), ARM).unwrap();
    let root = instantiate_model(&mut world, &layout, ARM, "Arm");
    let sun = world.spawn_named("Sun");
    world
        .insert(sun, ember_runtime::core::DirectionalLight::default())
        .unwrap();
    world.update_global_transforms();
    let mut settings = SceneSettings::default();
    settings.environment.show_skybox = false;
    settings.environment.clear_color = Vec3::ZERO;
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 1.5, 9.0),
        Vec3::new(0.0, 1.5, 0.0),
        0.8,
        0.1,
        100.0,
    );
    let (w, h) = (96u32, 96u32);
    let mut shoot = |world: &World| {
        renderer
            .render_to_rgba(
                &ctx,
                world,
                &settings,
                assets.as_ref(),
                camera,
                &[],
                &[],
                w,
                h,
            )
            .unwrap()
    };
    let pixel_luma = |img: &[u8], p: Vec3| {
        let clip = camera.projection(1.0) * camera.view * p.extend(1.0);
        let ndc = clip.truncate() / clip.w;
        let x = ((ndc.x * 0.5 + 0.5) * w as f32) as usize;
        let y = ((0.5 - ndc.y * 0.5) * h as f32) as usize;
        let i = (y * w as usize + x) * 4;
        u32::from(img[i]) + u32::from(img[i + 1]) + u32::from(img[i + 2])
    };
    let bind = shoot(&world);
    let upper = Vec3::new(0.0, 2.5, 0.2);
    let bent_spot = Vec3::new(-1.5, 1.0, 0.2);
    assert!(pixel_luma(&bind, upper) > 30, "arm drawn in its bind pose");
    assert!(pixel_luma(&bind, bent_spot) < 10);
    // Bend Bone1 by 90° through its entity transform only.
    let bone1 = world.get::<Animator>(root).unwrap().nodes[BONE1];
    world.get_mut::<Transform>(bone1).unwrap().rotation =
        Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    world.update_global_transforms();
    let bent = shoot(&world);
    assert!(pixel_luma(&bent, upper) < 10, "the forearm left");
    assert!(pixel_luma(&bent, bent_spot) > 30, "and points along -X");
    // Destroy the tip joint and the bent joint: rendering keeps working.
    world.despawn(bone1).unwrap();
    world.update_global_transforms();
    let broken = shoot(&world);
    assert_eq!(broken.len(), (w * h * 4) as usize);
    assert!(renderer.take_errors().is_empty());
}

/// Crowds take the parallel palette path (GPU; skips without an adapter): 80 arms drawn on
/// top of each other, every one bent through its own joint entity, show no arm left in its
/// bind pose, and unbending a single one brings it back.
#[test]
fn scene_renderer_poses_crowds_of_skins() {
    use ember_runtime::render::SceneRenderer;
    use ember_runtime::renderer::{CameraDesc, GpuContext, wgpu};
    let ctx = match GpuContext::new_headless() {
        Ok(ctx) => ctx,
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            return;
        }
    };
    let assets = assets(&[]);
    let mut world = World::new();
    let layout = load_model_nodes(assets.as_ref(), ARM).unwrap();
    let roots: Vec<_> = (0..80)
        .map(|i| instantiate_model(&mut world, &layout, ARM, &format!("Arm{i}")))
        .collect();
    let sun = world.spawn_named("Sun");
    world
        .insert(sun, ember_runtime::core::DirectionalLight::default())
        .unwrap();
    let bend = |world: &mut World, root, angle: f32| {
        let bone1 = world.get::<Animator>(root).unwrap().nodes[BONE1];
        world.get_mut::<Transform>(bone1).unwrap().rotation = Quat::from_rotation_z(angle);
    };
    for &root in &roots {
        bend(&mut world, root, std::f32::consts::FRAC_PI_2);
    }
    world.update_global_transforms();
    let mut settings = SceneSettings::default();
    settings.environment.show_skybox = false;
    settings.environment.clear_color = Vec3::ZERO;
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let camera = CameraDesc::look_at(
        Vec3::new(0.0, 1.5, 9.0),
        Vec3::new(0.0, 1.5, 0.0),
        0.8,
        0.1,
        100.0,
    );
    let (w, h) = (96u32, 96u32);
    let mut shoot = |world: &World| {
        renderer
            .render_to_rgba(
                &ctx,
                world,
                &settings,
                assets.as_ref(),
                camera,
                &[],
                &[],
                w,
                h,
            )
            .unwrap()
    };
    let pixel_luma = |img: &[u8], p: Vec3| {
        let clip = camera.projection(1.0) * camera.view * p.extend(1.0);
        let ndc = clip.truncate() / clip.w;
        let x = ((ndc.x * 0.5 + 0.5) * w as f32) as usize;
        let y = ((0.5 - ndc.y * 0.5) * h as f32) as usize;
        let i = (y * w as usize + x) * 4;
        u32::from(img[i]) + u32::from(img[i + 1]) + u32::from(img[i + 2])
    };
    let upper = Vec3::new(0.0, 2.5, 0.2);
    let bent_spot = Vec3::new(-1.5, 1.0, 0.2);
    let all_bent = shoot(&world);
    assert!(pixel_luma(&all_bent, upper) < 10, "no arm left upright");
    assert!(
        pixel_luma(&all_bent, bent_spot) > 30,
        "the arms point along -X"
    );
    // Any one of them, first, middle or last, straightens on its own.
    for &one in &[roots[0], roots[41], roots[79]] {
        bend(&mut world, one, 0.0);
        world.update_global_transforms();
        assert!(pixel_luma(&shoot(&world), upper) > 30, "arm {one} upright");
        bend(&mut world, one, std::f32::consts::FRAC_PI_2);
        world.update_global_transforms();
    }
    assert!(pixel_luma(&shoot(&world), upper) < 10);
    // The draws are cached between frames, their skinning is not: an arm whose `Skin` goes
    // away is drawn in its bind pose (upright), and bends again when it comes back.
    let skinned = world
        .descendants(roots[41])
        .into_iter()
        .find(|e| world.has::<Skin>(*e))
        .unwrap();
    let skin = world.remove::<Skin>(skinned).unwrap();
    assert!(
        pixel_luma(&shoot(&world), upper) > 30,
        "unskinned arm upright"
    );
    world.insert(skinned, skin).unwrap();
    assert!(pixel_luma(&shoot(&world), upper) < 10, "skinned again");
    // Fewer skins than last frame: the palettes shrink, the rest stay posed.
    for &root in &roots[..60] {
        world.despawn(root).unwrap();
    }
    let fewer = shoot(&world);
    assert!(pixel_luma(&fewer, upper) < 10);
    assert!(pixel_luma(&fewer, bent_spot) > 30);
    bend(&mut world, roots[79], 0.0);
    world.update_global_transforms();
    assert!(pixel_luma(&shoot(&world), upper) > 30, "last arm upright");
    // A joint replaced under its id (as an undone delete does) has a new ECS handle: the
    // one the renderer kept is refused and the joint looked up again.
    bend(&mut world, roots[79], std::f32::consts::FRAC_PI_2);
    world.update_global_transforms();
    assert!(pixel_luma(&shoot(&world), upper) < 10, "last arm bent");
    let bone1 = world.get::<Animator>(roots[79]).unwrap().nodes[BONE1];
    let (transform, parent) = (
        *world.get::<Transform>(bone1).unwrap(),
        world.parent(bone1).unwrap(),
    );
    world.despawn_one(bone1).unwrap();
    for i in 0..5 {
        world.spawn_named(format!("Filler{i}"));
    }
    world.spawn_with_id(bone1).unwrap();
    world
        .insert(
            bone1,
            Transform {
                rotation: Quat::IDENTITY,
                ..transform
            },
        )
        .unwrap();
    world.set_parent(bone1, Some(parent)).unwrap();
    world.update_global_transforms();
    assert!(
        pixel_luma(&shoot(&world), upper) > 30,
        "replaced joint upright"
    );
    assert!(renderer.take_errors().is_empty());
}

const MANNEQUIN: &str = "models/mannequin.glb";
const HERO: &str = "models/hero.glb";

/// A project with the two sample bipeds; the hero borrows the mannequin's animations with
/// `bone_map`.
fn biped_assets(bone_map: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    use ember_runtime::core::import_settings::{
        AnimationSource, ModelImportSettings, settings_text,
    };
    let settings = ModelImportSettings {
        animation_sources: vec![AnimationSource {
            model: MANNEQUIN.into(),
            clips: Vec::new(),
            bone_map: bone_map
                .iter()
                .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
                .collect(),
        }],
        ..ModelImportSettings::default()
    };
    let mut w = PakWriter::new();
    w.add(
        MANNEQUIN,
        samples::biped_glb(samples::BipedStyle::Mannequin).unwrap(),
    )
    .unwrap();
    w.add(HERO, samples::biped_glb(samples::BipedStyle::Hero).unwrap())
        .unwrap();
    w.add(
        &format!("{HERO}.import.ron"),
        settings_text("model import settings", &settings)
            .unwrap()
            .into_bytes(),
    )
    .unwrap();
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

/// A running scene with `model` placed and its animator set up by `configure`.
fn biped_sim(
    assets: &Arc<dyn AssetSource>,
    model: &str,
    configure: impl FnOnce(&mut Animator),
) -> (Simulation, EntityId) {
    let mut w = World::new();
    let layout = load_model_nodes(assets.as_ref(), model).unwrap();
    let root = instantiate_model(&mut w, &layout, model, "Biped");
    let mut animator = (*w
        .get::<Animator>(root)
        .expect("a model with borrowed animations gets an animator"))
    .clone();
    configure(&mut animator);
    w.insert(root, animator).unwrap();
    let scene = SceneFile::from_world(&w, "Bipeds", SceneSettings::default());
    (sim(&scene, assets.clone()), root)
}

/// World direction from bone `a` to bone `b` (rows of the biped bone table).
fn bone_direction(s: &Simulation, root: EntityId, a: usize, b: usize) -> Vec3 {
    let pos = |i| {
        s.state
            .world
            .global_transform(node(s, root, i))
            .translation()
    };
    (pos(b) - pos(a)).normalize()
}

#[test]
fn borrowed_animations_play_retargeted_on_a_differently_built_rig() {
    let assets = biped_assets(&[]);
    let library = ember_runtime::animation::load_library(assets.as_ref(), HERO).unwrap();
    // The hero keeps its own Wave; the mannequin's Walk is added, its Wave is skipped.
    assert_eq!(library.clip_names(), ["Wave", "Walk"]);
    assert_eq!(library.clip_origin(0), None);
    assert_eq!(library.clip_origin(1), Some(MANNEQUIN));
    assert_eq!(library.source_models(), [MANNEQUIN]);
    assert!(
        library
            .warnings()
            .iter()
            .any(|w| w.contains("`Wave` skipped")),
        "{:?}",
        library.warnings()
    );

    // Mid-stride, each leg bone of the hero points where the mannequin's does, although
    // the hero's bones have other axes, its root is turned and its legs are longer.
    let (mut hero, hero_root) = biped_sim(&assets, HERO, |a| a.autoplay = "Walk".into());
    let (mut mannequin, man_root) = biped_sim(&assets, MANNEQUIN, |a| a.autoplay = "Walk".into());
    for _ in 0..3 {
        hero.step_frames(10, DT);
        mannequin.step_frames(10, DT);
        for (a, b) in [(4, 5), (5, 6), (7, 8), (8, 9)] {
            let h = bone_direction(&hero, hero_root, a, b);
            let m = bone_direction(&mannequin, man_root, a, b);
            assert!(h.dot(m) > 0.999, "bones {a}->{b}: hero {h}, mannequin {m}");
        }
    }
    assert!(errors(&hero).is_empty(), "{:?}", errors(&hero));

    // Root motion covers ground in proportion to the legs: 1.2 units per loop on the
    // mannequin, 1.5 times that on the hero (whose hips sit under a turned root: the
    // motion is taken across the world's up, not the hips' parent's Y).
    let travel = |model: &str| {
        let (mut s, root) = biped_sim(&assets, model, |a| {
            a.autoplay = "Walk".into();
            a.root_motion = true;
        });
        let start = s.state.world.get::<Transform>(root).unwrap().translation;
        s.step_frames(120, DT);
        s.state.world.get::<Transform>(root).unwrap().translation - start
    };
    let man = travel(MANNEQUIN);
    let hero = travel(HERO);
    assert!(man.abs_diff_eq(Vec3::new(0.0, 0.0, 2.4), 0.05), "{man}");
    assert!(hero.abs_diff_eq(Vec3::new(0.0, 0.0, 3.6), 0.08), "{hero}");
}

#[test]
fn a_retarget_being_set_up_is_built_from_its_own_settings() {
    use ember_runtime::core::import_settings::AnimationSource;
    use ember_runtime::ember_animation::Property;
    // The saved settings leave the left thigh out; the library being set up does not see
    // them, nor the hero's own clips (its Wave does not hide the mannequin's).
    let assets = biped_assets(&[("thigh_l", "")]);
    let source = AnimationSource {
        model: MANNEQUIN.into(),
        ..AnimationSource::default()
    };
    let library =
        ember_runtime::animation::retargeted_library(assets.as_ref(), HERO, &source).unwrap();
    assert_eq!(library.clip_names(), ["Walk", "Wave"]);
    assert_eq!(library.clip_origin(1), Some(MANNEQUIN));
    let walk = &library.clips()[library.clip_index("Walk").unwrap()];
    assert!(
        walk.channel(4, Property::Rotation).is_some(),
        "the left thigh moves"
    );
    assert_eq!(library.node_parents().len(), library.node_count());
    assert_eq!(library.node_parents()[5], Some(4), "calf under thigh");
    assert!(library.default_root_motion_node().is_some());
    // Its own bone map applies.
    let only_right = AnimationSource {
        bone_map: [("thigh_l".to_string(), String::new())].into(),
        ..source.clone()
    };
    let library =
        ember_runtime::animation::retargeted_library(assets.as_ref(), HERO, &only_right).unwrap();
    let walk = &library.clips()[library.clip_index("Walk").unwrap()];
    assert!(walk.channel(4, Property::Rotation).is_none());
    // A model cannot be its own source.
    let own = AnimationSource {
        model: HERO.into(),
        ..AnimationSource::default()
    };
    assert!(ember_runtime::animation::retargeted_library(assets.as_ref(), HERO, &own).is_err());
}

#[test]
fn the_bone_map_overrides_matches_and_reports_bad_names() {
    use ember_runtime::core::import_settings::AnimationSource;
    // Unmatching the left thigh: the hero's left leg no longer follows the walk.
    let assets = biped_assets(&[("thigh_l", ""), ("tail", "mixamorig:Hips")]);
    let library = ember_runtime::animation::load_library(assets.as_ref(), HERO).unwrap();
    let walk = &library.clips()[library.clip_index("Walk").unwrap()];
    use ember_runtime::ember_animation::Property;
    assert!(walk.channel(4, Property::Rotation).is_none());
    assert!(walk.channel(7, Property::Rotation).is_some());
    assert!(
        library
            .warnings()
            .iter()
            .any(|w| w.contains("no bone `tail`")),
        "{:?}",
        library.warnings()
    );
    // The editor's report lists every bone with its match, and the source's bones.
    let report = ember_runtime::animation::retarget_report(
        assets.as_ref(),
        HERO,
        &AnimationSource {
            model: MANNEQUIN.into(),
            ..AnimationSource::default()
        },
    )
    .unwrap();
    assert_eq!(report.bones.len(), 14);
    let matched = |bone: &str| {
        report
            .bones
            .iter()
            .find(|(b, _)| b == bone)
            .and_then(|(_, s)| s.clone())
    };
    assert_eq!(matched("thigh_l").as_deref(), Some("mixamorig:LeftUpLeg"));
    assert_eq!(matched("upperarm_r").as_deref(), Some("mixamorig:RightArm"));
    assert_eq!(
        matched("root"),
        None,
        "`root` and `Armature` do not match by name"
    );
    assert_eq!(report.source_bones.len(), 14);
    assert_eq!(report.clips, ["Walk", "Wave"]);

    // A missing source model and borrowing from itself are reported, not fatal.
    let mut w = PakWriter::new();
    w.add(HERO, samples::biped_glb(samples::BipedStyle::Hero).unwrap())
        .unwrap();
    w.add(
        &format!("{HERO}.import.ron"),
        format!("(animation_sources: [(model: \"{HERO}\"), (model: \"models/missing.glb\")])")
            .into_bytes(),
    )
    .unwrap();
    let assets = PakAssetSource::from_bytes(w.to_bytes()).unwrap();
    let library = ember_runtime::animation::load_library(&assets, HERO).unwrap();
    assert_eq!(library.clip_names(), ["Wave"]);
    let text = library.warnings().join("\n");
    assert!(text.contains("cannot borrow its own"), "{text}");
    assert!(text.contains("models/missing.glb"), "{text}");
}
