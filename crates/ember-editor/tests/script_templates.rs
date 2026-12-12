//! Plays the script templates headless, the way a beginner uses them: a
//! Player Character with the Player controller walks up 0.2 m steps and a
//! 35° ramp and jumps; a hazard hurts and knocks it back; Health destroys a
//! crate; a moving platform carries the player; the follow camera finds the
//! player by its tag and stays in front of walls; the timer counts down; a
//! physics ball with the Rolling ball template rolls, brakes, jumps and is
//! knocked back by a hazard.
//!
//! The gameplay templates play together: a spawn point places the player and
//! respawns it when it falls, runs out of health or touches a kill zone (at
//! the last checkpoint touched); a kill zone without a spawn point restarts
//! the level; a goal waits for the coins and tells the game rules, which
//! count the score, time out, count lives and restart on R; enemies chase
//! (straight, or around a wall on a navmesh) and patrol a route, hurting
//! with a cooldown; doors open with a key or a switch; switches toggle; a
//! title screen made in the editor waits for Play, sets the volume and quits.
//! And each template missing its partner says what to add instead of failing.

use std::collections::BTreeMap;
use std::sync::Arc;

use ember_editor::script_templates;
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::core::input::Key;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, Camera, CharacterController, Collider, ColliderShape, EntityId, FieldValue,
    MeshRenderer, RigidBody, Script, Tags, Transform, World,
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
    ("scripts/coin.spk", "Collectible"),
    ("scripts/spawn.spk", "Spawn point"),
    ("scripts/checkpoint.spk", "Checkpoint"),
    ("scripts/kill.spk", "Kill zone"),
    ("scripts/jump_pad.spk", "Jump pad"),
    ("scripts/goal.spk", "Goal"),
    ("scripts/rules.spk", "Game rules"),
    ("scripts/chaser.spk", "Enemy chaser"),
    ("scripts/patrol.spk", "Enemy patrol"),
    ("scripts/door.spk", "Door"),
    ("scripts/switch.spk", "Switch"),
    ("scripts/spinner.spk", "Rotator"),
    ("scripts/attack.spk", "Timed attack"),
];

/// A player script of the user's own, without `health`.
const PLAIN_PLAYER: &str = "export var speed: float = 6.0\nfn on_start() { self.add_character_controller() }\nfn on_fixed_update(dt: float) { self.walk(vec3(0, 0, 0), dt) }\n";

fn assets() -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (path, template) in FILES {
        let src = script_templates::source(template);
        assert!(!src.is_empty(), "{template}");
        w.add(path, src.as_bytes().to_vec()).unwrap();
    }
    w.add("scripts/plain.spk", PLAIN_PLAYER.as_bytes().to_vec())
        .unwrap();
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
        ..Script::default()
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

// ---------------------------------------------------------------------------
// Gameplay templates: spawn points, checkpoints, kill zones, goals, rules,
// enemies, doors and switches.

/// The path the levels below are "saved" at, so `scene.load(scene.current())`
/// restarts them.
const LEVEL: &str = "scenes/level.scene.ron";

