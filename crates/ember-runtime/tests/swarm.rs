//! Plays Lumen Swarm (`projects/swarm`) headless with simulated mouse input
//! and asserts real gameplay outcomes: flocking, gather/spread, combat,
//! towers, waves, the day/night cycle and the win/lose conditions.
//!
//! The perf test is `#[ignore]`d; run it with
//! `cargo test --release -p ember-runtime --test swarm -- --ignored --nocapture`.

// The perf test reports its measurements on stdout.
#![allow(clippy::print_stdout)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::scene::SceneFile;
use ember_runtime::core::{EntityId, FieldValue, MeshRenderer, Tags, Transform};
use ember_runtime::render::{game_camera, world_to_screen};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn project_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/swarm")
}

/// Starts the game with some `export` fields of the Game script overridden.
fn start_with(fields: &[(&str, FieldValue)]) -> Simulation {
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
    let text = assets.read_string(&manifest.startup_scene).unwrap();
    let mut scene = SceneFile::from_ron(&text).unwrap();
    let game = scene
        .entities
        .iter_mut()
        .find(|e| e.name.as_ref().is_some_and(|n| n.0 == "Game"))
        .unwrap();
    let script = game.script.as_mut().unwrap();
    // Tests are silent and deterministic.
    script
        .fields
        .insert("sound".into(), FieldValue::Bool(false));
    for (name, value) in fields {
        script.fields.insert((*name).to_string(), value.clone());
    }
    let mut sim = Simulation::new(&scene, assets, Audio::silent(), &manifest.simulation).unwrap();
    sim.start();
    assert_no_errors(&sim);
    sim
}

fn start() -> Simulation {
    start_with(&[])
}

/// Swarm-only tests: no waves.
fn calm() -> Simulation {
    start_with(&[("waves_enabled", FieldValue::Bool(false))])
}

fn game(sim: &Simulation) -> EntityId {
    sim.state.world.find_by_name("Game").unwrap()
}

fn field(sim: &Simulation, name: &str) -> Value {
    sim.state
        .script_export(game(sim), name)
        .unwrap_or_else(|| panic!("no field {name}"))
}

fn float(sim: &Simulation, name: &str) -> f64 {
    field(sim, name).as_float().unwrap()
}

fn int(sim: &Simulation, name: &str) -> i64 {
    field(sim, name).as_int().unwrap()
}

fn boolean(sim: &Simulation, name: &str) -> bool {
    field(sim, name).as_bool().unwrap()
}

fn vec3(sim: &Simulation, name: &str) -> Vec3 {
    field(sim, name).as_vec3().unwrap()
}

fn set(sim: &mut Simulation, name: &str, value: Value) {
    let g = game(sim);
    sim.state.set_script_export(g, name, value).unwrap();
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
    let errs = errors(sim);
    assert!(errs.is_empty(), "{errs:#?}");
}

fn step(sim: &mut Simulation, seconds: f64) {
    sim.step_frames((seconds / DT).round() as u32, DT);
}

/// Points the mouse at a world position on the swarm's flight plane.
fn aim(sim: &mut Simulation, target: Vec3) {
    let cam = game_camera(&sim.state.world);
    let p = Vec3::new(target.x, 1.2, target.z);
    let px = world_to_screen(&cam, p, sim.state.screen_size).unwrap();
    sim.state.input.set_mouse_position(px);
}

/// World positions of every visible firefly.
fn fireflies(sim: &Simulation) -> Vec<Vec3> {
    let mut v: Vec<(EntityId, Vec3)> = sim
        .state
        .world
        .ecs()
        .query::<(
            &ember_runtime::core::world::Uid,
            &Tags,
            &Transform,
            &MeshRenderer,
        )>()
        .iter()
        .filter(|(_, tags, _, mr)| tags.contains("firefly") && mr.visible)
        .map(|(u, _, t, _)| (u.0, t.translation))
        .collect();
    v.sort_by_key(|(id, _)| *id);
    v.into_iter().map(|(_, p)| p).collect()
}

