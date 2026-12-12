//! Sequences in a running game: a Sequence Player drives transforms, component properties,
//! animator clips, camera cuts with blends, and fires events into scripts; scripts and the
//! host play, pause, seek and stop it; looping wraps and fires events every lap; the camera
//! goes back to the scene when the sequence ends.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::sequence::{
    AnimSection, AnimationTrack, CameraCut, CameraCutTrack, Curve, EventKey, EventTrack, Interp,
    PropertyTrack, Sequence, Track, TrackKind, TransformTrack, sequence_to_ron,
};
use ember_runtime::core::{
    Animator, Camera, EntityId, PointLight, Script, SequencePlayer, Transform, World,
};
use ember_runtime::render::{instantiate_model, load_model_nodes};
use ember_runtime::renderer::samples;
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation, sequencer};

const DT: f64 = 1.0 / 60.0;
const SEQ: &str = "cine/intro.sequence";
const ARM: &str = "models/arm.glb";

fn linear(keys: &[(f32, f32)]) -> Curve {
    let mut c = Curve::default();
    for &(t, v) in keys {
        c.set_key(t, v, Interp::Linear);
    }
    c
}

fn assets(seq: &Sequence, scripts: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    w.add(SEQ, sequence_to_ron(seq).unwrap().into_bytes())
        .unwrap();
    w.add(ARM, samples::rigged_arm_glb().unwrap()).unwrap();
    for (p, text) in scripts {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn sim(world: &World, assets: Arc<dyn AssetSource>) -> Simulation {
    let scene = SceneFile::from_world(world, "Cine", SceneSettings::default());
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

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level >= LogLevel::Warn)
        .map(|e| e.message.clone())
        .collect()
}

fn export(sim: &Simulation, id: EntityId, name: &str) -> Value {
    sim.state
        .script_export(id, name)
        .unwrap_or_else(|| panic!("no export {name}: {:?}", errors(sim)))
}

fn translation(sim: &Simulation, id: EntityId) -> Vec3 {
    sim.state.world.get::<Transform>(id).unwrap().translation
}

const LISTENER: &str = r#"
export var events: str = ""
export var finished: str = ""
fn on_sequence_event(name: str) { events = events + name + ";" }
fn on_sequence_finished(path: str) { finished = path }
"#;

const DOOR: &str = r#"
export var opened: str = ""
pub fn open(how: str) { opened = how }
"#;

fn intro() -> Sequence {
    let mut tr = TransformTrack::default();
    tr.position[0] = linear(&[(0.0, 0.0), (1.0, 2.0)]);
    Sequence {
        duration: 1.0,
        tracks: vec![
            Track {
                name: "Box".into(),
                target: "Box".into(),
                kind: TrackKind::Transform(tr),
                ..Track::default()
            },
            Track {
                name: "Lamp".into(),
                target: "Rig/Lamp".into(),
                kind: TrackKind::Property(PropertyTrack {
                    component: "point_light".into(),
                    field: "intensity".into(),
                    channels: vec![linear(&[(0.0, 0.0), (1.0, 10.0)])],
                }),
                ..Track::default()
            },
            Track {
                name: "Cues".into(),
                target: "Door".into(),
                kind: TrackKind::Event(EventTrack {
                    keys: vec![
                        EventKey {
                            time: 0.0,
                            name: "start".into(),
                            ..EventKey::default()
                        },
                        EventKey {
                            time: 0.5,
                            name: "half".into(),
                            function: "open".into(),
                            argument: "wide".into(),
                        },
                    ],
                }),
                ..Track::default()
            },
        ],
        ..Sequence::default()
    }
}

struct Scene {
    world: World,
    player: EntityId,
    boxy: EntityId,
    lamp: EntityId,
    door: EntityId,
}

fn scene(player: SequencePlayer) -> Scene {
    let mut w = World::new();
    let p = w.spawn_named("Director");
    w.insert(p, player).unwrap();
    w.insert(p, Script::new("scripts/listener.spk")).unwrap();
    let boxy = w.spawn_named("Box");
    w.insert(boxy, Transform::default()).unwrap();
    let rig = w.spawn_named("Rig");
    let lamp = w.spawn_named("Lamp");
    w.set_parent(lamp, Some(rig)).unwrap();
    w.insert(lamp, PointLight::default()).unwrap();
    let door = w.spawn_named("Door");
    w.insert(door, Script::new("scripts/door.spk")).unwrap();
    Scene {
        world: w,
        player: p,
        boxy,
        lamp,
        door,
    }
}

fn scripts() -> Vec<(&'static str, &'static str)> {
    vec![
        ("scripts/listener.spk", LISTENER),
        ("scripts/door.spk", DOOR),
    ]
}

#[test]
fn a_sequence_drives_properties_and_fires_events_then_finishes() {
    let sc = scene(SequencePlayer {
        sequence: SEQ.into(),
        ..SequencePlayer::default()
    });
    let mut s = sim(&sc.world, assets(&intro(), &scripts()));
    // The first frame shows the sequence at 0 (keys at 0 fire); time runs from the next.
    s.step_frames(1, DT);
    assert_eq!(sequencer::status(&mut s.state, sc.player).unwrap().0, 0.0);
    assert_eq!(export(&s, sc.player, "events"), Value::str("start;"));
    s.step_frames(30, DT);
    let x = translation(&s, sc.boxy).x;
    assert!((x - 1.0).abs() < 0.05, "half way: {x}");
    let i = s.state.world.get::<PointLight>(sc.lamp).unwrap().intensity;
    assert!((i - 5.0).abs() < 0.3, "{i}");
    assert_eq!(export(&s, sc.player, "events"), Value::str("start;half;"));
    assert_eq!(
        export(&s, sc.door, "opened"),
        Value::str("wide"),
        "{:?}",
        errors(&s)
    );
    assert_eq!(export(&s, sc.player, "finished"), Value::str(""));

    s.step_frames(40, DT);
    assert_eq!(translation(&s, sc.boxy).x, 2.0, "ends on the last key");
    assert_eq!(export(&s, sc.player, "finished"), Value::str(SEQ));
    let (time, duration, playing) = sequencer::status(&mut s.state, sc.player).unwrap();
    assert_eq!((time, duration, playing), (1.0, 1.0, false));
    // Once finished nothing is written any more: scripts own the values again.
    s.state
        .world
        .insert(sc.boxy, Transform::from_translation(Vec3::splat(7.0)))
        .unwrap();
    s.step_frames(2, DT);
    assert_eq!(translation(&s, sc.boxy), Vec3::splat(7.0));
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn the_host_and_scripts_seek_pause_and_restart() {
    let sc = scene(SequencePlayer {
        sequence: SEQ.into(),
        play_on_start: false,
        ..SequencePlayer::default()
    });
    let mut s = sim(&sc.world, assets(&intro(), &scripts()));
    s.step_frames(5, DT);
    assert_eq!(translation(&s, sc.boxy).x, 0.0, "does not play by itself");
    assert_eq!(export(&s, sc.player, "events"), Value::str(""));

    sequencer::seek(&mut s.state, sc.player, 0.75).unwrap();
    s.step_frames(1, DT);
    assert!(
        (translation(&s, sc.boxy).x - 1.5).abs() < 1e-4,
        "seek applies at once"
    );
    assert_eq!(
        export(&s, sc.player, "events"),
        Value::str(""),
        "seek fires no events"
    );
    assert!(sequencer::seek(&mut s.state, sc.player, f32::NAN).is_err());

    sequencer::play(&mut s.state, sc.player).unwrap();
    s.step_frames(6, DT);
    let x = translation(&s, sc.boxy).x;
    assert!(x > 1.6 && x < 1.8, "plays on from the seek: {x}");
    sequencer::pause(&mut s.state, sc.player).unwrap();
    s.step_frames(6, DT);
    assert_eq!(translation(&s, sc.boxy).x, x, "paused");

    sequencer::stop(&mut s.state, sc.player).unwrap();
    assert_eq!(sequencer::status(&mut s.state, sc.player).unwrap().0, 0.0);
    sequencer::play(&mut s.state, sc.player).unwrap();
    s.step_frames(70, DT);
    assert_eq!(export(&s, sc.player, "finished"), Value::str(SEQ));
    assert!(
        sequencer::play(&mut s.state, sc.boxy).is_err(),
        "no player on the box"
    );
}

#[test]
fn looping_wraps_the_loop_range_and_fires_events_every_lap() {
    let mut seq = intro();
    seq.loop_start = 0.25;
    let sc = scene(SequencePlayer {
        sequence: SEQ.into(),
        looping: true,
        ..SequencePlayer::default()
    });
    let mut s = sim(&sc.world, assets(&seq, &scripts()));
    s.step_frames(60 + 45 + 45 + 10, DT);
    // Lap 1: start, half; laps 2 and 3 (0.25..1 s each) pass 0.5 again.
    assert_eq!(
        export(&s, sc.player, "events"),
        Value::str("start;half;half;half;")
    );
    assert_eq!(
        export(&s, sc.player, "finished"),
        Value::str(""),
        "a loop never finishes"
    );
    let (time, _, playing) = sequencer::status(&mut s.state, sc.player).unwrap();
    assert!(playing && (0.25..1.0).contains(&time), "{time}");
}

#[test]
fn camera_cuts_take_over_the_view_blend_and_hand_it_back() {
    let mut w = World::new();
    let a = w.spawn_named("CamA");
    w.insert(a, Transform::from_translation(Vec3::ZERO))
        .unwrap();
    w.insert(
        a,
        Camera {
            fov_y_degrees: 40.0,
            ..Camera::default()
        },
    )
    .unwrap();
    let b = w.spawn_named("CamB");
    w.insert(b, Transform::from_translation(Vec3::new(10.0, 0.0, 0.0)))
        .unwrap();
    w.insert(
        b,
        Camera {
            fov_y_degrees: 80.0,
            primary: false,
            ..Camera::default()
        },
    )
    .unwrap();
    let p = w.spawn_named("Director");
    w.insert(
        p,
        SequencePlayer {
            sequence: SEQ.into(),
            ..SequencePlayer::default()
        },
    )
    .unwrap();
    let seq = Sequence {
        duration: 2.0,
        tracks: vec![Track {
            name: "Cameras".into(),
            kind: TrackKind::CameraCuts(CameraCutTrack {
                cuts: vec![
                    CameraCut {
                        start: 0.0,
                        camera: "CamA".into(),
                        blend: 0.0,
                    },
                    CameraCut {
                        start: 1.0,
                        camera: "CamB".into(),
                        blend: 0.5,
                    },
                ],
            }),
            ..Track::default()
        }],
        ..Sequence::default()
    };
    let mut s = sim(&w, assets(&seq, &[]));
    s.step_frames(6, DT);
    let cam = sequencer::camera_entity(&s.state).expect("the sequence camera exists");
    assert_eq!(
        ember_runtime::simulation::active_camera(&s.state.world),
        Some(cam)
    );
    assert!(
        !s.state.world.get::<Camera>(a).unwrap().primary,
        "CamA demoted"
    );
    assert_eq!(translation(&s, cam), Vec3::ZERO);

    // Half way through the blend (1.25 s): half way between the cameras.
    s.step_frames(69, DT);
    let x = translation(&s, cam).x;
    assert!((x - 5.0).abs() < 0.6, "{x}");
    let fov = s.state.world.get::<Camera>(cam).unwrap().fov_y_degrees;
    assert!(fov > 50.0 && fov < 70.0, "{fov}");
    assert!(
        s.state
            .world
            .get::<Transform>(cam)
            .unwrap()
            .rotation
            .abs_diff_eq(Quat::IDENTITY, 1e-5)
    );

    // After the end the view goes back to the scene's camera.
    s.step_frames(60, DT);
    assert!(sequencer::camera_entity(&s.state).is_none());
    assert!(!s.state.world.contains(cam));
    assert!(
        s.state.world.get::<Camera>(a).unwrap().primary,
        "CamA restored"
    );
    assert_eq!(
        ember_runtime::simulation::active_camera(&s.state.world),
        Some(a)
    );
}

#[test]
fn animation_sections_pose_the_animator() {
    let assets = assets(
        &Sequence {
            duration: 2.0,
            tracks: vec![Track {
                name: "Arm".into(),
                target: "Model".into(),
                kind: TrackKind::Animation(AnimationTrack {
                    sections: vec![AnimSection {
                        start: 0.0,
                        end: 2.0,
                        clip: "wave".into(),
                        offset: 0.5,
                        speed: 0.0,
                        looping: false,
                    }],
                }),
                ..Track::default()
            }],
            ..Sequence::default()
        },
        &[],
    );
    let mut w = World::new();
    let layout = load_model_nodes(assets.as_ref(), ARM).unwrap();
    let root = instantiate_model(&mut w, &layout, ARM, "Model");
    let p = w.spawn_named("Director");
    w.insert(
        p,
        SequencePlayer {
            sequence: SEQ.into(),
            ..SequencePlayer::default()
        },
    )
    .unwrap();
    let mut s = sim(&w, assets.clone());
    s.step_frames(20, DT);
    // Speed 0 holds the clip at 0.5 s: the pose `wave` has at 0.5 s.
    let lib = ember_runtime::animation::load_library(assets.as_ref(), ARM).unwrap();
    let wave = lib.clip_index("wave").unwrap();
    let pose = ember_runtime::animation::sample_clip_pose(&lib, wave, 0.5);
    let bone = s.state.world.get::<Animator>(root).unwrap().nodes[1];
    let r = s.state.world.get::<Transform>(bone).unwrap().rotation;
    let expected = pose[&1].rotation.expect("wave rotates bone 1");
    assert!(r.abs_diff_eq(expected, 1e-4), "{r:?} vs {expected:?}");
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
}

#[test]
fn broken_targets_are_reported_once_and_skipped() {
    let mut seq = intro();
    seq.tracks[0].target = "Nobody".into();
    let sc = scene(SequencePlayer {
        sequence: SEQ.into(),
        ..SequencePlayer::default()
    });
    let mut s = sim(&sc.world, assets(&seq, &scripts()));
    s.step_frames(30, DT);
    let warns: Vec<String> = errors(&s)
        .into_iter()
        .filter(|e| e.contains("Nobody"))
        .collect();
    assert_eq!(warns.len(), 1, "{warns:?}");
    // The other tracks still play.
    assert!(s.state.world.get::<PointLight>(sc.lamp).unwrap().intensity > 1.0);
}
