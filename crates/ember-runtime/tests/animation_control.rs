//! Regression tests for animation control found by game-style use: idempotent crossfades,
//! pose clips, layer masks, layer queries and fade-outs, clip speed, event policy during
//! crossfades, binding validation after re-exports, `on_late_update`, manual and yaw root
//! motion, and unscaled time.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Mat4, Quat, Vec3};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{AnimationEvent, Animator, EntityId, Script, Skin, Transform, World};
use ember_runtime::ember_animation::yaw_of;
use ember_runtime::render::{instantiate_model, load_model_nodes};
use ember_runtime::renderer::glb::{GlbBuilder, GlbChannel, GlbNode};
use ember_runtime::renderer::gltf_import::{GltfAnimationPath, GltfInterpolation};
use ember_runtime::renderer::samples;
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;
const ARM: &str = "models/arm.glb";
const TURN: &str = "models/turn.glb";
const BONE1: usize = 1;

/// A one-node model whose "turn" clip walks 1 unit along +Z while turning 90° about +Y
/// per second, and a single-key "pose" clip.
fn turn_glb() -> Vec<u8> {
    let mut b = GlbBuilder::new();
    let node = b.add_node(GlbNode {
        name: "Root".into(),
        ..GlbNode::default()
    });
    let quarter = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
    let eighth = Quat::from_rotation_y(std::f32::consts::FRAC_PI_4);
    b.add_animation(
        "turn",
        &[
            GlbChannel {
                node,
                path: GltfAnimationPath::Translation,
                interpolation: GltfInterpolation::Linear,
                times: vec![0.0, 1.0],
                values: vec![0.0, 0.0, 0.0, 0.0, 0.0, 1.0],
            },
            GlbChannel {
                node,
                path: GltfAnimationPath::Rotation,
                interpolation: GltfInterpolation::Linear,
                times: vec![0.0, 0.5, 1.0],
                values: [Quat::IDENTITY, eighth, quarter]
                    .iter()
                    .flat_map(|q| q.to_array())
                    .collect(),
            },
        ],
    );
    b.add_animation(
        "pose",
        &[GlbChannel {
            node,
            path: GltfAnimationPath::Rotation,
            interpolation: GltfInterpolation::Step,
            times: vec![0.0],
            values: Quat::from_rotation_x(0.5).to_array().to_vec(),
        }],
    );
    b.to_glb().unwrap()
}

fn assets(scripts: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    w.add(ARM, samples::rigged_arm_glb().unwrap()).unwrap();
    w.add(TURN, turn_glb()).unwrap();
    for (p, text) in scripts {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn model(
    world: &mut World,
    assets: &Arc<dyn AssetSource>,
    path: &str,
    script: Option<&str>,
    configure: impl FnOnce(&mut Animator),
) -> EntityId {
    let layout = load_model_nodes(assets.as_ref(), path).unwrap();
    let root = instantiate_model(world, &layout, path, "Model");
    let mut animator = (*world.get::<Animator>(root).unwrap()).clone();
    configure(&mut animator);
    world.insert(root, animator).unwrap();
    if let Some(s) = script {
        world.insert(root, Script::new(s)).unwrap();
    }
    root
}

fn sim(world: &World, assets: Arc<dyn AssetSource>) -> Simulation {
    let scene = SceneFile::from_world(world, "Control", SceneSettings::default());
    let mut s = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.start();
    s
}

fn logs(sim: &Simulation, level: LogLevel) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == level)
        .map(|e| e.message.clone())
        .collect()
}

fn export(sim: &Simulation, id: EntityId, name: &str) -> Value {
    sim.state
        .script_export(id, name)
        .unwrap_or_else(|| panic!("no export {name}: {:?}", logs(sim, LogLevel::Error)))
}

fn node(sim: &Simulation, root: EntityId, i: usize) -> EntityId {
    sim.state.world.get::<Animator>(root).unwrap().nodes[i]
}

fn rotation(sim: &Simulation, id: EntityId) -> Quat {
    sim.state.world.get::<Transform>(id).unwrap().rotation
}

