//! Plays the starter level (`projects/starter`, the editor's default
//! "Starter game" template) headless: walking and jumping, collecting every
//! coin to win, falling off to lose, restarting with R — and no errors or
//! test output along the way.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{EulerRot, Vec3};
use ember_runtime::core::input::Key;
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::ui::{UiRect, UiText};
use ember_runtime::core::{EntityId, Transform};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn start() -> Simulation {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/starter");
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let diags = runtime.check_all(assets.as_ref());
    assert!(diags.is_empty(), "{diags:?}");
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.start();
    sim.step_frames(30, DT);
    sim
}

fn id(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity `{name}`"))
}

fn pos(sim: &Simulation, name: &str) -> Vec3 {
    sim.state
        .world
        .global_transform(id(sim, name))
        .translation()
}

fn text(sim: &Simulation, name: &str) -> (String, bool) {
    let e = id(sim, name);
    let t = sim.state.world.get::<UiText>(e).unwrap().text.clone();
    let visible = sim.state.world.get::<UiRect>(e).unwrap().visible;
    (t, visible)
}

fn flag(sim: &Simulation, name: &str) -> bool {
    let hud = id(sim, "HUD");
    sim.state.script_export(hud, name) == Some(Value::Bool(true))
}

fn coins(sim: &Simulation) -> Vec<EntityId> {
    let mut v = sim.state.world.find_by_tag("coin");
    v.sort_unstable();
    v
}

fn place_player(sim: &mut Simulation, at: Vec3) {
    let p = id(sim, "Player");
    sim.state
        .world
        .insert(p, Transform::from_translation(at))
        .unwrap();
    sim.state
        .physics
        .set_velocity(&mut sim.state.world, p, Some(Vec3::ZERO), None);
}

fn assert_clean(sim: &Simulation) {
    let log: Vec<String> = sim
        .state
        .log
        .entries()
        .map(|e| format!("{:?} [{}] {}", e.level, e.source, e.message))
        .collect();
    assert!(
        !sim.state
            .log
            .entries()
            .any(|e| matches!(e.level, LogLevel::Error | LogLevel::Warn)),
        "{log:#?}"
    );
}

fn tap(sim: &mut Simulation, key: Key) {
    sim.state.input.press_key(key);
    sim.step_frames(1, DT);
    sim.state.input.release_key(key);
    sim.step_frames(1, DT);
}

#[test]
fn starts_with_a_hud_and_eight_coins() {
    let sim = start();
    assert_eq!(coins(&sim).len(), 8);
    assert_eq!(text(&sim, "Coins Text").0, "Coins  0 / 8");
    assert!(!text(&sim, "Message Text").1, "no message yet");
    let y = pos(&sim, "Player").y;
    assert!(
        (0.9..1.1).contains(&y),
        "the player stands on the island, y = {y}"
    );
    assert!(!sim.state.ui.is_empty(), "the HUD is drawn");
    assert_clean(&sim);
}

/// Coins turn at `spin_degrees` per second (degrees, like the Collectible
/// script template).
#[test]
fn coins_spin_in_degrees_per_second() {
    let mut sim = start();
    let coin = coins(&sim)[0];
    assert_eq!(
        sim.state.script_export(coin, "spin_degrees"),
        Some(Value::Float(140.0))
    );
    let yaw = |sim: &Simulation| {
        let r = sim.state.world.get::<Transform>(coin).unwrap().rotation;
        r.to_euler(EulerRot::YXZ).0
    };
    let before = yaw(&sim);
    sim.step_frames(30, DT);
    let mut turned = (yaw(&sim) - before).to_degrees();
    if turned < 0.0 {
        turned += 360.0;
    }
    assert!((turned - 70.0).abs() < 2.0, "half a second turns {turned}°");
}