fn planar(v: Vec3) -> Vec2 {
    Vec2::new(v.x, v.z)
}

fn centroid(points: &[Vec3]) -> Vec2 {
    points.iter().map(|p| planar(*p)).sum::<Vec2>() / points.len() as f32
}

fn mean_radius(points: &[Vec3]) -> f32 {
    let c = centroid(points);
    points.iter().map(|p| planar(*p).distance(c)).sum::<f32>() / points.len() as f32
}

fn min_pair_distance(points: &[Vec3]) -> f32 {
    let mut best = f32::INFINITY;
    for i in 0..points.len() {
        for j in (i + 1)..points.len() {
            best = best.min(points[i].distance(points[j]));
        }
    }
    best
}

fn tower_positions(sim: &Simulation) -> Vec<Vec3> {
    let mut ids = sim.state.world.find_by_tag("tower");
    ids.sort_unstable();
    ids.iter()
        .map(|id| sim.state.world.get::<Transform>(*id).unwrap().translation)
        .collect()
}

fn creature_count(sim: &Simulation) -> usize {
    sim.state
        .world
        .find_by_tag("creature")
        .into_iter()
        .filter(|id| sim.state.is_alive(*id))
        .count()
}

#[test]
fn world_is_generated_from_the_seed() {
    let mut sim = start();
    step(&mut sim, DT);
    assert_eq!(fireflies(&sim).len(), 240);
    assert_eq!(int(&sim, "swarm_count"), 240);
    assert_eq!(tower_positions(&sim).len(), 4);
    assert_eq!(int(&sim, "towers_lit"), 4);
    assert!(
        sim.state.world.find_by_tag("tile").len() > 400,
        "ground tiles"
    );
    assert!(sim.state.world.find_by_tag("fog").len() >= 40, "fog ring");
    assert!(sim.state.world.len() > 1400, "{}", sim.state.world.len());
    // Same seed, same world; another seed, another world.
    let mut again = start();
    step(&mut again, DT);
    assert_eq!(sim.state.world.len(), again.state.world.len());
    assert!(fireflies(&sim) == fireflies(&again), "deterministic");
    let mut other = start_with(&[("seed", FieldValue::Int(99))]);
    step(&mut other, DT);
    assert!(fireflies(&sim) != fireflies(&other), "seeded");
    // The flow field is solved and rendered lights stay within the
    // renderer's budget of 64 point lights.
    let lights = sim
        .state
        .world
        .ecs()
        .query::<&ember_runtime::core::PointLight>()
        .iter()
        .count();
    assert!((5..=32).contains(&lights), "{lights} point lights");
}

/// Positions of the live creatures (their root entities).
fn creatures(sim: &Simulation) -> Vec<Vec3> {
    let mut ids = sim.state.world.find_by_tag("creature");
    ids.retain(|id| sim.state.is_alive(*id));
    ids.sort_unstable();
    ids.iter()
        .map(|id| sim.state.world.get::<Transform>(*id).unwrap().translation)
        .collect()
}

#[test]
fn swarm_follows_the_cursor() {
    let mut sim = calm();
    let start_c = centroid(&fireflies(&sim));
    for target in [Vec3::new(12.0, 0.0, -6.0), Vec3::new(-10.0, 0.0, 9.0)] {
        let before = centroid(&fireflies(&sim)).distance(planar(target));
        aim(&mut sim, target);
        step(&mut sim, 1.0);
        let mid = centroid(&fireflies(&sim)).distance(planar(target));
        assert!(
            mid < before - 3.0,
            "moving towards {target}: {before} -> {mid}"
        );
        step(&mut sim, 4.0);
        let after = centroid(&fireflies(&sim)).distance(planar(target));
        assert!(after < 2.0, "arrived near {target}: {after}");
        // The script's cursor is the mouse ray hit on the flight plane.
        assert!(planar(vec3(&sim, "cursor")).distance(planar(target)) < 0.05);
        assert!(planar(vec3(&sim, "centroid")).distance(centroid(&fireflies(&sim))) < 0.3);
    }
    assert!(start_c.distance(centroid(&fireflies(&sim))) > 5.0);
    assert_eq!(int(&sim, "swarm_count"), 240, "no losses without enemies");
    assert_no_errors(&sim);
}