#[test]
fn crossfading_every_frame_completes() {
    let src = r#"
fn on_start() { self.play_animation("wave") }
fn on_update(dt: float) { self.crossfade_animation("bend", 0.25) }
"#;
    let assets = assets(&[("scripts/c.spk", src)]);
    let mut w = World::new();
    let root = model(&mut w, &assets, ARM, Some("scripts/c.spk"), |_| {});
    let mut s = sim(&w, assets);
    s.step_frames(30, DT);
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    let base = &snap.layers[0];
    assert!(!base.fading, "{base:?}");
    assert_eq!(base.clips.len(), 1);
    assert_eq!(base.clips[0].clip, "bend");
    assert!(
        (base.clips[0].time - 0.5).abs() < 0.02,
        "{}",
        base.clips[0].time
    );
}

#[test]
fn pose_clips_hold_their_values() {
    let assets = assets(&[]);
    let lib = ember_runtime::animation::load_library(assets.as_ref(), TURN).unwrap();
    let pose = lib.clip_index("pose").expect("single-key clip accepted");
    assert_eq!(lib.clips()[pose].duration(), 0.0);
    let mut w = World::new();
    let root = model(&mut w, &assets, TURN, None, |a| {
        a.autoplay = "pose".into();
        a.looping = false;
    });
    let mut s = sim(&w, assets);
    s.step_frames(3, DT);
    let r = rotation(&s, node(&s, root, 0));
    assert!(r.abs_diff_eq(Quat::from_rotation_x(0.5), 1e-5), "{r:?}");
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    assert!(!snap.playing, "a non-looping pose clip is finished at once");
}

#[test]
fn layer_masks_queries_fades_and_clip_speed() {
    let src = r#"
export var clip1: str = ""
export var playing1: bool = false
export var time1: float = 0.0
export var after_stop: bool = true
fn on_start() {
    self.play_animation("wave")
    self.play_animation_layer(1, "bend", true, 0.0)
    self.set_animation_layer_mask(1, "Bone2")
    self.set_animation_layer_weight(1, 1.0)
    self.set_animation_clip_speed(0, 2.0)
}
fn on_update(dt: float) {
    if time.frame() == 15 {
        clip1 = self.animation_layer_clip(1)
        playing1 = self.animation_layer_playing(1)
        time1 = self.animation_layer_time(1)
        self.stop_animation_layer(1, 0.2)
    }
    if time.frame() == 40 {
        after_stop = self.animation_layer_playing(1)
    }
}
"#;
    let assets = assets(&[("scripts/l.spk", src)]);
    let mut w = World::new();
    let root = model(&mut w, &assets, ARM, Some("scripts/l.spk"), |_| {});
    let mut s = sim(&w, assets);
    s.step_frames(15, DT);
    assert!(
        logs(&s, LogLevel::Error).is_empty(),
        "{:?}",
        logs(&s, LogLevel::Error)
    );
    // "bend" only animates Bone1, which the mask excludes: Bone1 follows "wave" at double speed.
    let lib = ember_runtime::animation::load_library(s.state.assets.as_ref(), ARM).unwrap();
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    let base_time = snap.layers[0].clips[0].time;
    assert!(
        (base_time - 2.0 * 15.0 / 60.0).abs() < 1e-3,
        "clip speed 2: {base_time}"
    );
    assert!(snap.layers[1].masked);
    let wave = lib.clip_index("wave").unwrap();
    let expected = ember_runtime::animation::sample_clip_pose(&lib, wave, base_time)[&BONE1]
        .rotation
        .unwrap();
    assert!(rotation(&s, node(&s, root, BONE1)).dot(expected).abs() > 0.9999);
    s.step_frames(30, DT);
    assert_eq!(export(&s, root, "clip1"), Value::str("bend"));
    assert_eq!(export(&s, root, "playing1"), Value::Bool(true));
    assert!(export(&s, root, "time1").as_float().unwrap() > 0.2);
    assert_eq!(
        export(&s, root, "after_stop"),
        Value::Bool(false),
        "faded out"
    );
    let snap = ember_runtime::animation::snapshot(&s.state, root).unwrap();
    assert!(snap.layers[1].clips.is_empty());
    // Unknown mask nodes and layers are errors.
    let bad = "fn on_start() { self.set_animation_layer_mask(1, \"Tail\") }\n";
    let assets2 = self::assets(&[("scripts/b.spk", bad)]);
    let mut w = World::new();
    model(&mut w, &assets2, ARM, Some("scripts/b.spk"), |_| {});
    let mut s = sim(&w, assets2);
    s.step_frames(1, DT);
    assert!(
        logs(&s, LogLevel::Error)
            .iter()
            .any(|e| e.contains("unknown node `Tail`"))
    );
}

