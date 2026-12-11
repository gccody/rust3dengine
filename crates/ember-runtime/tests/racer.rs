//! Plays the Apex Drift racing game (`projects/racer`) headless.
//!
//! The tests drive the player car with simulated keyboard input, step the
//! simulation frame by frame and assert real outcomes of the vehicle physics
//! and race logic implemented in Spark (`scripts/car.spk`, `race.spk`).
//!
//! Performance: `cargo test --release -p ember-runtime --test racer -- --ignored --nocapture`
//! prints the average simulation cost per frame with all four cars racing.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::input::Key;
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::{EntityId, FieldValue, Script, Transform};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;
const RIVALS: [&str; 3] = ["Rival Blue", "Rival Green", "Rival Gold"];

fn project_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/racer")
}

/// Loads the racer project; `race_fields` override exports of the Race
/// script before the game starts (e.g. `laps`, `autopilot`, `rivals`).
fn start_with(race_fields: &[(&str, FieldValue)]) -> Simulation {
    let dir = project_dir();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let diags = runtime.check_all(assets.as_ref());
    assert!(
        diags.is_empty(),
        "{}",
        diags
            .iter()
            .map(|d| d.rendered.clone())
            .collect::<Vec<_>>()
            .join("\n")
    );
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    let race = sim.state.world.find_by_name("Race").unwrap();
    {
        let mut script = sim.state.world.get_mut::<Script>(race).unwrap();
        for (name, value) in race_fields {
            script.fields.insert((*name).to_string(), value.clone());
        }
    }
    sim.start();
    sim
}

/// The full game: the player and three AI rivals.
fn start() -> Simulation {
    start_with(&[])
}

/// The player car alone on the track (no rivals in the way).
fn solo() -> Simulation {
    start_with(&[("rivals", FieldValue::Int(0))])
}

fn id(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity named {name}"))
}

fn field(sim: &Simulation, entity: &str, name: &str) -> Value {
    sim.state
        .script_export(id(sim, entity), name)
        .unwrap_or_else(|| panic!("{entity} has no field {name}"))
}

fn f(sim: &Simulation, entity: &str, name: &str) -> f64 {
    field(sim, entity, name).as_float().unwrap()
}

fn i(sim: &Simulation, entity: &str, name: &str) -> i64 {
    field(sim, entity, name).as_int().unwrap()
}

fn b(sim: &Simulation, entity: &str, name: &str) -> bool {
    field(sim, entity, name).as_bool().unwrap()
}

fn transform(sim: &Simulation, entity: &str) -> Transform {
    *sim.state.world.get::<Transform>(id(sim, entity)).unwrap()
}

fn velocity(sim: &Simulation, entity: &str) -> Vec3 {
    sim.state.physics.linear_velocity(id(sim, entity)).unwrap()
}

fn up(t: &Transform) -> Vec3 {
    t.rotation * Vec3::Y
}