#[test]
fn separation_keeps_minimum_spacing() {
    let mut sim = start_with(&[
        ("waves_enabled", FieldValue::Bool(false)),
        ("start_boids", FieldValue::Int(320)),
    ]);
    aim(&mut sim, Vec3::new(-4.0, 0.0, -2.0));
    for (button, label) in [(None, "cruise"), (Some(MouseButton::Left), "gather")] {
        if let Some(b) = button {
            sim.state.input.press_mouse(b);
        }
        step(&mut sim, 4.0);
        let mut worst = f32::INFINITY;
        for _ in 0..10 {
            step(&mut sim, 0.1);
            worst = worst.min(min_pair_distance(&fireflies(&sim)));
        }
        assert!(worst > 0.18, "{label}: two fireflies {worst} apart");
        assert!(float(&sim, "min_spacing") > 0.18, "{label}");
    }
    // The packed ball is genuinely dense: spacing is near the limit.
    assert!(min_pair_distance(&fireflies(&sim)) < 0.45);
    assert_no_errors(&sim);
}

#[test]
fn gather_and_spread_change_the_swarm_radius() {
    let mut sim = calm();
    let target = Vec3::new(2.0, 0.0, 4.0);
    aim(&mut sim, target);
    step(&mut sim, 4.0);
    let cruise = mean_radius(&fireflies(&sim));
    assert_eq!(int(&sim, "mode"), 0);

    sim.state.input.press_mouse(MouseButton::Left);
    step(&mut sim, 3.0);
    let gather = mean_radius(&fireflies(&sim));
    assert_eq!(int(&sim, "mode"), 1);
    sim.state.input.release_mouse(MouseButton::Left);

    sim.state.input.press_mouse(MouseButton::Right);
    step(&mut sim, 4.0);
    let spread = mean_radius(&fireflies(&sim));
    assert_eq!(int(&sim, "mode"), 2);
    // Spread fireflies also rise to light the ground.
    let fly = fireflies(&sim);
    let avg_y = fly.iter().map(|p| p.y).sum::<f32>() / fly.len() as f32;
    assert!(avg_y > 1.4, "{avg_y}");
    sim.state.input.release_mouse(MouseButton::Right);

    assert!(gather < cruise * 0.75, "gather {gather} vs cruise {cruise}");
    assert!(spread > cruise * 1.8, "spread {spread} vs cruise {cruise}");
    assert!((float(&sim, "swarm_radius") as f32 - spread).abs() < 0.5);
    // In every mode the swarm stays centred on the cursor.
    assert!(centroid(&fly).distance(planar(target)) < 2.0);
    assert_no_errors(&sim);
}