#[test]
fn player_walks_jumps_and_the_camera_follows() {
    let mut sim = start();
    let p0 = pos(&sim, "Player");
    let c0 = pos(&sim, "Main Camera");
    sim.state.input.press_key(Key::W);
    sim.step_frames(40, DT);
    sim.state.input.release_key(Key::W);
    let p1 = pos(&sim, "Player");
    assert!(p1.z < p0.z - 2.0, "W walks forward: {p0} -> {p1}");
    sim.step_frames(30, DT);
    assert!(
        pos(&sim, "Main Camera").z < c0.z - 1.5,
        "the camera follows"
    );

    let ground = pos(&sim, "Player").y;
    tap(&mut sim, Key::Space);
    let mut peak = ground;
    for _ in 0..40 {
        sim.step_frames(1, DT);
        peak = peak.max(pos(&sim, "Player").y);
    }
    assert!(peak > ground + 1.0, "Space jumps: {ground} -> {peak}");
    assert_clean(&sim);
}

#[test]
fn collecting_every_coin_wins_and_r_restarts() {
    let mut sim = start();
    let spots: Vec<Vec3> = coins(&sim)
        .iter()
        .map(|&c| sim.state.world.global_transform(c).translation())
        .collect();
    for (i, at) in spots.iter().enumerate() {
        place_player(&mut sim, *at);
        sim.step_frames(3, DT);
        assert_eq!(coins(&sim).len(), 7 - i, "coin at {at} collected");
        if i < 7 {
            assert_eq!(text(&sim, "Coins Text").0, format!("Coins  {} / 8", i + 1));
        }
    }
    sim.step_frames(2, DT);
    assert!(flag(&sim, "won") && !flag(&sim, "lost"));
    let (message, visible) = text(&sim, "Message Text");
    assert!(visible && message.starts_with("You win!"), "{message}");
    assert!(message.contains("Press R"), "{message}");

    tap(&mut sim, Key::R);
    sim.step_frames(5, DT);
    assert_eq!(coins(&sim).len(), 8, "the level restarted");
    assert!(!flag(&sim, "won"));
    assert!(!text(&sim, "Message Text").1);
    assert_eq!(text(&sim, "Coins Text").0, "Coins  0 / 8");
    assert_clean(&sim);
}

#[test]
fn falling_off_the_island_loses() {
    let mut sim = start();
    place_player(&mut sim, Vec3::new(14.0, 1.0, 0.0));
    sim.step_frames(90, DT);
    assert!(flag(&sim, "lost") && !flag(&sim, "won"));
    let (message, visible) = text(&sim, "Message Text");
    assert!(visible && message.starts_with("You fell off!"), "{message}");
    tap(&mut sim, Key::R);
    sim.step_frames(5, DT);
    assert!(!flag(&sim, "lost"));
    let y = pos(&sim, "Player").y;
    assert!(y > 0.5, "back on the island after the restart, y = {y}");
    assert_clean(&sim);
}

/// Walks with `key` held until `done` holds (at most 4 s), then settles.
fn walk_until(sim: &mut Simulation, key: Key, done: impl Fn(Vec3) -> bool) {
    sim.state.input.press_key(key);
    for _ in 0..240 {
        if done(pos(sim, "Player")) {
            break;
        }
        sim.step_frames(1, DT);
    }
    sim.state.input.release_key(key);
    sim.step_frames(20, DT);
}

/// The player is a character controller: it walks up the 0.2 m steps onto
/// Stone 1 and the 35° ramp onto the lookout without jumping.
#[test]
fn player_walks_up_the_steps_and_the_ramp() {
    let mut sim = start();
    place_player(&mut sim, Vec3::new(5.0, 1.0, 2.0));
    sim.step_frames(10, DT);
    walk_until(&mut sim, Key::W, |p| p.z < -1.2);
    let on_stone = pos(&sim, "Player");
    assert!(
        (on_stone.y - 1.6).abs() < 0.08,
        "on Stone 1 (0.6 m) by the steps: {on_stone}"
    );

    place_player(&mut sim, Vec3::new(-2.0, 1.0, -7.5));
    sim.step_frames(10, DT);
    walk_until(&mut sim, Key::D, |p| p.x > 3.5);
    let on_lookout = pos(&sim, "Player");
    assert!(
        (on_lookout.y - 2.8).abs() < 0.1,
        "on the 1.8 m lookout by the ramp: {on_lookout}"
    );
    assert!(!flag(&sim, "lost"));
    assert_clean(&sim);
}