/// Like [`play`], as a saved level that can restart itself.
fn play_level(build: impl FnOnce(&mut World)) -> Simulation {
    let mut w = World::new();
    build(&mut w);
    let scene = SceneFile::from_world(&w, "Level", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets(),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.set_scene_path(LEVEL);
    sim.set_scene_override(LEVEL, scene).unwrap();
    sim.start();
    sim
}

/// An invisible trigger box with a script.
fn trigger(
    w: &mut World,
    name: &str,
    at: Vec3,
    half: Vec3,
    path: &str,
    fields: &[(&str, FieldValue)],
) -> EntityId {
    let e = w.spawn_named(name);
    w.insert(e, Transform::from_translation(at)).unwrap();
    w.insert(
        e,
        Collider {
            shape: ColliderShape::Box { half_extents: half },
            is_sensor: true,
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(e, script(path, fields)).unwrap();
    e
}

/// A 1 m cube scaled to `scale` with a Kinematic body and a script (a door, a
/// switch plate).
fn kinematic_cube(
    w: &mut World,
    name: &str,
    at: Vec3,
    scale: Vec3,
    sensor: bool,
    path: &str,
    fields: &[(&str, FieldValue)],
) -> EntityId {
    let e = w.spawn_named(name);
    w.insert(
        e,
        Transform {
            translation: at,
            scale,
            ..Transform::default()
        },
    )
    .unwrap();
    w.insert(
        e,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        e,
        Collider {
            is_sensor: sensor,
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(e, script(path, fields)).unwrap();
    e
}

/// A coin: a trigger ball tagged `coin` with the Collectible template.
fn coin(w: &mut World, name: &str, at: Vec3) -> EntityId {
    let c = w.spawn_named(name);
    w.insert(c, Transform::from_translation(at)).unwrap();
    w.insert(
        c,
        Collider {
            shape: ColliderShape::Sphere { radius: 0.5 },
            is_sensor: true,
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(c, Tags(vec!["coin".into()])).unwrap();
    w.insert(c, script("scripts/coin.spk", &[])).unwrap();
    c
}

/// What Create > Gameplay > Enemy makes, with `path`'s template (feet at `feet`).
fn enemy(w: &mut World, feet: Vec3, path: &str, fields: &[(&str, FieldValue)]) -> EntityId {
    let e = w.spawn_named("Enemy");
    w.insert(e, Transform::from_translation(feet + Vec3::Y))
        .unwrap();
    w.insert(
        e,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .unwrap();
    w.insert(
        e,
        Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.5,
                radius: 0.5,
            },
            ..Collider::default()
        },
    )
    .unwrap();
    w.insert(e, CharacterController::default()).unwrap();
    w.insert(e, Tags(vec!["enemy".into()])).unwrap();
    w.insert(e, script(path, fields)).unwrap();
    e
}

/// The spawn pad: a flat solid box at `at` (its top 5 cm above `at`), tagged
/// `spawn_point`, with the Spawn point template.
fn spawn_pad(w: &mut World, at: Vec3, fields: &[(&str, FieldValue)]) -> EntityId {
    let s = solid(
        w,
        "Spawn Point",
        at,
        Quat::IDENTITY,
        Vec3::new(1.0, 0.05, 1.0),
    );
    w.insert(s, Tags(vec!["spawn_point".into()])).unwrap();
    w.insert(s, script("scripts/spawn.spk", fields)).unwrap();
    s
}

fn int(sim: &Simulation, id: EntityId, name: &str) -> i64 {
    match sim.state.script_export(id, name) {
        Some(Value::Int(i)) => i,
        other => panic!("{name}: {other:?}"),
    }
}

fn flag(sim: &Simulation, id: EntityId, name: &str) -> bool {
    match sim.state.script_export(id, name) {
        Some(Value::Bool(b)) => b,
        other => panic!("{name}: {other:?}"),
    }
}

fn text(sim: &Simulation, id: EntityId, name: &str) -> String {
    match sim.state.script_export(id, name) {
        Some(Value::Str(s)) => s.to_string(),
        other => panic!("{name}: {other:?}"),
    }
}

fn logged(sim: &Simulation, needle: &str) -> bool {
    sim.state.log.entries().any(|e| e.message.contains(needle))
}

fn teleport(sim: &mut Simulation, id: EntityId, to: Vec3) {
    sim.state
        .world
        .get_mut::<Transform>(id)
        .unwrap()
        .translation = to;
}

/// Steps up to `frames` frames until `done`; whether it happened.
fn step_until(
    sim: &mut Simulation,
    frames: u32,
    mut done: impl FnMut(&Simulation) -> bool,
) -> bool {
    for _ in 0..frames {
        if done(sim) {
            return true;
        }
        sim.step_frames(1, DT);
    }
    done(sim)
}

#[test]
fn spawn_point_places_the_player_and_respawns_it() {
    let mut p = EntityId::INVALID;
    let mut spawn = EntityId::INVALID;
    let pad = Vec3::new(2.0, 0.05, 0.0);
    let mut sim = play(|w| {
        solid(
            w,
            "Floor",
            Vec3::new(0.0, -0.5, 0.0),
            Quat::IDENTITY,
            Vec3::new(5.0, 0.5, 5.0),
        );
        spawn = spawn_pad(w, pad, &[]);
        p = player(w, Vec3::new(-3.0, 0.0, 0.0), &[]);
    });
    // At start the player is moved onto the pad and drops onto it.
    sim.step_frames(40, DT);
    let on_pad = |sim: &Simulation| {
        let at = pos(sim, p);
        (at - Vec3::new(2.0, 1.1, 0.0)).length() < 0.1
    };
    assert!(on_pad(&sim), "standing on the pad: {}", pos(&sim, p));
    assert_eq!(int(&sim, spawn, "respawns"), 0, "placing is no respawn");

    // Off the edge: it falls below fall_height and comes back.
    teleport(&mut sim, p, Vec3::new(8.0, 1.0, 0.0));
    assert!(
        step_until(&mut sim, 400, |s| int(s, spawn, "respawns") == 1),
        "respawned after falling: {}",
        pos(&sim, p)
    );
    // The player sees it: a red flash over the screen and "Try again!".
    sim.step_frames(1, DT);
    let shows = |sim: &Simulation| {
        let flash = sim.state.ui.iter().any(|c| {
            matches!(c, ember_runtime::hud::UiCommand::Rect { size, color, .. }
                if size.x >= 1000.0 && color.x > 0.5 && color.w > 0.1)
        });
        let message = sim.state.ui.iter().any(|c| {
            matches!(c, ember_runtime::hud::UiCommand::Text { text, .. } if text == "Try again!")
        });
        (flash, message)
    };
    assert_eq!(shows(&sim), (true, true));
    sim.step_frames(30, DT);
    assert!(on_pad(&sim), "back on the pad: {}", pos(&sim, p));
    sim.step_frames(60, DT);
    assert_eq!(shows(&sim), (false, false), "gone after a moment");
    assert!(logged(&sim, "Fell off the level. Back to the spawn point"));
    // Past the protection after a respawn.
    sim.step_frames(90, DT);

    // At 0 health: respawned with its health back, and protected for a moment.
    sim.state
        .set_script_export(p, "health", Value::Float(0.0))
        .unwrap();
    sim.step_frames(2, DT);
    assert_eq!(int(&sim, spawn, "respawns"), 2);
    assert_eq!(float(&sim, p, "health"), 3.0, "health given back");
    sim.state
        .set_script_export(p, "health", Value::Float(1.0))
        .unwrap();
    sim.step_frames(2, DT);
    assert_eq!(float(&sim, p, "health"), 3.0, "protected after a respawn");
    sim.step_frames(120, DT);
    sim.state
        .set_script_export(p, "health", Value::Float(2.0))
        .unwrap();
    sim.step_frames(2, DT);
    assert_eq!(float(&sim, p, "health"), 2.0, "not protected for ever");

    // Asked by a script (a kill zone).
    teleport(&mut sim, p, Vec3::new(-3.0, 1.0, 0.0));
    sim.state
        .set_script_export(spawn, "respawn_now", Value::Bool(true))
        .unwrap();
    sim.step_frames(30, DT);
    assert_eq!(int(&sim, spawn, "respawns"), 3);
    assert!(!flag(&sim, spawn, "respawn_now"));
    assert!(on_pad(&sim), "{}", pos(&sim, p));
    assert_no_errors(&sim);
}

#[test]
fn a_rolling_ball_respawns_standing_still() {
    let mut b = EntityId::INVALID;
    let mut spawn = EntityId::INVALID;
    let mut sim = play(|w| {
        solid(
            w,
            "Floor",
            Vec3::new(0.0, -0.5, 0.0),
            Quat::IDENTITY,
            Vec3::new(5.0, 0.5, 5.0),
        );
        spawn = spawn_pad(w, Vec3::new(0.0, 0.05, 0.0), &[]);
        b = ball(w, Vec3::new(3.0, 0.0, 3.0));
    });
    sim.step_frames(30, DT);
    assert!(pos(&sim, b).with_y(0.0).length() < 0.1, "{}", pos(&sim, b));
    // Rolled off the edge.
    sim.state.input.press_key(Key::Right);
    let fell = step_until(&mut sim, 400, |s| int(s, spawn, "respawns") == 1);
    sim.state.input.release_key(Key::Right);
    assert!(fell, "never fell off: {}", pos(&sim, b));
    sim.step_frames(1, DT);
    let v = sim
        .state
        .world
        .get::<ember_runtime::core::Velocity>(b)
        .unwrap()
        .linear;
    assert!(v.with_y(0.0).length() < 0.5, "stopped: {v}");
    sim.step_frames(60, DT);
    assert!(pos(&sim, b).with_y(0.0).length() < 0.3, "{}", pos(&sim, b));
    assert_no_errors(&sim);
}

#[test]
fn kill_zones_respawn_the_player_at_the_last_checkpoint() {
    let mut p = EntityId::INVALID;
    let mut spawn = EntityId::INVALID;
    let mut first = EntityId::INVALID;
    let mut second = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        spawn = spawn_pad(w, Vec3::new(0.0, 0.05, 0.0), &[]);
        p = player(w, Vec3::new(0.0, 0.0, 2.0), &[]);
        let half = Vec3::new(1.5, 1.0, 0.3);
        first = trigger(
            w,
            "Checkpoint",
            Vec3::new(0.0, 1.0, -3.0),
            half,
            "scripts/checkpoint.spk",
            &[],
        );
        second = trigger(
            w,
            "Checkpoint 2",
            Vec3::new(0.0, 1.0, -5.5),
            half,
            "scripts/checkpoint.spk",
            &[],
        );
        trigger(
            w,
            "Kill Zone",
            Vec3::new(0.0, 0.15, -8.0),
            Vec3::new(3.0, 0.15, 1.0),
            "scripts/kill.spk",
            &[],
        );
    });
    sim.step_frames(30, DT);
    // Walk forward through both checkpoints into the kill zone.
    sim.state.input.press_key(Key::W);
    let respawned = step_until(&mut sim, 300, |s| int(s, spawn, "respawns") == 1);
    sim.state.input.release_key(Key::W);
    assert!(respawned, "never respawned: {}", pos(&sim, p));
    // The respawn says what killed the player.
    sim.step_frames(2, DT);
    let says = sim.state.ui.iter().any(|c| {
        matches!(c, ember_runtime::hud::UiCommand::Text { text, .. } if text == "Touched Kill Zone")
    });
    assert!(says, "the respawn names the kill zone");
    assert!(flag(&sim, first, "reached") && flag(&sim, second, "reached"));
    sim.step_frames(30, DT);
    let at = pos(&sim, p);
    assert!(
        (at - Vec3::new(0.0, at.y, -5.5)).length() < 0.3 && at.y > 0.5,
        "back at the last checkpoint, not the start: {at}"
    );
    assert!(logged(&sim, "Checkpoint!"));
    assert!(logged(&sim, "Touched Kill Zone. Back to the spawn point"));

    // Touching the first checkpoint again makes it the respawn point again.
    teleport(&mut sim, p, Vec3::new(0.0, 1.0, -3.0));
    sim.step_frames(5, DT);
    sim.state
        .set_script_export(spawn, "respawn_now", Value::Bool(true))
        .unwrap();
    sim.step_frames(30, DT);
    let at = pos(&sim, p);
    assert!(
        (at - Vec3::new(0.0, at.y, -3.0)).length() < 0.3,
        "the last checkpoint touched wins: {at}"
    );
    assert_no_errors(&sim);
}

#[test]
fn jump_pads_launch_walking_players_and_rolling_balls() {
    let mut p = EntityId::INVALID;
    let mut b = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::new(0.0, 0.0, 2.0), &[]);
        b = ball(w, Vec3::new(8.0, 0.0, 2.0));
        // Pads under each, reaching 0.6 m up, so standing on the floor is touching them.
        for x in [0.0, 8.0] {
            trigger(
                w,
                "Jump Pad",
                Vec3::new(x, 0.3, 2.0),
                Vec3::new(1.0, 0.3, 1.0),
                "scripts/jump_pad.spk",
                &[("launch_speed", FieldValue::Float(10.0))],
            );
        }
    });
    let mut player_peak: f32 = 0.0;
    let mut ball_peak: f32 = 0.0;
    for _ in 0..90 {
        sim.step_frames(1, DT);
        player_peak = player_peak.max(pos(&sim, p).y);
        ball_peak = ball_peak.max(pos(&sim, b).y);
    }
    // 10 m/s up is about 5 m high (less gravity scaling and air friction).
    assert!(
        player_peak > 3.5,
        "the walking player was launched: {player_peak}"
    );
    assert!(
        ball_peak > 3.0,
        "the rolling ball was launched: {ball_peak}"
    );
    assert_no_errors(&sim);
}

/// A pad with a Target Height throws the player about that high, whatever
/// its Launch Speed says.
#[test]
fn jump_pads_throw_to_their_target_height() {
    let mut p = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::new(0.0, 0.0, 2.0), &[]);
        trigger(
            w,
            "Jump Pad",
            Vec3::new(0.0, 0.3, 2.0),
            Vec3::new(1.0, 0.3, 1.0),
            "scripts/jump_pad.spk",
            &[
                ("launch_speed", FieldValue::Float(30.0)),
                ("target_height", FieldValue::Float(3.0)),
            ],
        );
    });
    let start = pos(&sim, p).y;
    let mut peak: f32 = start;
    for _ in 0..120 {
        sim.step_frames(1, DT);
        peak = peak.max(pos(&sim, p).y);
    }
    let rise = peak - start;
    assert!((2.3..3.6).contains(&rise), "thrown {rise} m up, not 3 m");
    assert_no_errors(&sim);
}