#[test]
fn dominant_clip_fires_events_during_crossfades_and_silent_layers_fire_none() {
    let src = r#"
export var peaks: int = 0
export var silent: int = 0
fn on_start() {
    self.add_animation_event("wave", "peak", 1.0)
    self.add_animation_event("bend", "silent", 0.25)
    self.play_animation("wave")
    self.play_animation_layer(1, "bend", true, 0.0)
    self.set_animation_layer_weight(1, 0.0)
}
fn on_update(dt: float) {
    if time.frame() == 48 {
        self.crossfade_animation("walk", 2.0)
    }
}
fn on_animation_event(name: str) {
    if name == "peak" { peaks += 1 }
    if name == "silent" { silent += 1 }
}
"#;
    let assets = assets(&[("scripts/e.spk", src)]);
    let mut w = World::new();
    let root = model(&mut w, &assets, ARM, Some("scripts/e.spk"), |_| {});
    let mut s = sim(&w, assets);
    // The crossfade starts at ~0.8 s; wave's 1 s marker is crossed while it fades out with a
    // weight of ~0.9, so it still fires.
    s.step_frames(90, DT);
    assert_eq!(export(&s, root, "peaks"), Value::Int(1));
    assert_eq!(
        export(&s, root, "silent"),
        Value::Int(0),
        "weight-0 layers are silent"
    );
}

#[test]
fn reordered_nodes_and_skins_are_rebound_by_name() {
    let assets = assets(&[]);
    let mut w = World::new();
    let root = model(&mut w, &assets, ARM, None, |a| a.autoplay = "wave".into());
    // Simulate a re-export that swapped nodes 0 and 1 (Bone2 and Bone1) and a stale skin.
    let mut animator = (*w.get::<Animator>(root).unwrap()).clone();
    let (bone2, bone1) = (animator.nodes[0], animator.nodes[1]);
    animator.nodes.swap(0, 1);
    animator.nodes.push(EntityId(9999));
    w.insert(root, animator).unwrap();
    let mesh = w.get::<Animator>(root).unwrap().nodes[3];
    let mut skin = (*w.get::<Skin>(mesh).unwrap()).clone();
    skin.joints.swap(1, 2);
    w.insert(mesh, skin).unwrap();
    let mut s = sim(&w, assets);
    s.step_frames(60, DT);
    let warnings = logs(&s, LogLevel::Warn);
    assert!(
        warnings
            .iter()
            .any(|m| m.contains("do not match") && m.contains("rebound 2 by name")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|m| m.contains("skin of `ArmMesh`")),
        "{warnings:?}"
    );
    // The clip drives the right bones: Bone1 rotates by 45° at t = 1 s, Bone2 likewise.
    let expected = Quat::from_rotation_z(45f32.to_radians());
    assert!(rotation(&s, bone1).dot(expected).abs() > 0.999);
    assert!(rotation(&s, bone2).dot(expected).abs() > 0.999);
    let joints = s.state.world.get::<Skin>(mesh).unwrap().joints.clone();
    let names: Vec<String> = joints.iter().map(|j| s.state.world.name(*j)).collect();
    assert_eq!(names, ["Bone0", "Bone1", "Bone2"]);
}

