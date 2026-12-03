//! Plays the script templates headless, the way a beginner uses them: a
//! Player Character with the Player controller walks up 0.2 m steps and a
//! 35° ramp and jumps; a hazard hurts and knocks it back; Health destroys a
//! crate; a moving platform carries the player; the follow camera finds the
//! player by its tag and stays in front of walls; the timer counts down; a
//! physics ball with the Rolling ball template rolls, brakes, jumps and is
//! knocked back by a hazard.

use std::collections::BTreeMap;
use std::sync::Arc;

use ember_editor::script_templates;
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::input::Key;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, Camera, CharacterController, Collider, ColliderShape, EntityId, FieldValue,
    RigidBody, Script, Tags, Transform, World,
};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

/// Every template, at `scripts/<file>.spk`.
const FILES: &[(&str, &str)] = &[
    ("scripts/player.spk", "Player controller"),
    ("scripts/camera.spk", "Follow camera"),
    ("scripts/hazard.spk", "Hazard"),
    ("scripts/platform.spk", "Moving platform"),
    ("scripts/health.spk", "Health"),
    ("scripts/timer.spk", "Timer"),
    ("scripts/ball.spk", "Rolling ball"),
];

fn assets() -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (path, template) in FILES {
        let src = script_templates::source(template);
        assert!(!src.is_empty(), "{template}");
        w.add(path, src.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn play(build: impl FnOnce(&mut World)) -> Simulation {
    let mut w = World::new();
    build(&mut w);
    let scene = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets(),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    sim
}

fn solid(w: &mut World, name: &str, at: Vec3, rotation: Quat, half: Vec3) -> EntityId {
    let e = w.spawn_named(name);
    w.insert(e, Transform::from_translation(at).with_rotation(rotation))
        .unwrap();
    w.insert(
        e,
        RigidBody {
            body_type: BodyType::Fixed,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        e,
        Collider {
            shape: ColliderShape::Box { half_extents: half },
            ..Collider::default()
        },
    )
    .unwrap();
    e
}

fn floor(w: &mut World) {
    solid(
        w,
        "Floor",
        Vec3::new(0.0, -0.5, 0.0),
        Quat::IDENTITY,
        Vec3::new(30.0, 0.5, 30.0),
    );
}

fn script(path: &str, fields: &[(&str, FieldValue)]) -> Script {
    Script {
        path: path.into(),
        fields: fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<BTreeMap<_, _>>(),
        disabled: false,
    }
}

/// What Create > Physics > Player Character makes, with the Player
/// controller attached (feet at `feet`).
fn player(w: &mut World, feet: Vec3, fields: &[(&str, FieldValue)]) -> EntityId {
    let p = w.spawn_named("Player");
    w.insert(p, Transform::from_translation(feet + Vec3::Y))
        .unwrap();
    w.insert(
        p,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        p,
        Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.5,
                radius: 0.5,
            },
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(p, CharacterController::default()).unwrap();
    w.insert(p, Tags(vec!["player".into()])).unwrap();
    w.insert(p, script("scripts/player.spk", fields)).unwrap();
    p
}

fn pos(sim: &Simulation, id: EntityId) -> Vec3 {
    sim.state.world.global_transform(id).translation()
}

fn float(sim: &Simulation, id: EntityId, name: &str) -> f64 {
    match sim.state.script_export(id, name) {
        Some(Value::Float(f)) => f,
        other => panic!("{name}: {other:?}"),
    }
}

fn assert_no_errors(sim: &Simulation) {
    let errors: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
}

/// Holds `key` for `frames` frames.
fn hold(sim: &mut Simulation, key: Key, frames: u32) {
    sim.state.input.press_key(key);
    sim.step_frames(frames, DT);
    sim.state.input.release_key(key);
}

#[test]
fn player_controller_climbs_steps_and_a_35_degree_ramp_and_jumps() {
    let mut steps_top = 0.0;
    let mut ramp_top = 0.0;
    let mut p = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        // Five 0.2 m steps rising towards +X from x = 2, then a landing.
        for i in 0..5 {
            let h = 0.2 * (i + 1) as f32;
            solid(
                w,
                "Step",
                Vec3::new(2.15 + 0.3 * i as f32, h / 2.0, 0.0),
                Quat::IDENTITY,
                Vec3::new(0.15, h / 2.0, 1.5),
            );
        }
        steps_top = 1.0;
        solid(
            w,
            "Landing",
            Vec3::new(5.5, 0.5, 0.0),
            Quat::IDENTITY,
            Vec3::new(2.0, 0.5, 1.5),
        );
        // A 35° ramp rising towards -Z from z = -2, then a plateau.
        let angle = 35f32.to_radians();
        let half = Vec3::new(1.5, 0.1, 2.0);
        let centre = Vec3::new(0.0, half.z * angle.sin(), -2.0 - half.z * angle.cos())
            + Vec3::new(0.0, -angle.cos(), -angle.sin()) * half.y;
        solid(w, "Ramp", centre, Quat::from_rotation_x(angle), half);
        ramp_top = 4.0 * angle.sin();
        let ramp_end = -2.0 - 4.0 * angle.cos();
        solid(
            w,
            "Plateau",
            Vec3::new(0.0, ramp_top / 2.0, ramp_end - 2.0),
            Quat::IDENTITY,
            Vec3::new(1.5, ramp_top / 2.0, 2.0),
        );
        p = player(w, Vec3::ZERO, &[]);
    });
    sim.step_frames(20, DT);
    let rest = pos(&sim, p);
    assert!((rest.y - 1.0).abs() < 0.05, "standing on the floor: {rest}");

    // D walks right, up the steps onto the landing.
    hold(&mut sim, Key::D, 70);
    sim.step_frames(20, DT);
    let at = pos(&sim, p);
    assert!(at.x > 4.0, "climbed the steps: {at}");
    assert!(
        (at.y - (steps_top + 1.0)).abs() < 0.08,
        "on the landing: {at}"
    );

    // Space jumps (about 1.2 m).
    let ground = pos(&sim, p).y;
    sim.state.input.press_key(Key::Space);
    sim.step_frames(1, DT);
    sim.state.input.release_key(Key::Space);
    let mut peak = ground;
    for _ in 0..60 {
        sim.step_frames(1, DT);
        peak = peak.max(pos(&sim, p).y);
    }
    assert!(peak > ground + 1.0, "jumped: {ground} -> {peak}");
    assert!((pos(&sim, p).y - ground).abs() < 0.05, "landed again");

    // Back down, then W walks forward (-Z) up the 35° ramp.
    hold(&mut sim, Key::A, 70);
    sim.step_frames(10, DT);
    let x = pos(&sim, p).x;
    sim.state
        .world
        .get_mut::<Transform>(p)
        .unwrap()
        .translation
        .x -= x;
    sim.step_frames(10, DT);
    sim.state.input.press_key(Key::W);
    for _ in 0..300 {
        if pos(&sim, p).z < -6.8 {
            break;
        }
        sim.step_frames(1, DT);
    }
    sim.state.input.release_key(Key::W);
    sim.step_frames(20, DT);
    let at = pos(&sim, p);
    assert!(
        (at.y - (ramp_top + 1.0)).abs() < 0.1,
        "walked up the 35° ramp onto the plateau: {at}"
    );
    assert_no_errors(&sim);
}

#[test]
fn hazards_hurt_and_knock_back_the_player_until_it_stops() {
    let mut p = EntityId::INVALID;
    let mut lava = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        // A lava trigger 2 m in front of the player.
        lava = w.spawn_named("Lava");
        w.insert(
            lava,
            Transform::from_translation(Vec3::new(0.0, 0.05, -2.5)),
        )
        .unwrap();
        w.insert(
            lava,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(2.0, 0.05, 1.0),
                },
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        w.insert(lava, script("scripts/hazard.spk", &[])).unwrap();
    });
    sim.step_frames(10, DT);
    assert_eq!(float(&sim, p, "health"), 3.0);
    // Walk into the lava: one hit, and the knockback throws the player back.
    hold(&mut sim, Key::W, 40);
    sim.step_frames(5, DT);
    assert_eq!(float(&sim, p, "health"), 2.0, "one hit");
    sim.step_frames(60, DT);
    let at = pos(&sim, p);
    assert!(at.z > -1.0, "knocked back out of the lava: {at}");
    assert_eq!(float(&sim, p, "health"), 2.0, "no damage outside");

    // Standing in it hurts again and again (every second, after the
    // invulnerability), until the player has no health and stops moving.
    sim.state.world.get_mut::<Transform>(p).unwrap().translation = Vec3::new(0.0, 1.0, -2.5);
    sim.state
        .set_script_export(lava, "knockback", Value::Float(0.0))
        .unwrap();
    sim.step_frames(200, DT);
    assert_eq!(float(&sim, p, "health"), 0.0, "hurt until dead");
    let before = pos(&sim, p);
    hold(&mut sim, Key::W, 30);
    assert!(
        pos(&sim, p).distance(before) < 0.05,
        "a player without health does not move"
    );
    assert_no_errors(&sim);
}