#[test]
fn a_kill_zone_without_a_spawn_point_restarts_the_level() {
    let mut sim = play_level(|w| {
        floor(w);
        player(w, Vec3::ZERO, &[]);
        trigger(
            w,
            "Kill Zone",
            Vec3::new(0.0, 0.15, -3.0),
            Vec3::new(3.0, 0.15, 1.0),
            "scripts/kill.spk",
            &[],
        );
    });
    sim.step_frames(10, DT);
    // Something the level file does not have: gone after a restart.
    let marker = sim.state.world.spawn_named("Marker");
    sim.state.input.press_key(Key::W);
    let restarted = step_until(&mut sim, 200, |s| !s.state.world.contains(marker));
    sim.state.input.release_key(Key::W);
    assert!(restarted, "the level was not restarted");
    assert!(logged(
        &sim,
        "there is no Spawn point, so the level restarts"
    ));
    sim.step_frames(10, DT);
    let p = sim.state.world.find_by_name("Player").unwrap();
    let at = pos(&sim, p);
    assert!(at.z > -0.5, "the player starts over: {at}");
    assert_no_errors(&sim);
}

#[test]
fn the_goal_waits_for_the_coins_and_tells_the_game_rules() {
    let mut p = EntityId::INVALID;
    let mut goal = EntityId::INVALID;
    let mut rules = EntityId::INVALID;
    let mut c = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        goal = trigger(
            w,
            "Goal",
            Vec3::new(0.0, 1.0, -3.0),
            Vec3::new(1.5, 1.0, 0.3),
            "scripts/goal.spk",
            &[("need_all_coins", FieldValue::Bool(true))],
        );
        w.insert(goal, Tags(vec!["goal".into()])).unwrap();
        c = coin(w, "Coin", Vec3::new(5.0, 0.5, 5.0));
        rules = w.spawn_named("Game Rules");
        w.insert(rules, Tags(vec!["game_rules".into()])).unwrap();
        w.insert(rules, script("scripts/rules.spk", &[])).unwrap();
    });
    sim.step_frames(10, DT);
    // Through the goal with a coin left: not yet.
    hold(&mut sim, Key::W, 40);
    assert!(logged(&sim, "Collect all the coins first (1 left)"));
    assert!(!flag(&sim, goal, "reached"));
    assert!(!flag(&sim, rules, "won"));

    // Pick the coin up: a point, but the level is won at the goal, not by the
    // last coin.
    teleport(&mut sim, p, Vec3::new(5.0, 1.0, 5.0));
    sim.step_frames(10, DT);
    assert!(!sim.state.world.contains(c), "collected");
    assert_eq!(int(&sim, rules, "score"), 1);
    assert!(
        !flag(&sim, rules, "won"),
        "a level with a goal is won there"
    );

    // Now the goal counts.
    teleport(&mut sim, p, Vec3::new(0.0, 1.0, 0.0));
    sim.step_frames(5, DT);
    hold(&mut sim, Key::W, 40);
    assert!(flag(&sim, goal, "reached"));
    assert!(flag(&sim, rules, "won") && !flag(&sim, rules, "lost"));
    assert_eq!(sim.state.time.time_scale, 0.0, "the game stops");
    assert!(logged(&sim, "You win!"));
    assert_no_errors(&sim);
}

#[test]
fn a_goal_without_game_rules_shows_you_win_and_restarts() {
    let mut sim = play_level(|w| {
        floor(w);
        player(w, Vec3::ZERO, &[]);
        trigger(
            w,
            "Goal",
            Vec3::new(0.0, 1.0, -3.0),
            Vec3::new(1.5, 1.0, 0.3),
            "scripts/goal.spk",
            &[],
        );
    });
    sim.step_frames(10, DT);
    let goal = sim.state.world.find_by_name("Goal").unwrap();
    hold(&mut sim, Key::W, 40);
    assert!(flag(&sim, goal, "reached"));
    assert!(!sim.state.ui.is_empty(), "draws \"You win!\"");
    hold(&mut sim, Key::R, 1);
    sim.step_frames(2, DT);
    let goal = sim.state.world.find_by_name("Goal").unwrap();
    assert!(!flag(&sim, goal, "reached"), "restarted");
    assert_no_errors(&sim);
}

/// A HUD canvas with the texts Game rules fill.
fn hud(w: &mut World) -> [EntityId; 3] {
    use ember_runtime::core::{UiCanvas, UiRect, UiText};
    let canvas = w.spawn_named("HUD");
    w.insert(canvas, UiCanvas::default()).unwrap();
    ["Score Text", "Timer Text", "Message Text"].map(|name| {
        let t = w.spawn_named(name);
        w.insert(t, UiRect::default()).unwrap();
        w.insert(t, UiText::default()).unwrap();
        w.set_parent(t, Some(canvas)).unwrap();
        t
    })
}

fn ui_text(sim: &Simulation, id: EntityId) -> (String, bool) {
    let w = &sim.state.world;
    (
        w.get::<ember_runtime::core::UiText>(id)
            .unwrap()
            .text
            .clone(),
        w.get::<ember_runtime::core::UiRect>(id).unwrap().visible,
    )
}

#[test]
fn game_rules_count_the_score_time_out_and_restart() {
    let mut sim = play_level(|w| {
        floor(w);
        player(w, Vec3::ZERO, &[]);
        coin(w, "Coin", Vec3::new(3.0, 0.5, 0.0));
        coin(w, "Coin 2", Vec3::new(-6.0, 0.5, -6.0));
        let rules = w.spawn_named("Game Rules");
        w.insert(rules, Tags(vec!["game_rules".into()])).unwrap();
        let [score, timer, message] = hud(w);
        w.insert(
            rules,
            script(
                "scripts/rules.spk",
                &[
                    ("time_limit", FieldValue::Float(1.0)),
                    ("points_per_coin", FieldValue::Int(5)),
                    ("show_score", FieldValue::Bool(true)),
                    ("score_label", FieldValue::Entity(score)),
                    ("timer_label", FieldValue::Entity(timer)),
                    ("message_label", FieldValue::Entity(message)),
                ],
            ),
        )
        .unwrap();
        // Texts of another HUD with the same names are not the rules' texts.
        hud(w);
    });
    let find = |sim: &Simulation, name: &str| sim.state.world.find_by_name(name).unwrap();
    sim.step_frames(5, DT);
    let rules = find(&sim, "Game Rules");
    let label = |sim: &Simulation, rules: EntityId, name: &str| match sim
        .state
        .script_export(rules, name)
    {
        Some(Value::Entity(e)) => EntityId(e),
        other => panic!("{name}: {other:?}"),
    };
    let (score, timer, message) = (
        label(&sim, rules, "score_label"),
        label(&sim, rules, "timer_label"),
        label(&sim, rules, "message_label"),
    );
    assert_eq!(ui_text(&sim, score).0, "Score 0   Coins 0 / 2");
    assert_eq!(ui_text(&sim, timer).0, "0:01");
    assert!(!ui_text(&sim, message).1, "no message yet");

    // A coin is worth 5 points.
    let p = find(&sim, "Player");
    teleport(&mut sim, p, Vec3::new(3.0, 1.0, 0.0));
    sim.step_frames(5, DT);
    assert_eq!(int(&sim, rules, "score"), 5);
    assert_eq!(ui_text(&sim, score).0, "Score 5   Coins 1 / 2");

    // The time runs out: lost, and the game stops.
    sim.step_frames(60, DT);
    assert!(flag(&sim, rules, "lost") && !flag(&sim, rules, "won"));
    assert_eq!(
        ui_text(&sim, message),
        ("Time's up!\nPress R to play again".to_string(), true)
    );
    assert_eq!(ui_text(&sim, timer).0, "0:00");
    assert_eq!(sim.state.time.time_scale, 0.0);

    // R plays again: everything back as it was, running.
    hold(&mut sim, Key::R, 1);
    sim.step_frames(3, DT);
    let rules = find(&sim, "Game Rules");
    assert!(!flag(&sim, rules, "lost"));
    assert_eq!(int(&sim, rules, "score"), 0);
    assert_eq!(
        sim.state.world.find_by_tag("coin").len(),
        2,
        "the coins are back"
    );
    assert_eq!(sim.state.time.time_scale, 1.0);
    let rules = find(&sim, "Game Rules");
    assert!(!ui_text(&sim, label(&sim, rules, "message_label")).1);
    assert_no_errors(&sim);
}