#[test]
fn creatures_take_damage_and_die_under_the_swarm() {
    let mut sim = calm();
    // Three crawlers and a brute far from the lanterns' light.
    set(
        &mut sim,
        "spawn_at",
        Value::Vec3(Vec3::new(-2.0, 0.0, -22.0)),
    );
    set(&mut sim, "spawn_request", Value::Int(3));
    step(&mut sim, 0.1);
    set(
        &mut sim,
        "spawn_at",
        Value::Vec3(Vec3::new(3.0, 0.0, -21.0)),
    );
    set(&mut sim, "spawn_brute", Value::Bool(true));
    set(&mut sim, "spawn_request", Value::Int(1));
    step(&mut sim, 0.1);
    assert_eq!(creature_count(&sim), 4);
    assert_eq!(int(&sim, "creatures_alive"), 4);
    let full = float(&sim, "creature_hp");
    assert!(full > 30.0, "{full}");

    // Without the swarm nearby nothing hurts them.
    aim(&mut sim, Vec3::new(0.0, 0.0, 14.0));
    step(&mut sim, 1.0);
    assert!((float(&sim, "creature_hp") - full).abs() < 1e-6);

    // Hunt them with a gathered swarm until none is left.
    sim.state.input.press_mouse(MouseButton::Left);
    let mut seconds = 0.0;
    let mut hurt = false;
    while creature_count(&sim) > 0 {
        let first = creatures(&sim)[0];
        aim(&mut sim, first);
        step(&mut sim, 0.25);
        seconds += 0.25;
        hurt |= float(&sim, "creature_hp") < full - 1.0;
        assert!(
            seconds < 40.0,
            "the swarm failed to kill: {:?}",
            creatures(&sim)
        );
    }
    assert!(hurt);
    step(&mut sim, 0.5); // deferred destruction
    assert_eq!(int(&sim, "kills"), 4);
    assert_eq!(int(&sim, "creatures_alive"), 0);
    assert!(sim.state.world.find_by_tag("creature").is_empty());
    // Fireflies burn out in contact with shadows.
    let lost = int(&sim, "boids_lost");
    assert!(lost >= 1, "no fireflies were lost");
    assert_eq!(int(&sim, "swarm_count"), 240 - lost);
    assert_eq!(fireflies(&sim).len() as i64, 240 - lost);
    assert_no_errors(&sim);
}

#[test]
fn towers_dim_under_attack_and_are_relit_by_the_swarm() {
    let mut sim = calm();
    let towers = tower_positions(&sim);
    let t0 = towers[0];
    // Park the swarm on the far side and let crawlers reach tower 0.
    aim(&mut sim, -t0);
    set(&mut sim, "spawn_at", Value::Vec3(t0 * 1.6));
    set(&mut sim, "spawn_request", Value::Int(5));
    let mut seconds = 0.0;
    while float(&sim, "tower_light_0") > 0.75 {
        step(&mut sim, 0.5);
        seconds += 0.5;
        assert!(seconds < 60.0, "tower never dimmed");
    }
    assert!(
        float(&sim, "tower_light_1") >= 1.0,
        "only the attacked tower dims"
    );
    assert_eq!(int(&sim, "towers_lit"), 4);

    // Clear the attackers, then hover over the lantern.
    sim.state.input.press_mouse(MouseButton::Left);
    let mut seconds = 0.0;
    while creature_count(&sim) > 0 {
        let first = creatures(&sim)[0];
        aim(&mut sim, first);
        step(&mut sim, 0.25);
        seconds += 0.25;
        assert!(seconds < 40.0, "attackers survived");
    }
    sim.state.input.release_mouse(MouseButton::Left);
    let dimmed = float(&sim, "tower_light_0");
    assert!(dimmed < 1.0);
    aim(&mut sim, t0);
    let born_before = int(&sim, "boids_born");
    let count_before = int(&sim, "swarm_count");
    let mut seconds = 0.0;
    while int(&sim, "tower_level_0") < 2 {
        step(&mut sim, 0.5);
        seconds += 0.5;
        assert!(
            seconds < 60.0,
            "tower never grew (light {})",
            float(&sim, "tower_light_0")
        );
    }
    assert!(
        (float(&sim, "tower_light_0") - 1.0).abs() < 1e-9,
        "relit to full"
    );
    // Growing a lantern spawns fireflies and widens its light.
    let born = int(&sim, "boids_born") - born_before;
    assert!(born >= 10, "{born}");
    assert_eq!(int(&sim, "swarm_count"), count_before + born);
    let light = sim
        .state
        .world
        .children(sim.state.world.find_by_tag("tower")[0])[2];
    let range = sim
        .state
        .world
        .get::<ember_runtime::core::PointLight>(light)
        .unwrap()
        .range;
    assert!(range > 10.0, "light range {range}");
    assert_no_errors(&sim);
}