/// A solid hazard (spikes the player bumps into, no trigger) hurts too: the
/// character controller reports its touches as collisions. Standing on a
/// solid hazard hurts again every `repeat_every` seconds.
#[test]
fn solid_hazards_hurt_the_player_on_touch() {
    let mut p = EntityId::INVALID;
    let mut spikes = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        spikes = solid(
            w,
            "Spikes",
            Vec3::new(0.0, 0.25, -2.5),
            Quat::IDENTITY,
            Vec3::new(2.0, 0.25, 0.5),
        );
        w.insert(spikes, script("scripts/hazard.spk", &[])).unwrap();
    });
    sim.step_frames(10, DT);
    assert_eq!(float(&sim, p, "health"), 3.0);
    // Walk into the spikes: hurt once and thrown back.
    hold(&mut sim, Key::W, 40);
    sim.step_frames(5, DT);
    assert_eq!(float(&sim, p, "health"), 2.0, "one hit from a solid hazard");
    sim.step_frames(60, DT);
    assert!(pos(&sim, p).z > -1.5, "knocked back: {}", pos(&sim, p));
    assert_eq!(float(&sim, p, "health"), 2.0, "no damage away from it");

    // Standing on top of it (no knockback): hurt every second until dead.
    sim.state
        .set_script_export(spikes, "knockback", Value::Float(0.0))
        .unwrap();
    sim.state.world.get_mut::<Transform>(p).unwrap().translation = Vec3::new(0.0, 1.6, -2.5);
    sim.step_frames(200, DT);
    assert_eq!(float(&sim, p, "health"), 0.0, "hurt while standing on it");
    assert_no_errors(&sim);
}