#[test]
fn game_rules_name_the_collectibles_and_show_the_score_only_when_asked() {
    let mut sim = play_level(|w| {
        floor(w);
        player(w, Vec3::ZERO, &[]);
        coin(w, "Gem", Vec3::new(3.0, 0.5, 0.0));
        coin(w, "Gem (2)", Vec3::new(-6.0, 0.5, -6.0));
        let rules = w.spawn_named("Game Rules");
        let [score, timer, message] = hud(w);
        w.insert(
            rules,
            script(
                "scripts/rules.spk",
                &[
                    ("collectible_name", FieldValue::Str("Gems".into())),
                    ("show_timer", FieldValue::Bool(false)),
                    ("score_label", FieldValue::Entity(score)),
                    ("timer_label", FieldValue::Entity(timer)),
                    ("message_label", FieldValue::Entity(message)),
                ],
            ),
        )
        .unwrap();
    });
    sim.step_frames(5, DT);
    let score = sim.state.world.find_by_name("Score Text").unwrap();
    let timer = sim.state.world.find_by_name("Timer Text").unwrap();
    assert_eq!(ui_text(&sim, score).0, "Gems 0 / 2", "no score in front");
    assert!(!ui_text(&sim, timer).1, "the timer text is hidden");
    assert_no_errors(&sim);
}

#[test]
fn game_rules_win_with_every_coin_and_lose_lives_or_falls() {
    // Every coin collected (no goal): won, the message drawn without HUD texts.
    let mut p = EntityId::INVALID;
    let mut rules = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        coin(w, "Coin", Vec3::new(3.0, 0.5, 0.0));
        rules = w.spawn_named("Game Rules");
        w.insert(rules, script("scripts/rules.spk", &[])).unwrap();
    });
    sim.step_frames(5, DT);
    assert!(!sim.state.ui.is_empty(), "draws its own score");
    assert!(!flag(&sim, rules, "won"));
    teleport(&mut sim, p, Vec3::new(3.0, 1.0, 0.0));
    sim.step_frames(5, DT);
    assert!(flag(&sim, rules, "won"));
    assert!(logged(&sim, "You win!"));
    assert_no_errors(&sim);

    // Two lives: the second fall is the end.
    let mut spawn = EntityId::INVALID;
    let mut sim = play(|w| {
        solid(
            w,
            "Floor",
            Vec3::new(0.0, -0.5, 0.0),
            Quat::IDENTITY,
            Vec3::new(5.0, 0.5, 5.0),
        );
        spawn = spawn_pad(w, Vec3::new(0.0, 0.05, 0.0), &[]);
        p = player(w, Vec3::ZERO, &[]);
        rules = w.spawn_named("Game Rules");
        w.insert(
            rules,
            script("scripts/rules.spk", &[("lives", FieldValue::Int(2))]),
        )
        .unwrap();
    });
    sim.step_frames(5, DT);
    teleport(&mut sim, p, Vec3::new(8.0, 1.0, 0.0));
    assert!(step_until(&mut sim, 400, |s| int(s, spawn, "respawns") == 1));
    sim.step_frames(5, DT);
    assert!(!flag(&sim, rules, "lost"), "one life left");
    teleport(&mut sim, p, Vec3::new(8.0, 1.0, 0.0));
    assert!(step_until(&mut sim, 400, |s| flag(s, rules, "lost")));
    assert!(logged(&sim, "Out of lives!"));
    assert_no_errors(&sim);

    // Without a spawn point, falling off loses.
    let mut sim = play(|w| {
        solid(
            w,
            "Floor",
            Vec3::new(0.0, -0.5, 0.0),
            Quat::IDENTITY,
            Vec3::new(5.0, 0.5, 5.0),
        );
        p = player(w, Vec3::ZERO, &[]);
        rules = w.spawn_named("Game Rules");
        w.insert(rules, script("scripts/rules.spk", &[])).unwrap();
    });
    sim.step_frames(5, DT);
    teleport(&mut sim, p, Vec3::new(8.0, 1.0, 0.0));
    assert!(step_until(&mut sim, 400, |s| flag(s, rules, "lost")));
    assert!(logged(&sim, "You fell off!"));
    assert_no_errors(&sim);
}

#[test]
fn enemy_chaser_runs_at_the_player_and_hurts_with_a_cooldown() {
    let mut p = EntityId::INVALID;
    let mut e = EntityId::INVALID;
    let mut far = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(
            w,
            Vec3::ZERO,
            &[
                ("health", FieldValue::Float(10.0)),
                ("invulnerable_time", FieldValue::Float(0.0)),
            ],
        );
        e = enemy(
            w,
            Vec3::new(6.0, 0.0, 0.0),
            "scripts/chaser.spk",
            &[
                ("knockback", FieldValue::Float(0.0)),
                ("start_delay", FieldValue::Float(0.5)),
            ],
        );
        far = enemy(w, Vec3::new(0.0, 0.0, -25.0), "scripts/chaser.spk", &[]);
    });
    assert!(
        step_until(&mut sim, 300, |s| float(s, p, "health") < 10.0),
        "never hit: enemy at {}",
        pos(&sim, e)
    );
    assert_eq!(float(&sim, p, "health"), 9.0);
    assert!(flag(&sim, e, "chasing"));
    // It waited `start_delay` before chasing: 6 m at 2.5 m/s is under 3 s.
    assert!(sim.state.time.elapsed >= 0.5, "{}", sim.state.time.elapsed);
    // Faces the player (-X).
    let facing = sim.state.world.global_transform(e).to_transform().rotation * Vec3::NEG_Z;
    assert!(facing.x < -0.9, "faces the player: {facing}");
    // One hit every two seconds.
    sim.step_frames(110, DT);
    assert_eq!(float(&sim, p, "health"), 9.0, "cooling down");
    sim.step_frames(20, DT);
    assert_eq!(float(&sim, p, "health"), 8.0, "hit again");
    // The far one never saw the player.
    assert!(!flag(&sim, far, "chasing"));
    assert!(
        (pos(&sim, far) - Vec3::new(0.0, 1.0, -25.0)).length() < 0.1,
        "{}",
        pos(&sim, far)
    );
    // With knockback the player is thrown away.
    sim.state
        .set_script_export(e, "knockback", Value::Float(6.0))
        .unwrap();
    let before = float(&sim, p, "health");
    let standing = pos(&sim, p);
    assert!(step_until(&mut sim, 150, |s| float(s, p, "health") < before));
    sim.step_frames(15, DT);
    assert!(
        pos(&sim, p).with_y(0.0).distance(standing.with_y(0.0)) > 0.8,
        "knocked back: from {standing} to {}",
        pos(&sim, p)
    );
    assert_no_errors(&sim);
}

#[test]
fn game_rules_show_health_and_say_what_you_wrote() {
    let mut p = EntityId::INVALID;
    let mut rules = EntityId::INVALID;
    let mut label = EntityId::INVALID;
    let mut message = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        let canvas = w.spawn_named("HUD");
        w.insert(canvas, ember_runtime::core::ui::UiCanvas::default())
            .unwrap();
        for (name, slot) in [("Score", &mut label), ("Message", &mut message)] {
            let e = w.spawn_named(name);
            w.set_parent(e, Some(canvas)).unwrap();
            w.insert(e, ember_runtime::core::ui::UiRect::default())
                .unwrap();
            w.insert(e, ember_runtime::core::ui::UiText::default())
                .unwrap();
            *slot = e;
        }
        rules = w.spawn_named("Game Rules");
        w.insert(
            rules,
            script(
                "scripts/rules.spk",
                &[
                    ("show_health", FieldValue::Bool(true)),
                    ("win_text", FieldValue::Str("Crystal secured!".into())),
                    ("show_restart_hint", FieldValue::Bool(false)),
                    ("score_label", FieldValue::Entity(label)),
                    ("message_label", FieldValue::Entity(message)),
                ],
            ),
        )
        .unwrap();
    });
    sim.step_frames(5, DT);
    let shown = |sim: &Simulation, e: EntityId| {
        sim.state
            .world
            .get::<ember_runtime::core::ui::UiText>(e)
            .map(|t| t.text.clone())
            .unwrap_or_default()
    };
    assert!(
        shown(&sim, label).contains("Health 3"),
        "{}",
        shown(&sim, label)
    );
    sim.state
        .set_script_export(p, "health", Value::Float(1.5))
        .unwrap();
    sim.step_frames(2, DT);
    assert!(
        shown(&sim, label).contains("Health 2"),
        "rounded up: {}",
        shown(&sim, label)
    );
    sim.state
        .set_script_export(rules, "won", Value::Bool(true))
        .unwrap();
    sim.step_frames(2, DT);
    assert_eq!(shown(&sim, message), "Crystal secured!", "no restart hint");
    assert_no_errors(&sim);
}