#[test]
fn waves_escalate_with_the_day_night_cycle() {
    let mut sim = start_with(&[
        ("night_length", FieldValue::Float(30.0)),
        ("day_length", FieldValue::Float(14.0)),
        ("first_wave_delay", FieldValue::Float(3.0)),
        ("tower_drain_scale", FieldValue::Float(0.0)),
    ]);
    // Keep the swarm out of the way.
    aim(&mut sim, Vec3::new(0.0, 0.0, 20.0));
    let sky = sim.state.world.find_by_name("Sky Light").unwrap();
    let sky_intensity = |sim: &Simulation| {
        sim.state
            .world
            .get::<ember_runtime::core::DirectionalLight>(sky)
            .unwrap()
            .intensity
    };
    let mut sizes_by_night: Vec<Vec<i64>> = vec![Vec::new(), Vec::new()];
    let mut last_waves = 0;
    let mut night_sky = 0.0f32;
    let mut day_sky = 0.0f32;
    let mut max_creatures = 0;
    let mut cleared_by_day = false;
    let mut t = 0.0;
    while t < 30.0 + 14.0 + 30.0 {
        step(&mut sim, 0.25);
        t += 0.25;
        let waves = int(&sim, "waves_spawned");
        if waves > last_waves {
            let night = int(&sim, "night") as usize;
            sizes_by_night[night - 1].push(int(&sim, "last_wave_size"));
            last_waves = waves;
        }
        max_creatures = max_creatures.max(creature_count(&sim));
        if boolean(&sim, "is_night") {
            night_sky = sky_intensity(&sim);
            assert!(float(&sim, "clock") >= 20.0 || float(&sim, "clock") <= 6.0);
        } else {
            day_sky = day_sky.max(sky_intensity(&sim));
            assert!((6.0..=20.0).contains(&float(&sim, "clock")));
            if creature_count(&sim) == 0 {
                cleared_by_day = true;
            }
        }
    }
    assert_eq!(int(&sim, "night"), 2);
    // Night 1: 3 waves of 5, 6, 7; night 2 starts bigger and has more waves.
    assert_eq!(sizes_by_night[0], vec![5, 6, 7]);
    assert!(sizes_by_night[1].len() >= 3, "{sizes_by_night:?}");
    assert!(sizes_by_night[1][0] > sizes_by_night[0][0]);
    assert!(sizes_by_night[1][2] > sizes_by_night[0][2]);
    assert!(max_creatures >= 10, "{max_creatures}");
    // Creatures retreat into the fog at dawn and the sun comes up.
    assert!(cleared_by_day, "creatures did not retreat at dawn");
    assert!(
        day_sky > night_sky * 3.0,
        "day {day_sky} vs night {night_sky}"
    );
    assert!(!boolean(&sim, "game_over"));
    assert_no_errors(&sim);
}

#[test]
fn surviving_the_nights_wins() {
    let mut sim = start_with(&[
        ("nights_to_win", FieldValue::Int(2)),
        ("night_length", FieldValue::Float(12.0)),
        ("day_length", FieldValue::Float(4.0)),
        ("waves_enabled", FieldValue::Bool(false)),
    ]);
    aim(&mut sim, Vec3::new(0.0, 0.0, 0.0));
    step(&mut sim, 12.5);
    assert!(!boolean(&sim, "is_night"));
    assert!(!boolean(&sim, "game_over"), "one night is not enough");
    // Dawn rewards the swarm: every lantern spawns fireflies.
    assert!(int(&sim, "swarm_count") > 240);
    step(&mut sim, 4.0 + 12.5);
    assert_eq!(int(&sim, "night"), 2);
    assert!(boolean(&sim, "game_over"));
    assert!(boolean(&sim, "won"));
    // The end screen is drawn and R restarts the game.
    assert!(sim.state.ui.iter().any(|c| matches!(c,
        ember_runtime::hud::UiCommand::Text { text, .. } if text == "THE LIGHT ENDURES")));
    sim.state.input.press_key(Key::R);
    step(&mut sim, 0.1);
    sim.state.input.release_key(Key::R);
    step(&mut sim, 0.1);
    assert!(!boolean(&sim, "game_over"));
    assert_eq!(int(&sim, "night"), 1);
    assert_no_errors(&sim);
}