#[test]
fn health_destroys_what_hazards_hurt_enough() {
    let mut target = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        let spikes = solid(
            w,
            "Spikes",
            Vec3::new(0.0, 0.25, 0.0),
            Quat::IDENTITY,
            Vec3::new(1.0, 0.25, 1.0),
        );
        w.insert(
            spikes,
            script(
                "scripts/hazard.spk",
                &[
                    ("target_tag", FieldValue::Str("crate".into())),
                    ("repeat_every", FieldValue::Float(0.5)),
                    // The crate stays on the spikes (knockback throws
                    // physics bodies off, as it does rolling balls).
                    ("knockback", FieldValue::Float(0.0)),
                ],
            ),
        )
        .unwrap();
        // A dynamic crate dropped onto the spikes.
        target = w.spawn_named("Crate");
        w.insert(
            target,
            Transform::from_translation(Vec3::new(0.0, 1.5, 0.0)),
        )
        .unwrap();
        w.insert(target, RigidBody::default()).unwrap();
        w.insert(target, Collider::default()).unwrap();
        w.insert(target, Tags(vec!["crate".into()])).unwrap();
        w.insert(
            target,
            script("scripts/health.spk", &[("health", FieldValue::Float(2.0))]),
        )
        .unwrap();
    });
    sim.step_frames(40, DT);
    assert!(sim.state.world.contains(target), "survives the first hit");
    assert_eq!(float(&sim, target, "health"), 1.0);
    sim.step_frames(40, DT);
    assert!(
        !sim.state.world.contains(target),
        "destroyed at zero health"
    );
    assert_no_errors(&sim);
}

#[test]
fn moving_platforms_carry_the_player_and_pause_at_the_ends() {
    let mut p = EntityId::INVALID;
    let mut platform = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        platform = w.spawn_named("Lift");
        w.insert(
            platform,
            Transform::from_translation(Vec3::new(0.0, 0.25, 0.0)),
        )
        .unwrap();
        w.insert(
            platform,
            RigidBody {
                body_type: BodyType::KinematicPosition,
                ..RigidBody::default()
            },
        )
        .unwrap();
        w.insert(
            platform,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(1.5, 0.25, 1.5),
                },
                ..Collider::default()
            },
        )
        .unwrap();
        w.insert(
            platform,
            script(
                "scripts/platform.spk",
                &[
                    ("travel", FieldValue::Vec3(Vec3::new(6.0, 2.0, 0.0))),
                    ("speed", FieldValue::Float(3.0)),
                    ("pause", FieldValue::Float(0.5)),
                ],
            ),
        )
        .unwrap();
        p = player(w, Vec3::new(0.0, 0.5, 0.0), &[]);
    });
    // The trip is ~6.3 m at 3 m/s: about 2.1 s.
    sim.step_frames(140, DT);
    let lift = pos(&sim, platform);
    assert!(
        lift.distance(Vec3::new(6.0, 2.25, 0.0)) < 0.05,
        "the platform reached its far end: {lift}"
    );
    let rider = pos(&sim, p);
    assert!(
        (rider - lift).with_y(0.0).length() < 0.3 && (rider.y - (lift.y + 1.25)).abs() < 0.08,
        "the player rode along: player {rider}, platform {lift}"
    );
    // It waits at the end, then comes back.
    sim.step_frames(20, DT);
    assert!(pos(&sim, platform).distance(lift) < 0.01, "pausing");
    // Back at the start (and pausing there) about 4.7 s in.
    sim.step_frames(130, DT);
    let home = pos(&sim, platform);
    assert!(
        home.distance(Vec3::new(0.0, 0.25, 0.0)) < 0.05,
        "back: {home}"
    );
    let rider = pos(&sim, p);
    assert!(
        (rider - home).with_y(0.0).length() < 0.3,
        "the player rode back: {rider}"
    );
    assert_no_errors(&sim);
}