#[test]
fn late_update_sees_this_frames_pose_and_manual_root_motion() {
    let src = r#"
export var late_frames: int = 0
export var bone_z_late: float = 1.0
export var moved: vec3 = vec3(0, 0, 0)
export var turned: float = 0.0
fn on_late_update(dt: float) {
    late_frames += 1
    // The bone's pose is this frame's (the animators ran before this hook).
    bone_z_late = self.children()[0].rotation.to_euler().x
    moved += self.root_motion_delta()
    turned += self.root_motion_yaw()
}
"#;
    let assets = assets(&[("scripts/late.spk", src)]);
    let mut w = World::new();
    let root = model(&mut w, &assets, TURN, Some("scripts/late.spk"), |a| {
        a.autoplay = "turn".into();
        a.root_motion = true;
        a.root_motion_yaw = true;
        a.root_motion_manual = true;
    });
    let mut s = sim(&w, assets);
    s.step_frames(120, DT);
    assert!(
        logs(&s, LogLevel::Error).is_empty(),
        "{:?}",
        logs(&s, LogLevel::Error)
    );
    assert_eq!(export(&s, root, "late_frames"), Value::Int(120));
    assert!(export(&s, root, "bone_z_late").as_float().unwrap().abs() < 1e-4);
    // Manual: the entity stays put while the script accumulates the motion (2 s = 2 units
    // along +Z in the clip's space, 180° of yaw).
    let t = *s.state.world.get::<Transform>(root).unwrap();
    assert_eq!(t.translation, Vec3::ZERO);
    let moved = export(&s, root, "moved").as_vec3().unwrap();
    assert!(moved.abs_diff_eq(Vec3::new(0.0, 0.0, 2.0), 1e-3), "{moved}");
    let turned = export(&s, root, "turned").as_float().unwrap();
    assert!((turned - std::f64::consts::PI).abs() < 1e-3, "{turned}");
    // The yaw is held at the clip's first frame on the bone.
    let bone = node(&s, root, 0);
    assert!(yaw_of(rotation(&s, bone)).abs() < 1e-4);
}

#[test]
fn automatic_yaw_root_motion_turns_the_entity_and_follows_its_heading() {
    let assets = assets(&[]);
    let mut w = World::new();
    let root = model(&mut w, &assets, TURN, None, |a| {
        a.autoplay = "turn".into();
        a.root_motion = true;
        a.root_motion_yaw = true;
    });
    let mut s = sim(&w, assets);
    s.step_frames(60, DT);
    let t = *s.state.world.get::<Transform>(root).unwrap();
    assert!((yaw_of(t.rotation) - std::f32::consts::FRAC_PI_2).abs() < 1e-3);
    // Moving forward while turning a quarter circle ends off the straight line.
    assert!(
        t.translation.length() > 0.5 && t.translation.x.abs() > 0.05,
        "{t:?}"
    );
}

#[test]
fn unscaled_animators_keep_playing_while_the_game_is_paused() {
    let assets = assets(&[]);
    let mut w = World::new();
    let paused = model(&mut w, &assets, ARM, None, |a| a.autoplay = "wave".into());
    let ui = model(&mut w, &assets, ARM, None, |a| {
        a.autoplay = "wave".into();
        a.unscaled_time = true;
    });
    let mut s = sim(&w, assets);
    s.state.time.time_scale = 0.0;
    s.step_frames(30, DT);
    let time = |id| {
        ember_runtime::animation::snapshot(&s.state, id)
            .unwrap()
            .layers[0]
            .clips[0]
            .time
    };
    assert_eq!(time(paused), 0.0);
    assert!((time(ui) - 0.5).abs() < 1e-3);
}

#[test]
fn import_warnings_reach_the_engine_log() {
    // A skin whose joint list is shorter than the joints the mesh uses.
    let mut b = GlbBuilder::new();
    let mesh = b.add_mesh(
        "M",
        &[(
            &samples::arm_mesh(),
            None,
            ember_runtime::renderer::glb::PrimitiveAttributes::default(),
        )],
    );
    let j = b.add_node(GlbNode::default());
    let skin = b.add_skin(&[j], &[Mat4::IDENTITY]);
    let node = b.add_node(GlbNode {
        name: "Skinned".into(),
        mesh: Some(mesh),
        skin: Some(skin),
        ..GlbNode::default()
    });
    b.add_animation(
        "idle",
        &[GlbChannel {
            node,
            path: GltfAnimationPath::Translation,
            interpolation: GltfInterpolation::Linear,
            times: vec![0.0, 1.0],
            values: vec![0.0; 6],
        }],
    );
    let mut w = PakWriter::new();
    w.add("bad.glb", b.to_glb().unwrap()).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
    let mut world = World::new();
    model(&mut world, &assets, "bad.glb", None, |a| {
        a.autoplay = "idle".into();
        a.events.push(AnimationEvent::default());
    });
    let mut s = sim(&world, assets);
    s.step_frames(1, DT);
    let warnings = logs(&s, LogLevel::Warn);
    assert!(
        warnings.iter().any(|m| m.contains("renders unskinned")),
        "{warnings:?}"
    );
}