#[test]
fn enemy_difficulty_scales_its_speed_sight_and_patience() {
    let mut ids = Vec::new();
    let sim = play(|w| {
        floor(w);
        for (i, level) in ["Easy", "Normal", "Hard"].into_iter().enumerate() {
            ids.push(enemy(
                w,
                Vec3::new(i as f32 * 5.0, 0.0, -30.0),
                "scripts/chaser.spk",
                &[("difficulty", FieldValue::Str(level.into()))],
            ));
        }
    });
    let speeds: Vec<f64> = ids.iter().map(|&e| float(&sim, e, "speed")).collect();
    let sights: Vec<f64> = ids.iter().map(|&e| float(&sim, e, "sight_range")).collect();
    let delays: Vec<f64> = ids.iter().map(|&e| float(&sim, e, "start_delay")).collect();
    // Normal is fair by default: slower than the player (6 m/s), a short
    // look, a moment before the first chase.
    assert!(
        (speeds[1] - 2.5).abs() < 1e-6 && (sights[1] - 8.0).abs() < 1e-6,
        "{speeds:?} {sights:?}"
    );
    assert!(delays[1] >= 3.0, "{delays:?}");
    assert!(speeds[0] < speeds[1] && speeds[1] < speeds[2], "{speeds:?}");
    assert!(sights[0] < sights[1] && sights[1] < sights[2], "{sights:?}");
    assert!(delays[0] > delays[1] && delays[1] > delays[2], "{delays:?}");
    assert!(
        speeds[2] < 6.0,
        "even Hard is slower than the player: {speeds:?}"
    );
    assert_no_errors(&sim);
}

#[test]
fn enemy_chaser_finds_its_way_around_a_wall_on_a_navmesh() {
    let mut p = EntityId::INVALID;
    let mut e = EntityId::INVALID;
    let mut sim = play(|w| {
        solid(
            w,
            "Floor",
            Vec3::new(0.0, -0.5, 0.0),
            Quat::IDENTITY,
            Vec3::new(10.0, 0.5, 10.0),
        );
        // A wall between them, open at its +Z end.
        solid(
            w,
            "Wall",
            Vec3::new(0.0, 1.5, -3.0),
            Quat::IDENTITY,
            Vec3::new(0.25, 1.5, 7.0),
        );
        let nav = w.spawn_named("NavMesh");
        w.insert(nav, Transform::default()).unwrap();
        w.insert(nav, ember_runtime::core::NavMeshSurface::default())
            .unwrap();
        p = player(
            w,
            Vec3::new(-3.0, 0.0, 0.0),
            &[
                ("health", FieldValue::Float(10.0)),
                ("invulnerable_time", FieldValue::Float(0.0)),
            ],
        );
        e = enemy(
            w,
            Vec3::new(3.0, 0.0, 0.0),
            "scripts/chaser.spk",
            &[("knockback", FieldValue::Float(0.0))],
        );
    });
    let mut widest = 0.0f32;
    let hit = step_until(&mut sim, 600, |s| {
        widest = widest.max(pos(s, e).z);
        float(s, p, "health") < 10.0
    });
    assert!(hit, "never got around the wall: enemy at {}", pos(&sim, e));
    assert!(widest > 3.5, "went around the end of the wall: {widest}");
    assert_no_errors(&sim);
}

#[test]
fn enemy_patrol_walks_its_route_chases_and_returns() {
    let mut p = EntityId::INVALID;
    let mut e = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[("health", FieldValue::Float(100.0))]);
        let route = w.spawn_named("Route");
        w.insert(
            route,
            Transform::from_translation(Vec3::new(0.0, 0.0, -10.0)),
        )
        .unwrap();
        for (name, x) in [("Stop 1", -3.0), ("Stop 2", 3.0)] {
            let stop = w.spawn_named(name);
            w.insert(stop, Transform::from_translation(Vec3::new(x, 0.0, 0.0)))
                .unwrap();
            w.set_parent(stop, Some(route)).unwrap();
        }
        e = enemy(
            w,
            Vec3::new(-3.0, 0.0, -10.0),
            "scripts/patrol.spk",
            &[
                ("route", FieldValue::Entity(route)),
                ("knockback", FieldValue::Float(0.0)),
            ],
        );
    });
    // There and back again.
    assert!(
        step_until(&mut sim, 400, |s| pos(s, e).x > 2.4),
        "reached the second stop: {}",
        pos(&sim, e)
    );
    assert!(
        step_until(&mut sim, 400, |s| pos(s, e).x < -2.4),
        "back at the first stop: {}",
        pos(&sim, e)
    );
    assert_eq!(text(&sim, e, "state_name"), "Patrol");
    assert!((pos(&sim, e).z + 10.0).abs() < 0.3, "on its route");

    // The player comes near: chase.
    let at = pos(&sim, e);
    teleport(&mut sim, p, at + Vec3::new(0.0, 0.0, 4.0));
    sim.step_frames(3, DT);
    assert_eq!(text(&sim, e, "state_name"), "Chase");
    sim.step_frames(30, DT);
    assert!(
        pos(&sim, e).z > at.z + 1.0,
        "runs at the player: {}",
        pos(&sim, e)
    );
    assert!(
        step_until(&mut sim, 120, |s| float(s, p, "health") < 100.0),
        "and hits"
    );

    // The player gets away: back to the route, then patrolling again.
    teleport(&mut sim, p, Vec3::new(0.0, 1.0, 15.0));
    sim.step_frames(3, DT);
    assert_eq!(text(&sim, e, "state_name"), "Return");
    assert!(
        step_until(&mut sim, 400, |s| text(s, e, "state_name") == "Patrol"),
        "returned: {}",
        pos(&sim, e)
    );
    assert!(
        (pos(&sim, e).z + 10.0).abs() < 0.6,
        "on its route: {}",
        pos(&sim, e)
    );
    assert_no_errors(&sim);

    // Without a route: back and forth along its own X axis.
    let mut sim = play(|w| {
        floor(w);
        player(w, Vec3::new(0.0, 0.0, 10.0), &[]);
        e = enemy(
            w,
            Vec3::new(0.0, 0.0, -10.0),
            "scripts/patrol.spk",
            &[("patrol_distance", FieldValue::Float(4.0))],
        );
    });
    assert!(step_until(&mut sim, 300, |s| pos(s, e).x > 3.4));
    assert!(step_until(&mut sim, 400, |s| pos(s, e).x < 0.6));
    assert_no_errors(&sim);
}