#[test]
fn losing_every_lantern_loses_the_game() {
    let mut sim = calm();
    aim(&mut sim, Vec3::new(0.0, 0.0, 24.0));
    for t in tower_positions(&sim) {
        set(&mut sim, "spawn_at", Value::Vec3(t * 1.4));
        set(&mut sim, "spawn_brute", Value::Bool(true));
        set(&mut sim, "spawn_request", Value::Int(4));
        step(&mut sim, 0.1);
    }
    let mut seconds = 0.0;
    let mut lit_seen = vec![];
    while !boolean(&sim, "game_over") {
        step(&mut sim, 0.5);
        seconds += 0.5;
        lit_seen.push(int(&sim, "towers_lit"));
        assert!(seconds < 120.0, "towers never fell: {lit_seen:?}");
    }
    assert!(!boolean(&sim, "won"));
    assert_eq!(int(&sim, "towers_lit"), 0);
    // Lanterns fell one at a time, never relit.
    assert!(lit_seen.windows(2).all(|w| w[1] <= w[0]));
    assert!(sim.state.ui.iter().any(|c| matches!(c,
        ember_runtime::hud::UiCommand::Text { text, .. } if text == "SWALLOWED BY THE DARK")));
    assert_no_errors(&sim);
}

#[test]
fn scroll_zooms_the_camera() {
    let mut sim = calm();
    let cam = sim.state.world.find_by_name("Camera").unwrap();
    let dist = |sim: &Simulation| {
        sim.state
            .world
            .get::<Transform>(cam)
            .unwrap()
            .translation
            .length()
    };
    step(&mut sim, 0.5);
    let before = dist(&sim);
    sim.state.input.add_scroll(Vec2::new(0.0, 4.0));
    step(&mut sim, 1.0);
    let closer = dist(&sim);
    assert!(closer < before * 0.8, "{before} -> {closer}");
    sim.state.input.add_scroll(Vec2::new(0.0, -8.0));
    step(&mut sim, 1.0);
    assert!(dist(&sim) > before, "zoomed out");
    // The cursor still maps onto the ground after zooming.
    aim(&mut sim, Vec3::new(5.0, 0.0, 5.0));
    step(&mut sim, 0.1);
    assert!(planar(vec3(&sim, "cursor")).distance(Vec2::new(5.0, 5.0)) < 0.05);
    assert_no_errors(&sim);
}

#[test]
fn exported_bundle_plays() {
    // Pack the project exactly like `ember-editor export` does and run the
    // game from the bundle alone (scripts, prefabs, scene and audio).
    use ember_runtime::core::pak::{PakAssetSource, PakWriter};
    let dir = project_dir();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let mut pak = PakWriter::new();
    let count = pak
        .add_source(
            &FsAssetSource::new(&dir),
            ember_runtime::export::is_packable,
        )
        .unwrap();
    assert!(count >= 20, "{count} assets");
    let assets: Arc<dyn AssetSource> =
        Arc::new(PakAssetSource::from_bytes(pak.to_bytes()).unwrap());
    for clip in [
        "ambient", "hit", "relight", "wave", "dim", "dawn", "win", "lose",
    ] {
        assert!(assets.exists(&format!("assets/audio/{clip}.wav")), "{clip}");
    }
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.start();
    aim(&mut sim, Vec3::new(3.0, 0.0, 3.0));
    step(&mut sim, 2.0);
    assert_no_errors(&sim);
    assert_eq!(int(&sim, "swarm_count"), 240);
    assert!(sim.state.world.find_by_tag("tower").len() == 4);
}

