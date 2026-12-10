//! Plays the Ember port of the Godot demo "3D Physics Tests"
//! (`projects/physics_tests`) headless: the static scene (triangle-mesh
//! plane and robot head) holds the contact piles, the box stack and the
//! pyramid stand, the broadphase grid floats, and the benchmark mode plays
//! every performance stage and prints its BENCH lines.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::input::Key;
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::{BodyType, EntityId, RigidBody};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn start_scene(scene: &str) -> Simulation {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/physics_tests");
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let diags = runtime.check_all(assets.as_ref());
    assert!(diags.is_empty(), "{diags:?}");
    let mut sim =
        Simulation::from_scene_path(scene, assets, Audio::silent(), &manifest.simulation).unwrap();
    sim.start();
    sim
}

fn named(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity `{name}`"))
}

/// World positions of every dynamic body, ascending ids.
fn dynamic_positions(sim: &Simulation) -> Vec<Vec3> {
    let world = &sim.state.world;
    world
        .entities()
        .into_iter()
        .filter(|&e| {
            world
                .get::<RigidBody>(e)
                .is_some_and(|b| b.body_type == BodyType::Dynamic)
        })
        .map(|e| world.global_transform(e).translation())
        .collect()
}

fn pick(sim: &mut Simulation, key: Key) {
    sim.state.input.press_key(key);
    sim.step_frames(1, DT);
    sim.state.input.release_key(key);
    sim.step_frames(1, DT);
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

#[test]
fn the_contact_pile_lands_on_the_static_scene() {
    let mut sim = start_scene("scenes/main.scene.ron");
    // 30 ticks of waiting, then 500 boxes in a 0.2 m cube.
    sim.step_frames(40, DT);
    let bodies = dynamic_positions(&sim);
    assert_eq!(bodies.len(), 500, "500 boxes");
    assert_eq!(sim.state.physics.body_count(), 502, "plus plane and head");
    // The overlapping boxes push apart and settle on the plane.
    sim.step_frames(240, DT);
    let bodies = dynamic_positions(&sim);
    assert!(bodies.iter().all(|p| p.is_finite()), "no body exploded");
    assert!(
        bodies.iter().all(|p| p.y > -0.1),
        "nothing fell through the triangle-mesh plane"
    );
    let spread = bodies
        .iter()
        .map(|p| Vec3::new(p.x, 0.0, p.z).length())
        .fold(0.0f32, f32::max);
    assert!(spread > 3.0, "the pile spread out ({spread} m)");
    let edge = bodies
        .iter()
        .map(|p| p.x.abs().max(p.z.abs()))
        .fold(0.0f32, f32::max);
    assert!(
        edge < 50.0,
        "a box was thrown off the 100 m plane ({edge} m)"
    );
    let pairs = sim.state.physics.contact_pair_count();
    assert!(pairs > 200, "{pairs} touching pairs");
    assert_clean(&sim);
}

#[test]
fn the_box_stack_stands() {
    let mut sim = start_scene("scenes/main.scene.ron");
    pick(&mut sim, Key::Digit4);
    let start = dynamic_positions(&sim);
    assert_eq!(start.len(), 10);
    sim.step_frames(300, DT);
    for (a, b) in start.iter().zip(dynamic_positions(&sim)) {
        assert!(a.distance(b) < 0.05, "box moved from {a} to {b}");
    }
    assert_clean(&sim);
}

#[test]
fn the_box_pyramid_stands() {
    let mut sim = start_scene("scenes/main.scene.ron");
    pick(&mut sim, Key::Digit5);
    let start = dynamic_positions(&sim);
    assert_eq!(start.len(), 100, "10 rows: 19 + 17 + ... + 1 boxes");
    sim.step_frames(300, DT);
    for (a, b) in start.iter().zip(dynamic_positions(&sim)) {
        assert!(a.distance(b) < 0.05, "box moved from {a} to {b}");
    }
    assert_clean(&sim);
}

#[test]
fn the_broadphase_grid_floats() {
    let mut sim = start_scene("scenes/main.scene.ron");
    let tests = named(&sim, "Tests");
    for (field, value) in [("grid_x", 4), ("grid_y", 3), ("grid_z", 5)] {
        sim.state
            .set_script_export(tests, field, Value::Int(value))
            .unwrap();
    }
    pick(&mut sim, Key::Digit3);
    sim.step_frames(40, DT);
    let bodies = dynamic_positions(&sim);
    assert_eq!(bodies.len(), 60);
    // Without gravity, 0.8 m boxes 1 m apart never touch or move.
    sim.step_frames(20, DT);
    assert_eq!(dynamic_positions(&sim), bodies);
    assert_eq!(sim.state.physics.contact_pair_count(), 0);
    assert_clean(&sim);
}

#[test]
fn the_benchmark_plays_every_stage_and_quits() {
    let mut sim = start_scene("scenes/benchmark.scene.ron");
    let tests = named(&sim, "Tests");
    for (field, value) in [
        ("ticks_per_shape", 10),
        ("contact_bodies", 20),
        ("island_bodies", 5),
        ("grid_x", 3),
        ("grid_y", 3),
        ("grid_z", 3),
    ] {
        sim.state
            .set_script_export(tests, field, Value::Int(value))
            .unwrap();
    }
    let mut quit = false;
    for _ in 0..2000 {
        sim.step_frames(1, DT);
        if sim.state.quit_requested {
            quit = true;
            break;
        }
    }
    assert!(quit, "the benchmark quits when done");
    assert_eq!(
        sim.state.script_export(tests, "finished"),
        Some(Value::Bool(true))
    );
    let lines: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.message.starts_with("BENCH ember "))
        .map(|e| e.message.clone())
        .collect();
    let labels: Vec<&str> = lines.iter().map(|l| l.split(' ').nth(2).unwrap()).collect();
    assert_eq!(
        labels,
        [
            "test=contacts/box",
            "test=contacts/capsule",
            "test=contacts/cylinder",
            "test=contacts/convex",
            "test=contacts/sphere",
            "test=contact_islands/box",
            "test=contact_islands/capsule",
            "test=contact_islands/cylinder",
            "test=contact_islands/convex",
            "test=contact_islands/sphere",
            "test=broadphase/add",
            "test=broadphase/asleep",
            "test=broadphase/move",
            "test=broadphase/remove",
        ],
        "{lines:#?}"
    );
    assert!(lines[0].contains(" bodies=22 ticks=11 "), "{}", lines[0]);
    assert!(lines[5].contains(" bodies=82 "), "{}", lines[5]);
    assert!(lines[10].contains(" bodies=27 ticks=61 "), "{}", lines[10]);
    assert!(lines[11].contains(" bodies=27 ticks=121 "), "{}", lines[11]);
    assert_clean(&sim);
}