#[test]
fn doors_open_with_the_key_or_a_switch() {
    let mut p = EntityId::INVALID;
    let mut door = EntityId::INVALID;
    let mut key = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        door = kinematic_cube(
            w,
            "Door",
            Vec3::new(0.0, 1.5, -3.0),
            Vec3::new(3.0, 3.0, 0.5),
            false,
            "scripts/door.spk",
            &[],
        );
        key = coin(w, "Key", Vec3::new(5.0, 0.5, 5.0));
    });
    sim.step_frames(10, DT);
    // Locked.
    hold(&mut sim, Key::W, 40);
    assert!(logged(&sim, "Locked: find the Key"));
    sim.step_frames(60, DT);
    assert!((pos(&sim, door).y - 1.5).abs() < 0.01, "still shut");
    // Pick up the key, walk into the door again: it slides up by its height.
    teleport(&mut sim, p, Vec3::new(5.0, 1.0, 5.0));
    sim.step_frames(10, DT);
    assert!(!sim.state.world.contains(key));
    teleport(&mut sim, p, Vec3::new(0.0, 1.0, 0.0));
    sim.step_frames(5, DT);
    hold(&mut sim, Key::W, 40);
    assert!(flag(&sim, door, "open"));
    sim.step_frames(70, DT);
    assert!(
        (pos(&sim, door).y - 4.5).abs() < 0.01,
        "open: {}",
        pos(&sim, door)
    );
    assert_no_errors(&sim);

    // A swinging door opened by a pressure plate, closing when it is released.
    let mut plate = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        plate = kinematic_cube(
            w,
            "Plate",
            Vec3::new(4.0, 0.05, 0.0),
            Vec3::new(2.0, 0.1, 2.0),
            true,
            "scripts/switch.spk",
            &[],
        );
        door = kinematic_cube(
            w,
            "Door",
            Vec3::new(0.0, 1.5, -6.0),
            Vec3::new(2.0, 3.0, 0.2),
            false,
            "scripts/door.spk",
            &[
                ("switch", FieldValue::Entity(plate)),
                ("swing", FieldValue::Bool(true)),
                ("stay_open", FieldValue::Bool(false)),
                ("open_time", FieldValue::Float(0.5)),
            ],
        );
    });
    sim.step_frames(10, DT);
    assert!(!flag(&sim, plate, "pressed"));
    teleport(&mut sim, p, Vec3::new(4.0, 1.0, 0.0));
    sim.step_frames(5, DT);
    assert!(flag(&sim, plate, "pressed"), "standing on the plate");
    sim.step_frames(40, DT);
    assert!(
        pos(&sim, plate).y < 0.01,
        "the plate sank: {}",
        pos(&sim, plate)
    );
    let swung = sim.state.world.global_transform(door).to_transform();
    let facing = swung.rotation * Vec3::Z;
    assert!(facing.x.abs() > 0.99, "swung 90°: {facing}");
    // On its hinge (the left edge, x = -1): the centre moved to the hinge's side.
    assert!(
        (swung.translation - Vec3::new(-1.0, 1.5, -6.0 - 1.0)).length() < 0.05
            || (swung.translation - Vec3::new(-1.0, 1.5, -6.0 + 1.0)).length() < 0.05,
        "turned on its left edge: {}",
        swung.translation
    );
    teleport(&mut sim, p, Vec3::new(-4.0, 1.0, 0.0));
    sim.step_frames(5, DT);
    assert!(!flag(&sim, plate, "pressed"), "released");
    sim.step_frames(40, DT);
    assert!(
        (pos(&sim, door) - Vec3::new(0.0, 1.5, -6.0)).length() < 0.01,
        "closed again: {}",
        pos(&sim, door)
    );
    assert!(
        (pos(&sim, plate).y - 0.05).abs() < 0.001,
        "the plate came up"
    );
    assert_no_errors(&sim);
}

#[test]
fn toggle_switches_flip_on_every_step() {
    let mut p = EntityId::INVALID;
    let mut button = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        button = kinematic_cube(
            w,
            "Button",
            Vec3::new(4.0, 0.05, 0.0),
            Vec3::new(2.0, 0.1, 2.0),
            false,
            "scripts/switch.spk",
            &[("toggle", FieldValue::Bool(true))],
        );
    });
    sim.step_frames(10, DT);
    let mut expected = false;
    for _ in 0..3 {
        teleport(&mut sim, p, Vec3::new(4.0, 1.2, 0.0));
        sim.step_frames(20, DT);
        expected = !expected;
        assert_eq!(flag(&sim, button, "pressed"), expected, "stepped on");
        teleport(&mut sim, p, Vec3::new(-4.0, 1.0, 0.0));
        sim.step_frames(20, DT);
        assert_eq!(flag(&sim, button, "pressed"), expected, "stays");
    }
    assert_no_errors(&sim);
}

#[test]
fn spinners_turn_around_any_axis() {
    let mut fan = EntityId::INVALID;
    let mut sim = play(|w| {
        fan = kinematic_cube(
            w,
            "Fan",
            Vec3::new(0.0, 2.0, 0.0),
            Vec3::new(3.0, 0.2, 0.2),
            false,
            "scripts/spinner.spk",
            &[
                ("axis", FieldValue::Str("Forward".into())),
                ("speed", FieldValue::Float(90.0)),
            ],
        );
    });
    sim.step_frames(60, DT);
    let r = sim
        .state
        .world
        .global_transform(fan)
        .to_transform()
        .rotation;
    let arm = r * Vec3::X;
    assert!(
        arm.y > 0.99,
        "a quarter turn around Forward (Z) in a second: {arm}"
    );
    assert_no_errors(&sim);
    // Reverse turns the other way; Up (the default) turns around Y.
    let mut sim = play(|w| {
        fan = kinematic_cube(
            w,
            "Fan",
            Vec3::new(0.0, 2.0, 0.0),
            Vec3::new(3.0, 0.2, 0.2),
            false,
            "scripts/spinner.spk",
            &[
                ("speed", FieldValue::Float(90.0)),
                ("reverse", FieldValue::Bool(true)),
            ],
        );
    });
    sim.step_frames(60, DT);
    let r = sim
        .state
        .world
        .global_transform(fan)
        .to_transform()
        .rotation;
    let arm = r * Vec3::X;
    assert!(arm.z > 0.99, "a quarter turn back around Y: {arm}");
    assert_no_errors(&sim);
}

#[test]
fn templates_without_their_partners_say_what_to_add() {
    // No player at all.
    let mut sim = play(|w| {
        floor(w);
        spawn_pad(w, Vec3::new(0.0, 0.05, 0.0), &[]);
        enemy(w, Vec3::new(3.0, 0.0, 0.0), "scripts/chaser.spk", &[]);
        kinematic_cube(
            w,
            "Plate",
            Vec3::new(-3.0, 0.05, 0.0),
            Vec3::new(2.0, 0.1, 2.0),
            true,
            "scripts/switch.spk",
            &[],
        );
        kinematic_cube(
            w,
            "Door",
            Vec3::new(0.0, 1.5, -6.0),
            Vec3::new(2.0, 3.0, 0.2),
            false,
            "scripts/door.spk",
            &[],
        );
        let rules = w.spawn_named("Game Rules");
        w.insert(rules, script("scripts/rules.spk", &[])).unwrap();
    });
    sim.step_frames(30, DT);
    assert!(logged(&sim, "Spawn point: nothing is tagged \"player\""));
    assert!(logged(&sim, "Enemy: nothing is tagged \"player\""));
    assert!(logged(&sim, "Plate: nothing is tagged \"player\""));
    assert!(logged(
        &sim,
        "there is no entity named \"Key\", so the door opens without a key"
    ));
    assert_no_errors(&sim);

    // A checkpoint without a spawn point, a kill zone in a scene never saved.
    let mut sim = play(|w| {
        floor(w);
        player(w, Vec3::ZERO, &[]);
        trigger(
            w,
            "Checkpoint",
            Vec3::new(0.0, 1.0, -2.0),
            Vec3::new(1.5, 1.0, 0.3),
            "scripts/checkpoint.spk",
            &[],
        );
        trigger(
            w,
            "Kill Zone",
            Vec3::new(0.0, 0.15, -4.0),
            Vec3::new(3.0, 0.15, 1.0),
            "scripts/kill.spk",
            &[],
        );
    });
    sim.step_frames(5, DT);
    hold(&mut sim, Key::W, 60);
    assert!(logged(&sim, "Checkpoint: there is no Spawn point"));
    assert!(logged(&sim, "Kill zone: this scene was never saved"));
    assert_no_errors(&sim);
}

/// A player script of the user's own without `health`: the spawn point says so once
/// (checking with `has_field`, no error) and still respawns falls.
#[test]
fn a_player_without_health_still_respawns() {
    let mut p = EntityId::INVALID;
    let mut spawn = EntityId::INVALID;
    let mut sim = play(|w| {
        solid(
            w,
            "Floor",
            Vec3::new(0.0, -0.5, 0.0),
            Quat::IDENTITY,
            Vec3::new(5.0, 0.5, 5.0),
        );
        spawn = spawn_pad(w, Vec3::new(0.0, 0.05, 0.0), &[]);
        p = player(w, Vec3::ZERO, &[]);
        w.insert(p, script("scripts/plain.spk", &[])).unwrap();
    });
    sim.step_frames(30, DT);
    teleport(&mut sim, p, Vec3::new(8.0, 1.0, 0.0));
    assert!(step_until(&mut sim, 400, |s| int(s, spawn, "respawns") == 1));
    let errors = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .count();
    assert_eq!(
        errors, 0,
        "the spawn point asks with `has_field` instead of failing"
    );
    assert!(logged(&sim, "has no `health` field"));
    let said = sim
        .state
        .log
        .entries()
        .filter(|e| e.message.contains("has no `health` field"))
        .count();
    assert_eq!(said, 1, "said once, not every frame");
}

/// A level made in the editor with Create > Gameplay > Game Rules + HUD and
/// Title Screen, saved at [`LEVEL`] so R restarts it, on a 1280×720 screen.
fn title_level() -> (tempfile::TempDir, SceneFile) {
    use ember_editor::core::{EditorCore, GameplayPreset};
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.manifest.name = "Sky Hopper".into();
    core.create_gameplay(GameplayPreset::GameRules, Vec3::ZERO, None)
        .unwrap();
    core.create_gameplay(GameplayPreset::TitleScreen, Vec3::ZERO, None)
        .unwrap();
    let scene = SceneFile::from_world(&core.world, "Level", SceneSettings::default());
    (dir, scene)
}