/// A simple player: hunt the creature nearest the swarm with a gathered
/// swarm, otherwise hover over the weakest lantern to relight/grow it.
fn bot_step(sim: &mut Simulation) {
    let c = planar(vec3(sim, "centroid"));
    let mut cs = creatures(sim);
    cs.sort_by(|a, b| planar(*a).distance(c).total_cmp(&planar(*b).distance(c)));
    if let Some(target) = cs.first() {
        aim(sim, *target);
        sim.state.input.press_mouse(MouseButton::Left);
    } else {
        sim.state.input.release_mouse(MouseButton::Left);
        let towers = tower_positions(sim);
        let lights: Vec<f64> = (0..4)
            .map(|k| float(sim, &format!("tower_light_{k}")))
            .collect();
        let weakest = (0..4)
            .filter(|k| lights[*k] > 0.0)
            .min_by(|a, b| {
                let key =
                    |k: usize| lights[k] * 10.0 + int(sim, &format!("tower_level_{k}")) as f64;
                key(*a).total_cmp(&key(*b))
            })
            .unwrap_or(0);
        aim(sim, towers[weakest]);
    }
    step(sim, 0.25);
}

#[test]
#[ignore = "balance check: plays the full five nights; run with --release --ignored --nocapture"]
fn bot_plays_the_full_game() {
    let mut sim = start();
    let mut last_night = 0;
    let mut seconds = 0.0;
    while !boolean(&sim, "game_over") {
        bot_step(&mut sim);
        seconds += 0.25;
        let night = int(&sim, "night");
        if night != last_night || (seconds % 20.0) < 0.25 {
            last_night = night;
            println!(
                "BOT t={seconds:>5.0}s night {night} {:>5.2}h swarm {:>3} (lost {:>3}, born {:>3}) \
                 shadows {:>2} kills {:>3} waves {:>2} lanterns {} lvl {:?}",
                float(&sim, "clock"),
                int(&sim, "swarm_count"),
                int(&sim, "boids_lost"),
                int(&sim, "boids_born"),
                int(&sim, "creatures_alive"),
                int(&sim, "kills"),
                int(&sim, "waves_spawned"),
                int(&sim, "towers_lit"),
                (0..4)
                    .map(|k| int(&sim, &format!("tower_level_{k}")))
                    .collect::<Vec<_>>()
            );
        }
        assert!(seconds < 700.0, "the game never ended");
    }
    println!(
        "BOT result: {} after {seconds:.0}s, {} kills, {} fireflies left",
        if boolean(&sim, "won") { "WON" } else { "LOST" },
        int(&sim, "kills"),
        int(&sim, "swarm_count")
    );
    assert_no_errors(&sim);
    assert!(
        boolean(&sim, "won"),
        "a hunting player should survive five nights"
    );
}