/// The benchmark's stages at full size, headless, with their BENCH lines
/// (step average, median and worst step per stage). `PHYSICS_TESTS_TICKS`
/// sets the ticks per shape of the contact stages (default 300).
///
/// `cargo test --release -p ember-runtime --test physics_tests -- --ignored --nocapture benchmark_stages`
#[test]
#[ignore = "performance measurement; run in release"]
fn benchmark_stages() {
    let mut sim = start_scene("scenes/benchmark.scene.ron");
    let tests = named(&sim, "Tests");
    if let Some(ticks) = std::env::var("PHYSICS_TESTS_TICKS")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
    {
        sim.state
            .set_script_export(tests, "ticks_per_shape", Value::Int(ticks))
            .unwrap();
    }
    // One 60 Hz physics tick per frame, as in the player.
    while !sim.state.quit_requested {
        sim.step_frames(1, DT);
    }
    for e in sim.state.log.entries() {
        if e.message.starts_with("BENCH ember ") {
            eprintln!("{}", e.message);
        }
    }
}

/// Where a contact-islands step goes once the piles have settled: the box
/// stage (16 piles of 200 boxes) from its 60th tick to its 300th, with the
/// profiler's breakdown (sync, rapier, write-back, events). `PHYSICS_TESTS_SHAPE`
/// picks another shape's stage by its position (0 box, 1 capsule, 2 cylinder,
/// 3 convex, 4 sphere).
///
/// `cargo test --release -p ember-runtime --test physics_tests -- --ignored --nocapture islands_step`
#[test]
#[ignore = "performance measurement; run in release"]
fn islands_step_profile() {
    let mut sim = start_scene("scenes/benchmark.scene.ron");
    let tests = named(&sim, "Tests");
    sim.state
        .set_script_export(tests, "test", Value::Int(2))
        .unwrap();
    let shape: usize = std::env::var("PHYSICS_TESTS_SHAPE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // Wait for that shape's piles to spawn (the stages spawn and clear 3200
    // bodies in turn), then let them settle for a second.
    let mut spawned = 0;
    let mut was_empty = true;
    while spawned <= shape {
        sim.step_frames(1, DT);
        let empty = sim.state.world.len() < 1000;
        if was_empty && !empty {
            spawned += 1;
        }
        was_empty = empty;
        assert!(!sim.state.quit_requested, "the stage never came");
    }
    for _ in 0..60 {
        sim.step_frames(1, DT);
    }
    ember_runtime::core::profiler::start(240);
    for _ in 0..240 {
        sim.step_frames(1, DT);
        ember_runtime::core::profiler::end_frame();
    }
    let capture = ember_runtime::core::profiler::stop().unwrap();
    assert!(sim.state.world.len() > 3000, "the piles were cleared early");
    eprintln!("{}", capture.summary_text());
}