fn heading(t: &Transform) -> Vec3 {
    t.rotation * Vec3::NEG_Z
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

fn assert_no_errors(sim: &Simulation) {
    let e = errors(sim);
    assert!(e.is_empty(), "script errors: {e:#?}");
}

fn seconds(sim: &mut Simulation, s: f64) {
    sim.step_frames((s / DT).round() as u32, DT);
}

/// Steps until the countdown is over and the cars may drive.
fn skip_countdown(sim: &mut Simulation) {
    let mut guard = 0;
    while i(sim, "Race", "phase") == 0 {
        sim.step_frames(1, DT);
        guard += 1;
        assert!(guard < 600, "countdown never ended");
    }
}

/// Holds `keys` for `s` seconds, then releases them.
fn hold(sim: &mut Simulation, keys: &[Key], s: f64) {
    for k in keys {
        sim.state.input.press_key(*k);
    }
    seconds(sim, s);
    for k in keys {
        sim.state.input.release_key(*k);
    }
}

/// Moves a car (teleport) and sets its velocity.
fn teleport(sim: &mut Simulation, name: &str, pos: Vec3, rot: Quat, vel: Vec3) {
    let car = id(sim, name);
    let mut t = transform(sim, name);
    t.translation = pos;
    t.rotation = rot;
    sim.state.world.insert(car, t).unwrap();
    sim.state
        .physics
        .set_velocity(&mut sim.state.world, car, Some(vel), Some(Vec3::ZERO));
}

/// Checkpoint sensors in race order (index 0 is the finish line), as
/// (centre, track rotation).
fn checkpoints(sim: &Simulation) -> Vec<(Vec3, Quat)> {
    sim.state
        .world
        .find_by_tag("checkpoint")
        .into_iter()
        .map(|c| {
            let g = sim.state.world.global_transform(c).to_transform();
            (g.translation, g.rotation)
        })
        .collect()
}

/// Puts the player on the road at checkpoint `k`, driving through it.
fn drive_through_checkpoint(sim: &mut Simulation, k: usize) {
    let (pos, rot) = checkpoints(sim)[k];
    let road = pos - rot * Vec3::Y * 2.5;
    let fwd = rot * Vec3::NEG_Z;
    teleport(
        sim,
        "Player",
        road - fwd * 3.0 + rot * Vec3::Y * 0.9,
        rot,
        fwd * 12.0,
    );
    seconds(sim, 0.5);
}

/// Puts the player on the start straight 95 m past the line, on the
/// outside lane, at 26 m/s toward the banked right-hand Turn 1.
fn line_up_for_turn_one(sim: &mut Simulation) {
    let (pos, rot) = checkpoints(sim)[0];
    let fwd = rot * Vec3::NEG_Z;
    let road = pos - rot * Vec3::Y * 2.5;
    let left = rot * Vec3::NEG_X;
    teleport(
        sim,
        "Player",
        road + fwd * 95.0 + left * 2.5 + Vec3::Y * 0.9,
        rot,
        fwd * 26.0,
    );
}

/// Height of the chassis bottom above whatever is below it.
fn ground_clearance(sim: &Simulation, name: &str) -> f32 {
    let t = transform(sim, name);
    let hit = sim
        .state
        .physics
        .raycast(t.translation, Vec3::NEG_Y, 5.0, Some(id(sim, name)))
        .expect("ground below the car");
    hit.distance - 0.32
}

// ---------------------------------------------------------------- tests

#[test]
fn track_is_built_and_cars_rest_on_their_suspension() {
    let mut sim = start();
    assert_no_errors(&sim);
    assert_eq!(i(&sim, "Race", "checkpoint_count"), 8);
    let length = f(&sim, "Race", "track_length");
    assert!((1000.0..1300.0).contains(&length), "track length {length}");
    assert!(i(&sim, "Race", "built_entities") > 1000);
    assert_eq!(sim.state.world.find_by_tag("boost_pad").len(), 3);
    assert!(sim.state.world.find_by_tag("barrier").len() > 400);

    // The reusable car prefab instantiates with its wheels.
    let text = std::fs::read_to_string(project_dir().join("prefabs/car.prefab.ron")).unwrap();
    let prefab = ember_runtime::core::scene::Prefab::from_ron(&text).unwrap();
    let mut w = ember_runtime::core::World::new();
    let car = prefab.instantiate(&mut w, None, None).unwrap();
    let names: Vec<String> = w.children(car).into_iter().map(|c| w.name(c)).collect();
    for wheel in ["WheelFL", "WheelFR", "WheelRL", "WheelRR", "Body"] {
        assert!(names.iter().any(|n| n == wheel), "prefab has {wheel}");
    }

    // During the countdown the cars settle on the grid and stay there.
    seconds(&mut sim, 1.0);
    let before: Vec<Vec3> = ["Player"]
        .iter()
        .chain(RIVALS.iter())
        .map(|n| transform(&sim, n).translation)
        .collect();
    seconds(&mut sim, 1.5);
    assert_eq!(i(&sim, "Race", "phase"), 0, "still counting down");
    for (k, name) in ["Player"].iter().chain(RIVALS.iter()).enumerate() {
        let t = transform(&sim, name);
        assert_eq!(
            i(&sim, name, "grounded"),
            4,
            "{name}: all wheels on the road"
        );
        assert!(up(&t).y > 0.98, "{name} is level: {:?}", up(&t));
        assert!(velocity(&sim, name).length() < 0.3, "{name} at rest");
        assert!(
            t.translation.distance(before[k]) < 0.1,
            "{name} does not creep"
        );
        let clearance = ground_clearance(&sim, name);
        assert!(
            (0.2..0.8).contains(&clearance),
            "{name} rides on its springs, clearance {clearance}"
        );
    }
    assert_no_errors(&sim);
}

#[test]
fn car_accelerates_brakes_and_reverses() {
    let mut sim = solo();
    skip_countdown(&mut sim);
    let start = transform(&sim, "Player");
    hold(&mut sim, &[Key::W], 3.0);
    let fast = f(&sim, "Player", "speed");
    let t = transform(&sim, "Player");
    let travelled = (t.translation - start.translation).dot(heading(&start));
    assert!(fast > 25.0, "3 s of throttle reaches {fast} m/s");
    assert!(travelled > 35.0, "moved {travelled} m forward");
    assert!(up(&t).y > 0.97, "stays flat under acceleration");

    // Braking from ~30 m/s stops well inside 2 seconds.
    sim.state.input.press_key(Key::S);
    seconds(&mut sim, 0.5);
    let braking = f(&sim, "Player", "speed");
    assert!(braking < fast - 8.0, "brakes bite: {fast} -> {braking}");
    seconds(&mut sim, 1.5);
    // ...and holding brake at a standstill reverses.
    seconds(&mut sim, 1.0);
    sim.state.input.release_key(Key::S);
    let reverse = f(&sim, "Player", "speed");
    assert!(reverse < -1.0, "reversing at {reverse} m/s");
    assert!(reverse > -12.0, "reverse is limited: {reverse}");
    assert_no_errors(&sim);
}

#[test]
fn steering_turns_the_car_both_ways_and_narrows_with_speed() {
    let turned = |key: Key| {
        let mut sim = solo();
        skip_countdown(&mut sim);
        hold(&mut sim, &[Key::W], 1.5);
        let before = heading(&transform(&sim, "Player"));
        hold(&mut sim, &[Key::W, key], 0.6);
        let after = heading(&transform(&sim, "Player"));
        assert_no_errors(&sim);
        // positive = clockwise seen from above (to the right)
        -before.cross(after).y
    };
    let right = turned(Key::D);
    let left = turned(Key::A);
    assert!(right > 0.1, "D turns right ({right})");
    assert!(left < -0.1, "A turns left ({left})");

    // Speed-sensitive steering: the same input yaws the car less per metre
    // at high speed than at low speed.
    let yaw_per_metre = |throttle_time: f64| {
        let mut sim = solo();
        skip_countdown(&mut sim);
        hold(&mut sim, &[Key::W], throttle_time);
        let t0 = transform(&sim, "Player");
        sim.state.input.press_key(Key::D);
        seconds(&mut sim, 0.4);
        let t1 = transform(&sim, "Player");
        let yaw = heading(&t0).angle_between(heading(&t1));
        yaw / t0.translation.distance(t1.translation).max(0.1)
    };
    let slow = yaw_per_metre(0.8);
    let fast = yaw_per_metre(3.5);
    assert!(
        fast < slow * 0.6,
        "steering narrows with speed: {slow} rad/m slow vs {fast} rad/m fast"
    );
}

#[test]
fn handbrake_drift_charges_and_fires_a_mini_turbo() {
    let mut sim = solo();
    skip_countdown(&mut sim);
    line_up_for_turn_one(&mut sim);
    hold(&mut sim, &[Key::W], 1.3);
    let entry = f(&sim, "Player", "speed");
    assert!(entry > 25.0, "entry speed {entry}");
    // Initiate the drift into the right-hander: steer + handbrake (Space)
    // on the throttle, then hold the slide with neutral steering.
    sim.state.input.press_key(Key::W);
    sim.state.input.press_key(Key::D);
    sim.state.input.press_key(Key::Space);
    seconds(&mut sim, 0.3);
    assert!(b(&sim, "Player", "drifting"), "drift started");
    sim.state.input.release_key(Key::D);
    let mut slip_max: f64 = 0.0;
    for _ in 0..14 {
        seconds(&mut sim, 0.1);
        slip_max = slip_max.max(f(&sim, "Player", "slip"));
    }
    assert!(b(&sim, "Player", "drifting"), "still drifting");
    assert!(
        i(&sim, "Player", "drift_level") >= 1,
        "charge {} reached level 1",
        f(&sim, "Player", "drift_charge")
    );
    assert!(slip_max > 2.0, "the car slides sideways ({slip_max} m/s)");
    assert_eq!(
        i(&sim, "Player", "impacts"),
        0,
        "the drift follows the bend"
    );
    let held = f(&sim, "Player", "speed");
    assert!(
        held > entry * 0.85,
        "drifting keeps speed: {entry} -> {held}"
    );
    assert_eq!(i(&sim, "Player", "boosts"), 0);
    // Release the handbrake: mini-turbo.
    sim.state.input.release_key(Key::Space);
    seconds(&mut sim, 0.05);
    assert!(!b(&sim, "Player", "drifting"));
    assert_eq!(i(&sim, "Player", "boosts"), 1);
    assert!(f(&sim, "Player", "boost_time") > 0.5);
    let v0 = f(&sim, "Player", "speed");
    seconds(&mut sim, 0.5);
    let v1 = f(&sim, "Player", "speed");
    assert!(v1 > v0 + 2.0, "boost accelerates: {v0} -> {v1}");
    sim.state.input.release_key(Key::W);
    assert_no_errors(&sim);
}

#[test]
fn boost_pad_gives_a_boost() {
    let mut sim = solo();
    skip_countdown(&mut sim);
    let pad = sim.state.world.find_by_tag("boost_pad")[0];
    let g = sim.state.world.global_transform(pad).to_transform();
    let fwd = g.rotation * Vec3::NEG_Z;
    let road = g.translation - g.rotation * Vec3::Y * 1.0;
    teleport(
        &mut sim,
        "Player",
        road - fwd * 12.0 + Vec3::Y * 0.9,
        g.rotation,
        fwd * 15.0,
    );
    assert_eq!(i(&sim, "Player", "boosts"), 0);
    hold(&mut sim, &[Key::W], 1.2);
    assert_eq!(i(&sim, "Player", "boosts"), 1, "drove over the pad");
    assert!(f(&sim, "Player", "boost_time") > 0.0);
    assert!(f(&sim, "Player", "speed") > 22.0);
    assert_no_errors(&sim);
}

#[test]
fn checkpoints_count_laps_in_order() {
    let mut sim = solo();
    skip_countdown(&mut sim);
    assert_eq!(i(&sim, "Player", "lap"), 0);
    drive_through_checkpoint(&mut sim, 0);
    assert_eq!(
        i(&sim, "Player", "lap"),
        1,
        "crossing the line starts lap 1"
    );
    assert_eq!(i(&sim, "Player", "next_cp"), 1);
    for k in 1..8 {
        drive_through_checkpoint(&mut sim, k);
        assert_eq!(i(&sim, "Player", "next_cp"), ((k + 1) % 8) as i64);
    }
    assert_eq!(i(&sim, "Player", "lap"), 1, "lap only counts at the line");
    drive_through_checkpoint(&mut sim, 0);
    assert_eq!(i(&sim, "Player", "lap"), 2);
    assert!(f(&sim, "Player", "last_lap") > 0.0, "lap time recorded");
    assert_eq!(f(&sim, "Player", "best_lap"), f(&sim, "Player", "last_lap"));
    assert_no_errors(&sim);
}

#[test]
fn cutting_the_track_is_rejected() {
    let mut sim = solo();
    skip_countdown(&mut sim);
    drive_through_checkpoint(&mut sim, 0);
    assert_eq!(i(&sim, "Player", "lap"), 1);
    // Skip checkpoints 1 and 2.
    drive_through_checkpoint(&mut sim, 3);
    assert_eq!(
        i(&sim, "Player", "next_cp"),
        1,
        "out-of-order checkpoint ignored"
    );
    assert!(
        f(&sim, "Player", "missed_cp_time") > 0.0,
        "player is told about the missed checkpoint"
    );
    for k in 4..8 {
        drive_through_checkpoint(&mut sim, k);
    }
    drive_through_checkpoint(&mut sim, 0);
    assert_eq!(i(&sim, "Player", "lap"), 1, "a cut lap does not count");
    assert_eq!(f(&sim, "Player", "last_lap"), 0.0);
    // Going back for the missed checkpoints makes the lap valid again.
    for k in 1..8 {
        drive_through_checkpoint(&mut sim, k);
    }
    drive_through_checkpoint(&mut sim, 0);
    assert_eq!(i(&sim, "Player", "lap"), 2);
    assert_no_errors(&sim);
}

#[test]
fn wrong_way_is_detected() {
    let mut sim = solo();
    skip_countdown(&mut sim);
    hold(&mut sim, &[Key::W], 1.5);
    assert!(!b(&sim, "Race", "wrong_way"));
    let t = transform(&sim, "Player");
    let back = t.rotation * Quat::from_rotation_y(std::f32::consts::PI);
    teleport(
        &mut sim,
        "Player",
        t.translation + Vec3::Y * 0.2,
        back,
        Vec3::ZERO,
    );
    hold(&mut sim, &[Key::W], 2.0);
    assert!(b(&sim, "Race", "wrong_way"), "driving backwards is flagged");
    assert_no_errors(&sim);
}

#[test]
fn upside_down_car_is_recovered_on_the_track() {
    let mut sim = solo();
    skip_countdown(&mut sim);
    hold(&mut sim, &[Key::W], 1.0);
    let t = transform(&sim, "Player");
    let flipped = t.rotation * Quat::from_rotation_z(std::f32::consts::PI);
    teleport(
        &mut sim,
        "Player",
        t.translation + Vec3::Y * 1.5,
        flipped,
        Vec3::ZERO,
    );
    seconds(&mut sim, 1.0);
    assert!(up(&transform(&sim, "Player")).y < 0.3, "lying on its roof");
    seconds(&mut sim, 2.5);
    let t = transform(&sim, "Player");
    assert!(
        i(&sim, "Race", "resets") >= 1,
        "the race director reset the car"
    );
    assert!(up(&t).y > 0.9, "upright again: {:?}", up(&t));
    assert_eq!(i(&sim, "Player", "grounded"), 4);
    // R resets on demand as well.
    let resets = i(&sim, "Race", "resets");
    hold(&mut sim, &[Key::R], 0.1);
    assert_eq!(i(&sim, "Race", "resets"), resets + 1);
    assert_no_errors(&sim);
}

#[test]
fn crest_jump_flies_and_lands() {
    let mut sim = solo();
    skip_countdown(&mut sim);
    // Line up on the climb toward the crest at racing speed.
    let (cp, rot) = checkpoints(&sim)[2];
    let fwd = rot * Vec3::NEG_Z;
    let road = cp - rot * Vec3::Y * 2.5;
    teleport(
        &mut sim,
        "Player",
        road + rot * Vec3::Y * 0.9,
        rot,
        fwd * 40.0,
    );
    sim.state.input.press_key(Key::W);
    let mut max_air: f64 = 0.0;
    for _ in 0..240 {
        sim.step_frames(1, DT);
        max_air = max_air.max(f(&sim, "Player", "air_time"));
    }
    sim.state.input.release_key(Key::W);
    assert!(max_air > 0.3, "the crest launches the car ({max_air} s)");
    assert!(i(&sim, "Player", "landings") >= 1, "landing registered");
    let t = transform(&sim, "Player");
    assert!(up(&t).y > 0.9, "landed on its wheels");
    assert_eq!(i(&sim, "Race", "resets"), 0, "no recovery needed");
    assert_no_errors(&sim);
}

#[test]
fn ai_rivals_complete_a_lap() {
    let mut sim = start();
    skip_countdown(&mut sim);
    let mut lap_done = [None; 3];
    while f(&sim, "Race", "race_time") < 75.0 && lap_done.iter().any(Option::is_none) {
        seconds(&mut sim, 0.5);
        for (k, name) in RIVALS.iter().enumerate() {
            if lap_done[k].is_none() && i(&sim, name, "lap") >= 2 {
                lap_done[k] = Some(f(&sim, name, "last_lap"));
            }
        }
    }
    for (k, name) in RIVALS.iter().enumerate() {
        let lap = lap_done[k].unwrap_or_else(|| panic!("{name} did not finish a lap in 75 s"));
        assert!((25.0..60.0).contains(&lap), "{name} lap time {lap}");
    }
    assert!(
        i(&sim, "Race", "resets") <= 3,
        "AI needed {} recoveries",
        i(&sim, "Race", "resets")
    );
    assert_no_errors(&sim);
}

#[test]
fn race_finishes_ranks_and_restarts() {
    let mut sim = start_with(&[
        ("laps", FieldValue::Int(1)),
        ("autopilot", FieldValue::Bool(true)),
    ]);
    skip_countdown(&mut sim);
    let mut guard = 0;
    while i(&sim, "Race", "phase") != 2 {
        seconds(&mut sim, 0.5);
        guard += 1;
        assert!(guard < 240, "race did not end within 2 minutes");
    }
    // Everyone finished; positions follow the finish times.
    let mut finishers: Vec<(f64, &str)> = ["Player"]
        .iter()
        .chain(RIVALS.iter())
        .map(|n| {
            assert!(b(&sim, n, "finished"), "{n} finished");
            (f(&sim, n, "finish_time"), *n)
        })
        .collect();
    finishers.sort_by(|a, b| a.0.total_cmp(&b.0));
    let player_rank = finishers.iter().position(|(_, n)| *n == "Player").unwrap() + 1;
    assert_eq!(i(&sim, "Race", "player_position"), player_rank as i64);
    assert_eq!(i(&sim, "Race", "finished_count"), 4);
    let winner = finishers[0].1;
    let winner_driver = field(&sim, winner, "driver");
    assert_eq!(
        field(&sim, "Race", "leader"),
        winner_driver,
        "leader is the winner"
    );
    assert!(
        finishers[0].0 > 20.0 && finishers[3].0 < 90.0,
        "{finishers:?}"
    );
    assert_no_errors(&sim);

    // Enter on the results screen restarts the race.
    seconds(&mut sim, 1.0);
    hold(&mut sim, &[Key::Enter], 0.1);
    sim.step_frames(2, DT);
    assert_eq!(i(&sim, "Race", "phase"), 0, "back to the countdown");
    assert_eq!(f(&sim, "Race", "race_time"), 0.0);
    assert_eq!(i(&sim, "Player", "lap"), 0);
    assert_no_errors(&sim);
}

#[test]
fn exported_bundle_runs_the_race() {
    use ember_runtime::core::pak::PakAssetSource;
    use ember_runtime::export::{ExportOptions, ExportTarget, export_game};
    use ember_runtime::export_targets::sample_header;
    let tmp = tempfile::tempdir().unwrap();
    // The bundle is what is tested; a minimal Linux executable header
    // stands in for the player.
    let player = tmp.path().join("ember-player");
    std::fs::write(&player, sample_header(ExportTarget::Linux.binary_format())).unwrap();
    let report = export_game(
        &ExportOptions {
            project_dir: project_dir(),
            out_dir: tmp.path().join("out"),
            player_binary: player,
            target: ExportTarget::Linux,
            native_scripts: false,
        },
        |source| {
            ScriptRuntime::new(1_000_000)
                .unwrap()
                .check_all(source)
                .into_iter()
                .map(|d| d.rendered)
                .collect()
        },
    )
    .unwrap();
    let pak: Arc<dyn AssetSource> = Arc::new(PakAssetSource::open(&report.bundle).unwrap());
    for asset in [
        "scripts/car.spk",
        "scripts/race.spk",
        "scripts/chase_cam.spk",
        "assets/audio/engine_loop.wav",
        "assets/hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr",
    ] {
        assert!(pak.exists(asset), "{asset} is in the bundle");
    }
    let manifest = ProjectManifest::load(&project_dir()).unwrap();
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        pak,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.start();
    skip_countdown(&mut sim);
    seconds(&mut sim, 3.0);
    assert!(
        f(&sim, "Rival Blue", "speed") > 20.0,
        "rivals race from the bundle"
    );
    assert_no_errors(&sim);
}

/// Average simulation cost per frame with all four cars racing (release:
/// `cargo test --release -p ember-runtime --test racer -- --ignored --nocapture`).
#[test]
#[ignore = "performance measurement; run explicitly in release mode"]
fn perf_four_cars_racing() {
    let mut sim = start_with(&[("autopilot", FieldValue::Bool(true))]);
    skip_countdown(&mut sim);
    seconds(&mut sim, 2.0); // warm up (scripts compiled, caches filled)
    let frames = 3600;
    let mut worst = std::time::Duration::ZERO;
    let t0 = std::time::Instant::now();
    for _ in 0..frames {
        let f0 = std::time::Instant::now();
        sim.step_frames(1, DT);
        worst = worst.max(f0.elapsed());
    }
    let total = t0.elapsed();
    let avg_ms = total.as_secs_f64() * 1000.0 / f64::from(frames);

    // Where a frame goes: time the engine stages on the same world.
    let reps = 600;
    let time = |f: &mut dyn FnMut()| {
        let t = std::time::Instant::now();
        for _ in 0..reps {
            f();
        }
        t.elapsed().as_secs_f64() * 1000.0 / f64::from(reps)
    };
    let transforms = time(&mut || sim.state.world.update_global_transforms());
    let state = &mut sim.state;
    let sync = time(&mut || state.physics.sync_from_world(&state.world));
    let write_back = time(&mut || state.physics.write_back(&mut state.world));
    #[allow(clippy::print_stdout)]
    {
        println!(
            "racer perf: {frames} frames (60 s of racing, 4 cars, {} entities, {} colliders): \
             avg {avg_ms:.3} ms/frame, worst {:.3} ms",
            sim.state.world.len(),
            sim.state.physics.collider_count(),
            worst.as_secs_f64() * 1000.0
        );
        println!(
            "  per call: update_global_transforms {transforms:.3} ms, \
             physics sync_from_world {sync:.3} ms, physics write_back {write_back:.3} ms"
        );
    }
    assert_no_errors(&sim);
}