/// One measured run: `frames` frames with the cursor sweeping a circle and
/// the mouse cycling cruise -> gather -> spread. Returns (ms/frame, average
/// swarm size, script ms/frame, script instructions/frame).
fn measure(sim: &mut Simulation, centre: Vec3, frames: u32) -> (f64, f64, f64, u64) {
    // Warm up (caches, allocations), then measure.
    for _ in 0..30 {
        sim.frame(DT);
    }
    sim.reset_script_stats();
    let mut boids = 0i64;
    let t0 = Instant::now();
    for f in 0..frames {
        let a = f as f32 * 0.01;
        aim(sim, centre + Vec3::new(a.cos() * 4.0, 0.0, a.sin() * 4.0));
        match (f / 120) % 3 {
            1 => sim.state.input.press_mouse(MouseButton::Left),
            2 => {
                sim.state.input.release_mouse(MouseButton::Left);
                sim.state.input.press_mouse(MouseButton::Right);
            }
            _ => sim.state.input.release_mouse(MouseButton::Right),
        }
        sim.frame(DT);
        boids += int(sim, "swarm_count");
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
    sim.state.input.release_mouse(MouseButton::Left);
    sim.state.input.release_mouse(MouseButton::Right);
    let stats = sim.scripts().stats()["scripts/game.spk"];
    (
        ms,
        boids as f64 / f64::from(frames),
        stats.time.as_secs_f64() * 1000.0 / f64::from(frames),
        stats.instructions / u64::from(frames),
    )
}

#[test]
#[ignore = "performance measurement; run with --release --ignored --nocapture"]
fn perf_400_boids_full_wave() {
    let frames: u32 = 600;
    // 1. Scaling: N fireflies flocking through all three modes, plus a full
    //    wave (30 crawlers + 8 brutes) marching on the far side.
    for n in [100, 200, 300, 400] {
        let mut sim = start_with(&[
            ("start_boids", FieldValue::Int(n)),
            ("waves_enabled", FieldValue::Bool(false)),
            ("tower_drain_scale", FieldValue::Float(0.0)),
        ]);
        step(&mut sim, 0.5);
        set(
            &mut sim,
            "spawn_at",
            Value::Vec3(Vec3::new(20.0, 0.0, 16.0)),
        );
        set(&mut sim, "spawn_request", Value::Int(30));
        step(&mut sim, 0.1);
        set(
            &mut sim,
            "spawn_at",
            Value::Vec3(Vec3::new(16.0, 0.0, 20.0)),
        );
        set(&mut sim, "spawn_brute", Value::Bool(true));
        set(&mut sim, "spawn_request", Value::Int(8));
        step(&mut sim, 0.1);
        let creatures = creature_count(&sim);
        // Best of three runs: the machine may be busy with other work.
        let (ms, boids, script_ms, instr) = (0..3)
            .map(|_| measure(&mut sim, Vec3::new(-7.0, 0.0, -7.0), frames / 3))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        assert_no_errors(&sim);
        println!(
            "PERF flocking: {boids:.0} boids, {creatures} creatures, {} entities: {ms:.3} ms/frame \
             (game.spk {script_ms:.3} ms, {instr} instructions/frame)",
            sim.state.world.len()
        );
    }
    // 2. Combat: 400 fireflies fighting the same wave head-on.
    let mut sim = start_with(&[
        ("start_boids", FieldValue::Int(400)),
        ("waves_enabled", FieldValue::Bool(false)),
    ]);
    step(&mut sim, 0.5);
    set(
        &mut sim,
        "spawn_at",
        Value::Vec3(Vec3::new(-3.0, 0.0, 12.0)),
    );
    set(&mut sim, "spawn_request", Value::Int(30));
    step(&mut sim, 0.1);
    set(&mut sim, "spawn_brute", Value::Bool(true));
    set(&mut sim, "spawn_request", Value::Int(8));
    step(&mut sim, 0.1);
    let (ms, boids, script_ms, instr) = measure(&mut sim, Vec3::new(-3.0, 0.0, 12.0), frames);
    assert_no_errors(&sim);
    println!(
        "PERF combat: {boids:.0} boids on average (400 at start, {} left), {} kills: {ms:.3} ms/frame \
         (game.spk {script_ms:.3} ms, {instr} instructions/frame)",
        int(&sim, "swarm_count"),
        int(&sim, "kills")
    );
    let t = Instant::now();
    for _ in 0..100 {
        sim.state.world.update_global_transforms();
    }
    println!(
        "PERF update_global_transforms ({} entities): {:.3} ms",
        sim.state.world.len(),
        t.elapsed().as_secs_f64() * 10.0
    );
}