fn play_title_level(dir: &tempfile::TempDir, scene: &SceneFile) -> Simulation {
    use ember_runtime::core::assets::FsAssetSource;
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    let mut sim = Simulation::new(
        scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.set_scene_path(LEVEL);
    sim.set_scene_override(LEVEL, scene.clone()).unwrap();
    sim.state.screen_size = Vec2::new(1280.0, 720.0);
    sim.start();
    sim.step_frames(2, DT);
    sim
}

/// Presses and releases `key` (one frame each).
fn tap(sim: &mut Simulation, key: Key) {
    hold(sim, key, 1);
    sim.step_frames(1, DT);
}

fn focused(sim: &Simulation) -> Option<String> {
    sim.state
        .ui_system
        .focused()
        .map(|e| sim.state.world.name(e).to_string())
}

/// Whether the UI element called `name` is laid out (visible with its parents).
fn shown(sim: &Simulation, name: &str) -> bool {
    let e = sim.state.world.find_by_name(name).unwrap();
    sim.state
        .ui_system
        .layout()
        .is_some_and(|l| l.index_of(e).is_some())
}

fn click_on(sim: &mut Simulation, name: &str) {
    use ember_runtime::core::input::MouseButton;
    let e = sim.state.world.find_by_name(name).unwrap();
    let l = sim.state.ui_system.layout().unwrap();
    let r = l.screen_rect(l.index_of(e).unwrap());
    sim.state.input.set_mouse_position((r.min + r.max) * 0.5);
    sim.step_frames(1, DT);
    sim.state.input.press_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    sim.state.input.release_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
}

fn clock(sim: &Simulation) -> f64 {
    let rules = sim.state.world.find_by_name("Game Rules").unwrap();
    match sim.state.script_export(rules, "clock") {
        Some(Value::Float(f)) => f,
        other => panic!("clock: {other:?}"),
    }
}

#[test]
fn the_title_screen_waits_for_play_and_sets_the_volume() {
    let (dir, scene) = title_level();
    let mut sim = play_title_level(&dir, &scene);
    let find = |sim: &Simulation, name: &str| sim.state.world.find_by_name(name).unwrap();
    let title = find(&sim, "Title Screen");
    let hud = find(&sim, "HUD");
    // The menu is open, the game waits behind it and the HUD is hidden.
    assert!(flag(&sim, title, "open"));
    assert!(shown(&sim, "Play Button") && shown(&sim, "Title"));
    assert!(!shown(&sim, "Volume Slider"), "Options starts closed");
    assert_eq!(sim.state.time.time_scale, 0.0);
    assert!(!sim.state.world.is_active(hud));
    sim.step_frames(30, DT);
    assert_eq!(clock(&sim), 0.0, "the clock waits for Play");
    // Keyboard players start on Play and walk down to Options.
    sim.state.input.set_mouse_position(Vec2::new(5.0, 5.0));
    assert_eq!(focused(&sim).as_deref(), Some("Play Button"));
    tap(&mut sim, Key::Down);
    assert_eq!(focused(&sim).as_deref(), Some("Options Button"));
    tap(&mut sim, Key::Enter);
    assert!(shown(&sim, "Volume Slider") && !shown(&sim, "Play Button"));
    assert_eq!(focused(&sim).as_deref(), Some("Volume Slider"));
    // The slider sets the master volume, by its step.
    assert!((sim.state.audio.master_volume() - 1.0).abs() < 1e-6);
    tap(&mut sim, Key::Left);
    tap(&mut sim, Key::Left);
    assert!((sim.state.audio.master_volume() - 0.9).abs() < 1e-5);
    // Down to Back, Enter: back to the buttons, on Options.
    tap(&mut sim, Key::Down);
    assert_eq!(focused(&sim).as_deref(), Some("Back Button"));
    tap(&mut sim, Key::Enter);
    assert!(!shown(&sim, "Volume Slider") && shown(&sim, "Play Button"));
    assert_eq!(focused(&sim).as_deref(), Some("Options Button"));
    // Options and Back with the mouse.
    click_on(&mut sim, "Options Button");
    assert!(shown(&sim, "Back Button"));
    click_on(&mut sim, "Back Button");
    assert!(shown(&sim, "Quit Button"));
    // Play starts the game: the menu goes, the HUD comes, the clock runs.
    click_on(&mut sim, "Play Button");
    assert!(!flag(&sim, title, "open"));
    assert!(!shown(&sim, "Title") && !shown(&sim, "Play Button"));
    assert_eq!(sim.state.time.time_scale, 1.0);
    assert!(sim.state.world.is_active(hud));
    assert_eq!(sim.state.ui_system.focused(), None);
    sim.step_frames(60, DT);
    assert!(clock(&sim) > 0.9, "{}", clock(&sim));
    // R restarts the level straight into the game, keeping the volume.
    hold(&mut sim, Key::R, 1);
    sim.step_frames(3, DT);
    let title = find(&sim, "Title Screen");
    assert!(!flag(&sim, title, "open"));
    assert!(!shown(&sim, "Play Button"));
    assert_eq!(sim.state.time.time_scale, 1.0);
    assert!(sim.state.world.is_active(find(&sim, "HUD")));
    assert!((sim.state.audio.master_volume() - 0.9).abs() < 1e-5);
    assert_no_errors(&sim);
}

#[test]
fn the_title_screen_quits_and_can_show_on_every_restart() {
    let (dir, mut scene) = title_level();
    let mut sim = play_title_level(&dir, &scene);
    click_on(&mut sim, "Quit Button");
    assert!(sim.state.quit_requested);
    // With `show_on_restart`, a restart opens the menu again.
    let w = scene.to_world().unwrap();
    let title = w.find_by_name("Title Screen").unwrap();
    w.get_mut::<Script>(title)
        .unwrap()
        .fields
        .insert("show_on_restart".into(), FieldValue::Bool(true));
    scene = SceneFile::from_world(&w, "Level", SceneSettings::default());
    let mut sim = play_title_level(&dir, &scene);
    click_on(&mut sim, "Play Button");
    assert_eq!(sim.state.time.time_scale, 1.0);
    hold(&mut sim, Key::R, 1);
    sim.step_frames(3, DT);
    let title = sim.state.world.find_by_name("Title Screen").unwrap();
    assert!(flag(&sim, title, "open"));
    assert!(shown(&sim, "Play Button"));
    assert_eq!(sim.state.time.time_scale, 0.0);
    assert_no_errors(&sim);
}

/// A level built with Create → Gameplay in the editor (`build` places the
/// pieces), with the floor, a Spawn Point at the origin and a Player
/// Character with the Player controller, played from its project folder.
/// Returns the folder, the game and the player.
fn gameplay_level(
    build: impl FnOnce(&mut ember_editor::core::EditorCore),
) -> (tempfile::TempDir, Simulation, EntityId) {
    use ember_editor::core::{EditorCore, GameplayPreset};
    use ember_runtime::core::assets::FsAssetSource;
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.set_audio_enabled(false);
    core.write_script(
        "scripts/player.spk",
        script_templates::source("Player controller"),
        true,
    )
    .unwrap();
    core.create_gameplay(GameplayPreset::SpawnPoint, Vec3::ZERO, None)
        .unwrap();
    build(&mut core);
    let mut p = EntityId::INVALID;
    core.edit("level", |w, _| {
        floor(w);
        p = player(w, Vec3::new(0.0, 0.2, 0.0), &[]);
        Ok(())
    })
    .unwrap();
    let scene = SceneFile::from_world(&core.world, "Level", SceneSettings::default());
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    let mut sim = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.state.screen_size = Vec2::new(1280.0, 720.0);
    sim.start();
    (dir, sim, p)
}

fn ui_says(sim: &Simulation, needle: &str) -> bool {
    sim.state.ui.iter().any(
        |c| matches!(c, ember_runtime::hud::UiCommand::Text { text, .. } if text.contains(needle)),
    )
}

#[test]
fn a_disappearing_platform_flashes_drops_the_player_and_comes_back() {
    use ember_editor::core::GameplayPreset;
    let at = Vec3::new(8.0, 3.0, 0.0);
    let mut platform = EntityId::INVALID;
    let (_dir, mut sim, p) = gameplay_level(|core| {
        platform = core
            .create_gameplay(GameplayPreset::DisappearingPlatform, at, None)
            .unwrap();
    });
    let top = pos(&sim, platform).y + 0.25;
    let color = |sim: &Simulation| {
        sim.state
            .world
            .get::<ember_runtime::core::MeshRenderer>(platform)
            .unwrap()
            .material
            .base_color
    };
    let base = color(&sim);
    sim.step_frames(30, DT);
    // The player lands on it.
    teleport(&mut sim, p, Vec3::new(at.x, top + 1.2, at.z));
    sim.step_frames(20, DT);
    assert!(
        (pos(&sim, p).y - (top + 1.0)).abs() < 0.15,
        "standing on it: {}",
        pos(&sim, p)
    );
    // It warns by flashing before it goes.
    let mut flashed = false;
    for _ in 0..40 {
        sim.step_frames(1, DT);
        flashed |= color(&sim) != base;
    }
    assert!(flashed, "it flashes as a warning");
    assert!(!flag(&sim, platform, "gone"), "still there while warning");
    // Gone: the player falls through and it is a faint ghost.
    assert!(step_until(&mut sim, 60, |s| flag(s, platform, "gone")));
    sim.step_frames(30, DT);
    assert!(pos(&sim, p).y < top, "fell through: {}", pos(&sim, p));
    let c = color(&sim);
    assert!(c.w < 0.5, "see-through while gone: {c}");
    // Back after `gone_time`.
    assert!(step_until(&mut sim, 240, |s| !flag(s, platform, "gone")));
    assert_eq!(color(&sim), base, "solid colour again");
    let solid = !sim.state.world.get::<Collider>(platform).unwrap().is_sensor;
    assert!(solid, "solid again");
    assert_no_errors(&sim);
}

#[test]
fn a_spinner_sends_the_player_back_and_says_so() {
    use ember_editor::core::GameplayPreset;
    let at = Vec3::new(6.0, 0.0, 0.0);
    let mut spinner = EntityId::INVALID;
    let (_dir, mut sim, p) = gameplay_level(|core| {
        spinner = core
            .create_gameplay(GameplayPreset::Spinner, at, None)
            .unwrap();
    });
    let spawn = sim.state.world.find_by_name("Spawn Point").unwrap();
    sim.step_frames(10, DT);
    let r0 = sim
        .state
        .world
        .global_transform(spinner)
        .to_transform()
        .rotation;
    sim.step_frames(30, DT);
    let r1 = sim
        .state
        .world
        .global_transform(spinner)
        .to_transform()
        .rotation;
    let turned = r0.angle_between(r1).to_degrees();
    assert!((turned - 45.0).abs() < 5.0, "90 degrees a second: {turned}");
    // The player stands in the bar's sweep, 3 m from the hub.
    teleport(&mut sim, p, at + Vec3::new(0.0, 1.0, 3.0));
    let hit = step_until(&mut sim, 300, |s| int(s, spawn, "respawns") >= 1);
    assert!(hit, "the bar sent the player back: {}", pos(&sim, p));
    sim.step_frames(2, DT);
    assert!(
        ui_says(&sim, "Touched Spinner"),
        "the respawn says what hit"
    );
    assert!(logged(&sim, "Touched Spinner. Back to the spawn point"));
    assert!(
        pos(&sim, p).with_y(0.0).length() < 0.5,
        "back on the spawn point: {}",
        pos(&sim, p)
    );
    assert_no_errors(&sim);
}

#[test]
fn a_spinning_platform_carries_the_player_round() {
    use ember_editor::core::GameplayPreset;
    let at = Vec3::new(10.0, 0.0, 0.0);
    let mut disc = EntityId::INVALID;
    let (_dir, mut sim, p) = gameplay_level(|core| {
        disc = core
            .create_gameplay(GameplayPreset::SpinningPlatform, at, None)
            .unwrap();
    });
    let spawn = sim.state.world.find_by_name("Spawn Point").unwrap();
    sim.step_frames(10, DT);
    // On the disc, 1.5 m from its centre.
    let start = at + Vec3::new(1.5, 0.0, 0.0);
    teleport(&mut sim, p, start + Vec3::Y * 1.5);
    sim.step_frames(30, DT);
    let before = pos(&sim, p) - at;
    // Three seconds at 30 degrees a second: a quarter turn.
    sim.step_frames(180, DT);
    let after = pos(&sim, p) - at;
    let turned = before
        .with_y(0.0)
        .angle_between(after.with_y(0.0))
        .to_degrees();
    assert!(
        (turned - 90.0).abs() < 15.0,
        "rode round with it: {turned} degrees ({before} -> {after})"
    );
    assert!(
        (after.with_y(0.0).length() - 1.5).abs() < 0.3,
        "stayed where it stood on the disc: {after}"
    );
    assert_eq!(int(&sim, spawn, "respawns"), 0, "a platform does not kill");
    assert_no_errors(&sim);
}

#[test]
fn the_moving_platform_piece_is_easy_to_ride() {
    use ember_editor::core::GameplayPreset;
    let at = Vec3::new(0.0, 0.0, -6.0);
    let mut lift = EntityId::INVALID;
    let (_dir, mut sim, p) = gameplay_level(|core| {
        lift = core
            .create_gameplay(GameplayPreset::MovingPlatform, at, None)
            .unwrap();
    });
    assert_eq!(float(&sim, lift, "speed"), 1.2, "gentle by default");
    assert_eq!(float(&sim, lift, "pause"), 1.5, "time to get on");
    sim.step_frames(5, DT);
    let on = pos(&sim, lift) + Vec3::Y * 1.5;
    teleport(&mut sim, p, on);
    sim.step_frames(20, DT);
    // A whole trip there and back (4 m each way, 1.5 s pauses): the rider
    // stays on it, moving with it without jerks.
    let mut worst = 0.0f32;
    let mut last = pos(&sim, p) - pos(&sim, lift);
    for _ in 0..600 {
        sim.step_frames(1, DT);
        let rel = pos(&sim, p) - pos(&sim, lift);
        worst = worst.max(rel.distance(last));
        last = rel;
    }
    assert!(
        last.with_y(0.0).length() < 0.5 && (last.y - 1.25).abs() < 0.1,
        "still on the platform: {last}"
    );
    assert!(worst < 0.05, "carried smoothly (largest slip {worst} m)");
    assert_no_errors(&sim);
}

#[test]
fn a_timed_attack_winds_up_strikes_and_cools_down() {
    let mut p = EntityId::INVALID;
    let mut trap = EntityId::INVALID;
    let mut sim = play(|w| {
        floor(w);
        p = player(w, Vec3::ZERO, &[]);
        trap = w.spawn_named("Crusher");
        w.insert(trap, Transform::from_translation(Vec3::new(0.0, 0.5, -1.5)))
            .unwrap();
        w.insert(trap, MeshRenderer::default()).unwrap();
        w.insert(
            trap,
            script(
                "scripts/attack.spk",
                &[
                    ("wind_up", FieldValue::Float(0.5)),
                    ("cooldown", FieldValue::Float(1.0)),
                ],
            ),
        )
        .unwrap();
    });
    let health = float(&sim, p, "health");
    sim.step_frames(6, DT);
    assert!(flag(&sim, trap, "attacking"), "the player is in reach");
    assert_eq!(
        int(&sim, trap, "strikes"),
        0,
        "still winding up: a warning first"
    );
    let glow = sim
        .state
        .world
        .get::<MeshRenderer>(trap)
        .unwrap()
        .material
        .emissive;
    assert!(glow.x > 1.0, "the warning glows: {glow:?}");
    sim.step_frames(30, DT);
    assert_eq!(int(&sim, trap, "strikes"), 1);
    assert_eq!(int(&sim, trap, "hits"), 1);
    assert!(float(&sim, p, "health") < health, "the strike hurt");

    // The cooldown: no new attack for a second, even in reach.
    teleport(&mut sim, p, Vec3::new(0.0, 1.0, 0.0));
    sim.step_frames(50, DT);
    assert_eq!(int(&sim, trap, "strikes"), 1, "resting");
    // Out of reach it stays quiet once the cooldown is over.
    teleport(&mut sim, p, Vec3::new(10.0, 1.0, 10.0));
    sim.step_frames(60, DT);
    assert!(!flag(&sim, trap, "attacking"));
    assert_eq!(int(&sim, trap, "strikes"), 1);

    // Back in reach, then away during the wind-up: the strike misses.
    teleport(&mut sim, p, Vec3::new(0.0, 1.0, 0.0));
    sim.step_frames(10, DT);
    assert!(flag(&sim, trap, "attacking"));
    teleport(&mut sim, p, Vec3::new(10.0, 1.0, 10.0));
    sim.step_frames(40, DT);
    assert_eq!(int(&sim, trap, "strikes"), 2);
    assert_eq!(int(&sim, trap, "hits"), 1, "dodged");
    assert_no_errors(&sim);
}