#[test]
fn follow_camera_moves_in_front_of_walls() {
    let mut cam = EntityId::INVALID;
    let mut p = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        cam = w.spawn_named("Camera");
        w.insert(cam, Transform::from_translation(Vec3::new(0.0, 4.0, 8.0)))
            .unwrap();
        w.insert(cam, Camera::default()).unwrap();
        w.insert(
            cam,
            script("scripts/camera.spk", &[("target", FieldValue::Entity(p))]),
        )
        .unwrap();
    });
    sim.step_frames(60, DT);
    let free = pos(&sim, cam);
    assert!(
        free.distance(Vec3::new(0.0, 5.0, 8.0)) < 0.2,
        "follows at the offset: {free}"
    );
    // A wall appears between the player and the camera.
    let wall = sim.state.world.spawn_named("Wall");
    sim.state
        .world
        .insert(wall, Transform::from_translation(Vec3::new(0.0, 2.0, 4.0)))
        .unwrap();
    sim.state
        .world
        .insert(
            wall,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .unwrap();
    sim.state
        .world
        .insert(
            wall,
            Collider {
                shape: ColliderShape::Box {
                    half_extents: Vec3::new(5.0, 3.0, 0.2),
                },
                ..Collider::default()
            },
        )
        .unwrap();
    sim.step_frames(5, DT);
    let blocked = pos(&sim, cam);
    assert!(
        blocked.z < 3.8,
        "the camera is in front of the wall: {blocked}"
    );
    // Turned off, it goes back behind the wall.
    sim.state
        .set_script_export(cam, "avoid_walls", Value::Bool(false))
        .unwrap();
    sim.step_frames(60, DT);
    assert!(pos(&sim, cam).z > 7.5);
    assert_no_errors(&sim);
}

#[test]
fn timer_counts_down_and_reports_time_up() {
    let mut timer = EntityId::INVALID;
    let mut sim = play(|w| {
        timer = w.spawn_named("Timer");
        w.insert(timer, Transform::default()).unwrap();
        w.insert(
            timer,
            script("scripts/timer.spk", &[("seconds", FieldValue::Float(1.5))]),
        )
        .unwrap();
    });
    sim.step_frames(30, DT);
    assert_eq!(
        sim.state.script_export(timer, "time_up"),
        Some(Value::Bool(false))
    );
    assert!(
        !sim.state.ui.is_empty(),
        "without a label it draws the time"
    );
    sim.step_frames(70, DT);
    assert_eq!(
        sim.state.script_export(timer, "time_up"),
        Some(Value::Bool(true))
    );
    // Paused timers stand still.
    let mut sim = play(|w| {
        timer = w.spawn_named("Timer");
        w.insert(timer, Transform::default()).unwrap();
        w.insert(
            timer,
            script(
                "scripts/timer.spk",
                &[
                    ("seconds", FieldValue::Float(0.5)),
                    ("running", FieldValue::Bool(false)),
                ],
            ),
        )
        .unwrap();
    });
    sim.step_frames(60, DT);
    assert_eq!(
        sim.state.script_export(timer, "time_up"),
        Some(Value::Bool(false))
    );
    assert_no_errors(&sim);
}

