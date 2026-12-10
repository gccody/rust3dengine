//! Plays the Ember port of Godot's "Truck Town" demo (`projects/truck_town`)
//! headless: the car selection, driving each vehicle with simulated input,
//! the moods, and the benchmark, whose autopilot drives every vehicle round
//! the town's loop (the trailer on its limited ball hitch, the towed van on
//! its chain).

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::input::Key;
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::{DirectionalLight, EntityId, Name, SpotLight, Tags};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn start_scene(scene: &str) -> Simulation {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/truck_town");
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

fn find(sim: &Simulation, name: &str) -> Option<EntityId> {
    sim.state.world.find_by_name(name)
}

fn named(sim: &Simulation, name: &str) -> EntityId {
    find(sim, name).unwrap_or_else(|| panic!("no entity `{name}`"))
}

/// Every entity named `name`, ascending ids.
fn all_named(sim: &Simulation, name: &str) -> Vec<EntityId> {
    let world = &sim.state.world;
    world
        .entities()
        .into_iter()
        .filter(|&e| world.get::<Name>(e).is_some_and(|n| n.0 == name))
        .collect()
}

/// Every entity tagged `tag`, ascending ids.
fn tagged(sim: &Simulation, tag: &str) -> Vec<EntityId> {
    let world = &sim.state.world;
    world
        .entities()
        .into_iter()
        .filter(|&e| world.get::<Tags>(e).is_some_and(|t| t.contains(tag)))
        .collect()
}

fn position(sim: &Simulation, e: EntityId) -> Vec3 {
    sim.state.world.global_transform(e).translation()
}

fn up(sim: &Simulation, e: EntityId) -> Vec3 {
    let (_, r, _) = sim
        .state
        .world
        .global_transform(e)
        .0
        .to_scale_rotation_translation();
    r * Vec3::Y
}

fn tap(sim: &mut Simulation, key: Key) {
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

/// One benchmark stage driven by the autopilot for `seconds`: returns the
/// simulation, the lead body and the distance it drove. Prints where it
/// is every second when `TRUCK_TOWN_TRACE` is set.
fn autopilot(stage: &str, seconds: u32) -> (Simulation, EntityId, f32) {
    let mut sim = start_scene("scenes/benchmark.scene.ron");
    let bench = named(&sim, "TownScene");
    sim.state
        .set_script_export(bench, "ticks", Value::Int(1_000_000))
        .unwrap();
    sim.state
        .set_script_export(bench, "only", Value::Str(stage.into()))
        .unwrap();
    sim.step_frames(1, DT);
    let trace = std::env::var_os("TRUCK_TOWN_TRACE").is_some();
    let body = named(&sim, "Body");
    let mut last = position(&sim, body);
    let mut distance = 0.0;
    for s in 0..seconds {
        for _ in 0..60 {
            sim.step_frames(1, DT);
            let p = position(&sim, body);
            distance += p.distance(last);
            last = p;
        }
        if trace {
            let wp = sim.state.script_export(body, "waypoint");
            eprintln!("{stage} t={s} pos={last:.2} waypoint={wp:?} distance={distance:.1}");
        }
        assert!(up(&sim, body).y > 0.3, "{stage} tipped over at {s} s");
    }
    (sim, body, distance)
}

#[test]
fn the_van_drives_the_benchmark_loop() {
    let (sim, body, distance) = autopilot("van", 40);
    // Godot's minivan covers about 230 m of the loop in 40 s.
    assert!(distance > 180.0, "drove {distance} m");
    assert!(position(&sim, body).y > 3.0, "still on the town's ground");
    assert_clean(&sim);
}

#[test]
fn the_trailer_truck_pulls_its_trailer_round_the_loop() {
    let (sim, body, distance) = autopilot("trailer", 40);
    assert!(distance > 120.0, "drove {distance} m");
    let trailer = named(&sim, "Trailer");
    let gap = position(&sim, trailer).distance(position(&sim, body));
    assert!(gap < 4.5, "the trailer stays hitched ({gap} m behind)");
    assert!(up(&sim, trailer).y > 0.5, "the trailer stays upright");
    assert_clean(&sim);
}

#[test]
fn the_tow_truck_drags_the_van_on_its_chain() {
    let (sim, body, distance) = autopilot("tow", 40);
    assert!(distance > 120.0, "drove {distance} m");
    let towed = named(&sim, "Body2");
    let gap = position(&sim, towed).distance(position(&sim, body));
    assert!(gap < 6.0, "the chain holds the van ({gap} m behind)");
    // Each chain link stays near the next (pin joints, 0.3 m capsules).
    let links: Vec<Vec3> = (1..=5)
        .map(|i| position(&sim, named(&sim, &format!("ChainB{i}"))))
        .collect();
    for pair in links.windows(2) {
        assert!(pair[0].distance(pair[1]) < 0.6, "chain links {pair:?}");
    }
    assert_clean(&sim);
}

#[test]
fn the_menu_spawns_each_vehicle_and_escape_returns() {
    let mut sim = start_scene("scenes/main.scene.ron");
    sim.step_frames(2, DT);
    assert!(find(&sim, "Body").is_none(), "the menu comes first");
    for (key, root) in [
        (Key::Digit1, "CarBase"),
        (Key::Digit2, "TrailerTruck"),
        (Key::Digit3, "TowTruck"),
    ] {
        tap(&mut sim, key);
        let car = named(&sim, root);
        let body = named(&sim, "Body");
        let start = position(&sim, body);
        let spawn = position(&sim, named(&sim, "InstancePos"));
        assert!(start.distance(spawn) < 1.0, "{root} at InstancePos");
        // Settle, then drive forward for three seconds.
        sim.step_frames(60, DT);
        sim.state.input.press_key(Key::W);
        sim.step_frames(180, DT);
        sim.state.input.release_key(Key::W);
        let moved = position(&sim, body).distance(start);
        assert!(moved > 5.0, "{root} drove {moved} m");
        assert_eq!(all_named(&sim, "Camera").len(), 1, "one follow camera");
        tap(&mut sim, Key::Escape);
        sim.step_frames(2, DT);
        assert!(!sim.state.world.contains(car), "{root} removed");
        assert!(all_named(&sim, "Camera").is_empty(), "its camera too");
    }
    assert_clean(&sim);
}

#[test]
fn moods_switch_the_sun_lamps_and_headlights() {
    let mut sim = start_scene("scenes/main.scene.ron");
    tap(&mut sim, Key::Digit1);
    let sun = named(&sim, "DirectionalLight3D");
    let lamps = tagged(&sim, "lamp");
    let headlights = tagged(&sim, "headlight");
    assert_eq!(lamps.len(), 10);
    assert_eq!(headlights.len(), 2);
    let active = |sim: &Simulation, e| sim.state.world.is_active(e);
    // Day: the lamps and headlights are off.
    assert!(lamps.iter().all(|&l| !active(&sim, l)));
    let day = sim
        .state
        .world
        .get::<DirectionalLight>(sun)
        .unwrap()
        .intensity;
    // Sunset: lamps on, headlights fade in.
    tap(&mut sim, Key::M);
    sim.step_frames(30, DT);
    let sunset = sim
        .state
        .world
        .get::<DirectionalLight>(sun)
        .unwrap()
        .intensity;
    assert!(
        sunset > day,
        "the sunset sun is stronger ({sunset} vs {day})"
    );
    assert!(lamps.iter().all(|&l| active(&sim, l)));
    for &h in &headlights {
        assert!(active(&sim, h));
        let i = sim.state.world.get::<SpotLight>(h).unwrap().intensity;
        assert!(i > 5.0, "headlight on ({i})");
    }
    // L switches the headlights off.
    tap(&mut sim, Key::L);
    sim.step_frames(30, DT);
    assert!(headlights.iter().all(|&h| !active(&sim, h)));
    // Night, then sunrise: the lamps go out again.
    tap(&mut sim, Key::M);
    assert!(lamps.iter().all(|&l| active(&sim, l)));
    tap(&mut sim, Key::M);
    assert!(lamps.iter().all(|&l| !active(&sim, l)));
    assert_clean(&sim);
}

#[test]
fn the_benchmark_plays_every_stage_and_quits() {
    let mut sim = start_scene("scenes/benchmark.scene.ron");
    let bench = named(&sim, "TownScene");
    sim.state
        .set_script_export(bench, "ticks", Value::Int(120))
        .unwrap();
    sim.state
        .set_script_export(bench, "traffic", Value::Int(6))
        .unwrap();
    let mut quit = false;
    for _ in 0..1000 {
        sim.step_frames(1, DT);
        if sim.state.quit_requested {
            quit = true;
            break;
        }
    }
    assert!(quit, "the benchmark quits when done");
    let lines: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.message.starts_with("BENCH ember "))
        .map(|e| e.message.clone())
        .collect();
    let fields: Vec<(String, String)> = lines
        .iter()
        .map(|l| {
            let mut words = l.split(' ').skip(2);
            (
                words.next().unwrap().to_string(),
                words.next().unwrap().to_string(),
            )
        })
        .collect();
    let expected: Vec<(String, String)> = [
        ("stage=van", "vehicles=1"),
        ("stage=trailer", "vehicles=1"),
        ("stage=tow", "vehicles=1"),
        ("stage=traffic", "vehicles=6"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(fields, expected);
    for line in &lines {
        assert!(line.contains(" ticks=120 "), "{line}");
        assert!(line.contains(" step_avg_ms="), "{line}");
    }
    assert_clean(&sim);
}

/// The traffic stage's physics step, headless, with the profiler's
/// breakdown (sync, wheel casts, rapier, write-back): one frame per 120 Hz
/// tick. `TRUCK_TOWN_TICKS` sets the length (default 3600). Ends with the
/// run's `pose_hash`, to check that a change keeps the simulation bit for bit.
///
/// `cargo test --release -p ember-runtime --test truck_town -- --ignored --nocapture traffic_step`
#[test]
#[ignore = "performance measurement; run in release"]
fn traffic_step_profile() {
    let ticks: usize = std::env::var("TRUCK_TOWN_TICKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3600);
    let mut sim = start_scene("scenes/benchmark.scene.ron");
    let bench = named(&sim, "TownScene");
    sim.state
        .set_script_export(bench, "ticks", Value::Int(ticks as i64))
        .unwrap();
    sim.state
        .set_script_export(bench, "only", Value::Str("traffic".into()))
        .unwrap();
    // Spawn the cars and let them settle before recording.
    for _ in 0..120 {
        sim.step_frames(1, 1.0 / 120.0);
    }
    ember_runtime::core::profiler::start(ticks);
    for _ in 0..ticks - 120 {
        sim.step_frames(1, 1.0 / 120.0);
        ember_runtime::core::profiler::end_frame();
    }
    let capture = ember_runtime::core::profiler::stop().unwrap();
    for _ in 0..240 {
        sim.step_frames(1, 1.0 / 120.0);
    }
    for e in sim.state.log.entries() {
        if e.message.starts_with("BENCH ember ") {
            eprintln!("{}", e.message);
        }
    }
    eprintln!("{}", capture.summary_text());
    eprintln!("pose_hash={:016x}", pose_hash(&sim));
}

/// An FNV-1a hash of every entity's transform bits, in ascending id order:
/// equal across builds when a change keeps the simulation bit for bit.
fn pose_hash(sim: &Simulation) -> u64 {
    let world = &sim.state.world;
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for id in world.entities() {
        let Some(t) = world.get::<ember_runtime::core::Transform>(id) else {
            continue;
        };
        for v in t
            .translation
            .to_array()
            .into_iter()
            .chain(t.rotation.to_array())
        {
            hash = (hash ^ u64::from(v.to_bits())).wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

/// What spawning each vehicle costs in the benchmark (its `spawn_ms`: the stage's
/// `world.instantiate` and the script setting the car up, timed by the script), each
/// from a freshly loaded scene, so every spawn but the traffic's is the prefab's first.
/// Medians of `TRUCK_TOWN_RUNS` loads (default 15).
///
/// `cargo test --release -p ember-runtime --test truck_town -- --ignored --nocapture spawn_cost`
#[test]
#[ignore = "performance measurement; run in release"]
fn spawn_cost() {
    let runs: usize = std::env::var("TRUCK_TOWN_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(15);
    let mut spawns: Vec<(String, Vec<f64>)> = Vec::new();
    for _ in 0..runs {
        let mut sim = start_scene("scenes/benchmark.scene.ron");
        let bench = named(&sim, "TownScene");
        sim.state
            .set_script_export(bench, "ticks", Value::Int(2))
            .unwrap();
        sim.state
            .set_script_export(bench, "traffic", Value::Int(1))
            .unwrap();
        for _ in 0..100 {
            sim.step_frames(1, 1.0 / 120.0);
            if sim.state.quit_requested {
                break;
            }
        }
        for e in sim.state.log.entries() {
            let Some(line) = e.message.strip_prefix("BENCH ember ") else {
                continue;
            };
            let field = |key: &str| {
                line.split(' ')
                    .find_map(|w| w.strip_prefix(key))
                    .unwrap()
                    .to_string()
            };
            let (stage, ms) = (field("stage="), field("spawn_ms=").parse().unwrap());
            match spawns.iter_mut().find(|(s, _)| *s == stage) {
                Some((_, v)) => v.push(ms),
                None => spawns.push((stage, vec![ms])),
            }
        }
    }
    for (stage, mut v) in spawns {
        v.sort_by(f64::total_cmp);
        eprintln!(
            "{stage}: spawn {:.3} ms (median of {}, min {:.3})",
            v[v.len() / 2],
            v.len(),
            v[0]
        );
    }
}