/// What Create > Physics > Physics Sphere makes, tagged `player`, with the
/// Rolling ball template attached (resting on the floor at `at`).
fn ball(w: &mut World, at: Vec3) -> EntityId {
    let b = w.spawn_named("Ball");
    w.insert(b, Transform::from_translation(at + Vec3::Y * 0.5))
        .unwrap();
    w.insert(b, RigidBody::default()).unwrap();
    w.insert(
        b,
        Collider {
            shape: ColliderShape::Sphere { radius: 0.5 },
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(b, Tags(vec!["player".into()])).unwrap();
    w.insert(b, script("scripts/ball.spk", &[])).unwrap();
    b
}

#[test]
fn rolling_ball_rolls_brakes_jumps_and_is_knocked_back() {
    let mut b = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        b = ball(w, Vec3::ZERO);
    });
    sim.step_frames(30, DT);
    let rest = pos(&sim, b);
    assert!((rest.y - 0.5).abs() < 0.05, "rests on the floor: {rest}");
    let turned = sim.state.world.global_transform(b).to_transform().rotation;

    // Right rolls it towards +x: by spinning, not by sliding.
    hold(&mut sim, Key::Right, 90);
    let rolled = pos(&sim, b);
    assert!(rolled.x > 3.0, "rolled to {rolled}");
    assert!(rolled.z.abs() < 0.3, "straight: {rolled}");
    let spun = sim.state.world.global_transform(b).to_transform().rotation;
    assert!(spun.angle_between(turned) > 1.0, "it rolls");
    let v = sim
        .state
        .world
        .get::<ember_runtime::core::Velocity>(b)
        .unwrap()
        .linear;
    assert!(v.x > 3.0 && v.x < 7.5, "near its top speed: {v}");

    // Let go: the brake stops it within a couple of seconds.
    sim.step_frames(150, DT);
    let v = sim
        .state
        .world
        .get::<ember_runtime::core::Velocity>(b)
        .unwrap()
        .linear;
    assert!(v.length() < 0.5, "braked to {v}");

    // Space jumps (only on the ground).
    let ground = pos(&sim, b).y;
    hold(&mut sim, Key::Space, 1);
    let mut top = ground;
    for _ in 0..40 {
        sim.step_frames(1, DT);
        top = top.max(pos(&sim, b).y);
    }
    assert!(top > ground + 1.0, "jumped from {ground} to {top}");
    sim.step_frames(90, DT);
    assert!((pos(&sim, b).y - ground).abs() < 0.05, "landed");
    assert_no_errors(&sim);
}

#[test]
fn hazards_hurt_and_knock_back_a_rolling_ball() {
    let mut b = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        b = ball(w, Vec3::ZERO);
        // A lava trigger just ahead (reaching up, as the editor suggests).
        let lava = w.spawn_named("Lava");
        w.insert(
            lava,
            Transform {
                translation: Vec3::new(3.0, 0.5, 0.0),
                scale: Vec3::new(2.0, 1.0, 2.0),
                ..Transform::default()
            },
        )
        .unwrap();
        w.insert(
            lava,
            Collider {
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        w.insert(lava, script("scripts/hazard.spk", &[])).unwrap();
    });
    sim.step_frames(10, DT);
    sim.state.input.press_key(Key::Right);
    let mut hit = None;
    for f in 0..240 {
        sim.step_frames(1, DT);
        if float(&sim, b, "health") < 3.0 {
            hit = Some(f);
            break;
        }
    }
    sim.state.input.release_key(Key::Right);
    assert!(hit.is_some(), "never hurt");
    assert_eq!(float(&sim, b, "health"), 2.0);
    // Thrown back, away from the lava, and up.
    sim.step_frames(2, DT);
    let v = sim
        .state
        .world
        .get::<ember_runtime::core::Velocity>(b)
        .unwrap()
        .linear;
    assert!(v.x < -1.0 && v.y > 0.5, "knocked back: {v}");
    let printed = sim
        .state
        .log
        .entries()
        .any(|e| e.message.contains("ouch! health 2"));
    assert!(printed, "the ball says ouch");
    assert_no_errors(&sim);
}

#[test]
fn follow_camera_finds_the_player_by_its_tag() {
    let mut cam = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        // Named "Ball", not "Player": the camera looks for the tag.
        ball(w, Vec3::new(3.0, 0.0, 0.0));
        cam = w.spawn_named("Camera");
        w.insert(cam, Transform::from_translation(Vec3::new(0.0, 4.0, 8.0)))
            .unwrap();
        w.insert(cam, Camera::default()).unwrap();
        w.insert(cam, script("scripts/camera.spk", &[])).unwrap();
    });
    sim.step_frames(90, DT);
    let at = pos(&sim, cam);
    assert!(
        at.distance(Vec3::new(3.0, 4.5, 8.0)) < 0.3,
        "follows the ball at the offset: {at}"
    );
    assert_no_errors(&sim);
}
