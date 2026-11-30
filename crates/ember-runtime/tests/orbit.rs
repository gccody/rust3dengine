//! Plays "Seedfall Orbit" (`projects/orbit`) headless through simulated
//! mouse input and checks real outcomes: N-body gravity, the trajectory
//! predictor against the simulated path, rooting and tree growth, burning,
//! the pod budget and level progression.
//!
//! Aims are not hard-coded: [`find_aim`] sweeps launch angles and powers
//! with game time frozen (`time_scale = 0`, so only `on_update` runs and the
//! System script re-predicts every frame) and reads which body the game's
//! own predictor says the pod will reach. Releasing that aim and letting the
//! physics run then checks the predictor against reality.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::scene::SceneFile;
use ember_runtime::core::{EntityId, FieldValue, Tags, Transform, Velocity};
use ember_runtime::render::{game_camera, world_to_screen};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn project_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/orbit")
}

fn assets() -> Arc<dyn AssetSource> {
    Arc::new(FsAssetSource::new(project_dir()))
}

fn manifest() -> ProjectManifest {
    ProjectManifest::load(&project_dir()).unwrap()
}

fn load_scene(path: &str) -> SceneFile {
    SceneFile::from_ron(&assets().read_string(path).unwrap()).unwrap()
}

fn start_scene(scene: &SceneFile) -> Simulation {
    let mut sim =
        Simulation::new(scene, assets(), Audio::silent(), &manifest().simulation).unwrap();
    sim.start();
    sim
}

fn start(path: &str) -> Simulation {
    start_scene(&load_scene(path))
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
    assert!(errs.is_empty(), "script errors: {errs:#?}");
}

fn entity(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity named {name}"))
}

fn system(sim: &Simulation) -> EntityId {
    entity(sim, "System")
}

fn field(sim: &Simulation, name: &str) -> Value {
    sim.state
        .script_export(system(sim), name)
        .unwrap_or_else(|| panic!("System has no field {name}"))
}

fn int(sim: &Simulation, name: &str) -> i64 {
    field(sim, name).as_int().unwrap()
}

fn float(sim: &Simulation, name: &str) -> f64 {
    field(sim, name).as_float().unwrap()
}

fn boolean(sim: &Simulation, name: &str) -> bool {
    field(sim, name).as_bool().unwrap()
}

fn vec3(sim: &Simulation, name: &str) -> Vec3 {
    field(sim, name).as_vec3().unwrap()
}

fn ent(sim: &Simulation, name: &str) -> EntityId {
    EntityId(field(sim, name).as_entity().unwrap())
}

fn body_float(sim: &Simulation, body: EntityId, name: &str) -> f64 {
    sim.state
        .script_export(body, name)
        .and_then(|v| v.as_float())
        .unwrap()
}

fn has_tag(sim: &Simulation, id: EntityId, tag: &str) -> bool {
    sim.state
        .world
        .get::<Tags>(id)
        .is_some_and(|t| t.contains(tag))
}

fn position(sim: &Simulation, id: EntityId) -> Vec3 {
    sim.state.world.get::<Transform>(id).unwrap().translation
}

fn world_position(sim: &Simulation, id: EntityId) -> Vec3 {
    sim.state.world.global_transform(id).translation()
}

fn pods(sim: &Simulation) -> Vec<EntityId> {
    sim.state.world.find_by_tag("pod")
}

/// Pixel of a world point in the game view.
fn pixel(sim: &Simulation, p: Vec3) -> Vec2 {
    world_to_screen(&game_camera(&sim.state.world), p, sim.state.screen_size).unwrap()
}

/// The cursor pixel that aims a launch at `angle_deg` (counter-clockwise
/// from +X seen from above, matching the System's orbit convention) with
/// `power` in 0..1: the slingshot is pulled back the opposite way.
fn aim_pixel(sim: &Simulation, angle_deg: f32, power: f32) -> Vec2 {
    let launcher = ent(sim, "launcher");
    let mut origin = position(sim, launcher);
    origin.y = 0.0;
    // The launcher recoils along its aim; use the System's rest position.
    let a = angle_deg.to_radians();
    let dir = Vec3::new(a.cos(), 0.0, -a.sin());
    let pull = power * float(sim, "max_drag") as f32;
    pixel(sim, origin - dir * pull)
}

/// Freezes game time: frames still run `on_update` (the predictor) but no
/// fixed steps happen, so every probe sees the same moment.
fn freeze(sim: &mut Simulation, frozen: bool) {
    sim.state.time.time_scale = if frozen { 0.0 } else { 1.0 };
}

/// Holds the left button at `px` for one frame and returns the body the
/// predicted path ends on (invalid when it hits nothing).
fn probe(sim: &mut Simulation, px: Vec2) -> EntityId {
    sim.state.input.set_mouse_position(px);
    if !sim.state.input.mouse_down(MouseButton::Left) {
        sim.state.input.press_mouse(MouseButton::Left);
    }
    sim.step_frames(1, DT);
    assert!(boolean(sim, "aiming"), "holding the button aims");
    ent(sim, "pred_hit")
}

/// Searches launch angles and powers (time frozen) for an aim whose
/// predicted path reaches `target`; returns the middle of the widest run of
/// hitting angles at any power (the most forgiving aim). Leaves the button
/// held and time frozen.
fn find_aim(sim: &mut Simulation, target: EntityId) -> Option<Vec2> {
    freeze(sim, true);
    let mut best: Option<(usize, Vec2)> = None;
    let mut power = 0.3f32;
    while power <= 1.0001 {
        let mut run: Vec<f32> = Vec::new();
        let mut angle = 0.0f32;
        while angle < 360.0 + 6.0 {
            let hit = probe(sim, aim_pixel(sim, angle, power)) == target;
            if hit {
                run.push(angle);
            }
            if (!hit || angle >= 360.0) && !run.is_empty() {
                let mid = run[run.len() / 2];
                if best.is_none_or(|(n, _)| run.len() > n) {
                    best = Some((run.len(), aim_pixel(sim, mid, power)));
                }
                run.clear();
            }
            angle += 1.5;
        }
        power += 0.1;
    }
    best.map(|(_, px)| px)
}

/// Aims at `px`, releases (still frozen, so the launch happens at the probed
/// moment) and unfreezes time. Returns the new pod.
fn launch_at(sim: &mut Simulation, px: Vec2) -> EntityId {
    freeze(sim, true);
    let before = int(sim, "launched");
    probe(sim, px);
    sim.state.input.release_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    freeze(sim, false);
    assert_eq!(int(sim, "launched"), before + 1, "release launches a pod");
    *pods(sim).last().expect("a pod was spawned")
}

/// Runs until the pod is no longer flying (or `max_frames` pass).
fn fly(sim: &mut Simulation, pod: EntityId, max_frames: u32) {
    for _ in 0..max_frames {
        if !sim.state.is_alive(pod) || !has_tag(sim, pod, "free") {
            return;
        }
        sim.step_frames(1, DT);
    }
}

fn pod_state(sim: &Simulation, pod: EntityId) -> i64 {
    sim.state
        .script_export(pod, "state")
        .and_then(|v| v.as_int())
        .unwrap_or(-1)
}

fn targets(sim: &Simulation) -> Vec<EntityId> {
    sim.state.world.find_by_tag("target")
}

// ------------------------------------------------------------------ tests

#[test]
fn every_script_compiles_and_every_scene_runs() {
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let diags = runtime.check_all(assets().as_ref());
    assert!(
        diags.is_empty(),
        "{}",
        diags
            .iter()
            .map(|d| d.rendered.clone())
            .collect::<Vec<_>>()
            .join("\n")
    );
    for scene in [
        "scenes/title.scene.ron",
        "scenes/level1.scene.ron",
        "scenes/level2.scene.ron",
        "scenes/level3.scene.ron",
        "scenes/level4.scene.ron",
    ] {
        let mut sim = start(scene);
        sim.step_frames(30, DT);
        assert_no_errors(&sim);
        assert!(
            sim.state.world.find_by_tag("body").len() >= 3,
            "{scene} has a star system"
        );
        assert!(
            sim.state.world.len() > 300,
            "{scene}: the starfield is spawned"
        );
    }
}

#[test]
fn bodies_follow_their_rails_and_moons_follow_planets() {
    let mut sim = start("scenes/level3.scene.ron");
    let tide = entity(&sim, "Tide");
    let hush = entity(&sim, "Hush");
    let r_tide = body_float(&sim, tide, "orbit_radius") as f32;
    let r_hush = body_float(&sim, hush, "orbit_radius") as f32;
    let p0 = position(&sim, tide);
    for _ in 0..5 {
        sim.step_frames(37, DT);
        let pt = position(&sim, tide);
        let ph = position(&sim, hush);
        assert!(
            (pt.length() - r_tide).abs() < 1e-3,
            "planet stays on its rail"
        );
        assert!(
            (ph.distance(pt) - r_hush).abs() < 0.05,
            "moon circles its planet"
        );
    }
    assert!(position(&sim, tide).distance(p0) > 0.5, "the planet moves");
    assert_no_errors(&sim);
}

/// A pod placed on a circular orbit around a lone star keeps its orbit and
/// conserves energy: the System's gravity matches Newton (softened).
#[test]
fn gravity_pulls_pods_and_conserves_energy_in_a_two_body_orbit() {
    // Level 1 with the planets made massless leaves a single attractor.
    let mut scene = load_scene("scenes/level1.scene.ron");
    for name in ["Verdance", "Cinder"] {
        let rec = scene
            .entities
            .iter_mut()
            .find(|e| e.name.as_ref().map(|n| n.0.as_str()) == Some(name))
            .unwrap();
        let script = rec.script.as_mut().unwrap();
        script.fields.insert("mu".into(), FieldValue::Float(0.0));
        script
            .fields
            .insert("orbit_radius".into(), FieldValue::Float(40.0));
    }
    let mut sim = start_scene(&scene);
    let star = entity(&sim, "Sol");
    let mu = body_float(&sim, star, "mu");
    let soft = float(&sim, "softening");
    let r0 = 6.5f64;
    let speed = (mu * r0 * r0 / (r0 * r0 + soft * soft).powf(1.5)).sqrt();

    // Spawn a pod by hand (as `world.instantiate` would).
    let prefab = sim.state.prefab("prefabs/pod.prefab.ron").unwrap().clone();
    let pod = prefab
        .instantiate(
            &mut sim.state.world,
            None,
            Some(Transform::from_translation(Vec3::new(r0 as f32, 0.0, 0.0))),
        )
        .unwrap();
    sim.state
        .world
        .insert(
            pod,
            Velocity {
                linear: Vec3::new(0.0, 0.0, -speed as f32),
                angular: Vec3::ZERO,
            },
        )
        .unwrap();

    let energy = |sim: &Simulation| {
        let p = position(sim, pod).as_dvec3();
        let v = sim.state.physics.linear_velocity(pod).unwrap().as_dvec3();
        0.5 * v.length_squared() - mu / (p.length_squared() + soft * soft).sqrt()
    };
    sim.step_frames(2, DT);
    let e0 = energy(&sim);
    let period = std::f64::consts::TAU * r0 / speed;
    let frames = (period * 3.0 / DT) as u32;
    let mut min_r = f64::MAX;
    let mut max_r = 0.0f64;
    let mut max_drift = 0.0f64;
    for _ in 0..frames {
        sim.step_frames(1, DT);
        let r = f64::from(position(&sim, pod).length());
        min_r = min_r.min(r);
        max_r = max_r.max(r);
        max_drift = max_drift.max(((energy(&sim) - e0) / e0).abs());
    }
    assert!(has_tag(&sim, pod, "free"), "the pod is still in orbit");
    assert!(
        min_r > r0 * 0.97 && max_r < r0 * 1.03,
        "circular orbit holds its radius: {min_r:.3}..{max_r:.3}"
    );
    assert!(
        max_drift < 0.002,
        "energy drift {max_drift:.5} over 3 orbits"
    );
    assert_eq!(sim.state.physics.solver_substeps(), 1, "project setting");

    // A pod released at rest falls straight toward the star at ~mu/r^2.
    let r1 = 14.0f32;
    let still = prefab
        .instantiate(
            &mut sim.state.world,
            None,
            Some(Transform::from_translation(Vec3::new(0.0, 0.0, -r1))),
        )
        .unwrap();
    sim.step_frames(11, DT);
    let v = sim.state.physics.linear_velocity(still).unwrap();
    let expected = (mu as f32 / (r1 * r1)) * (10.0 * DT as f32);
    assert!(
        v.normalize().dot(Vec3::Z) > 0.999,
        "pulled toward the star: {v}"
    );
    assert!(
        (v.length() - expected).abs() < 0.05 * expected,
        "speed {} vs {expected}",
        v.length()
    );
    assert_no_errors(&sim);
}

#[test]
fn predicted_trajectory_matches_the_simulated_path() {
    let mut sim = start("scenes/level2.scene.ron");
    sim.step_frames(20, DT);
    let jove = entity(&sim, "Jove");
    // A shot that swings past the gas giant (strong, changing gravity).
    let aim = find_aim(&mut sim, jove).expect("some aim reaches Jove");
    let pod = launch_at(&mut sim, aim);
    let launch_step = int(&sim, "last_launch_step");
    let sample_step = int(&sim, "pred_sample_step");
    let predicted = vec3(&sim, "last_pred_sample");
    while int(&sim, "step_count") < launch_step + sample_step {
        assert!(sim.state.is_alive(pod) && has_tag(&sim, pod, "free"));
        sim.step_frames(1, DT);
    }
    let actual = position(&sim, pod);
    let travelled = actual.distance(Vec3::new(0.0, 0.0, 27.0));
    let err = actual.distance(predicted);
    eprintln!("prediction error after {sample_step} steps ({travelled:.1} units flown): {err:.5}");
    assert!(travelled > 5.0, "the pod flew {travelled}");
    assert!(
        err < 0.05,
        "prediction error {err} after {sample_step} steps: predicted {predicted}, actual {actual}"
    );
    assert_no_errors(&sim);
}

#[test]
fn a_predicted_aim_seeds_the_target_and_grows_a_tree_attached_to_it() {
    let mut sim = start("scenes/level1.scene.ron");
    sim.step_frames(10, DT);
    let verdance = entity(&sim, "Verdance");
    let aim = find_aim(&mut sim, verdance).expect("an aim reaches Verdance");
    let pod = launch_at(&mut sim, aim);
    assert_eq!(int(&sim, "pods"), 4, "a pod was spent");
    fly(&mut sim, pod, 60 * 20);
    assert_eq!(pod_state(&sim, pod), 1, "the pod rooted");
    assert!(has_tag(&sim, verdance, "seeded"));
    assert_eq!(
        sim.state.world.parent(pod),
        Some(verdance),
        "attached to the planet"
    );
    // Rooted on the surface, +Y along the surface normal.
    let planet_r = sim.state.world.get::<Transform>(verdance).unwrap().scale.x * 0.5;
    let rel = world_position(&sim, pod) - world_position(&sim, verdance);
    assert!(
        (rel.length() - planet_r).abs() < 0.1 * planet_r,
        "on the surface"
    );
    let up = sim
        .state
        .world
        .global_transform(pod)
        .to_transform()
        .rotation
        * Vec3::Y;
    assert!(
        up.dot(rel.normalize()) > 0.99,
        "aligned with the surface normal"
    );

    // Grow for a few seconds.
    sim.step_frames(60 * 6, DT);
    let grown = sim.state.script_export(pod, "grown").unwrap();
    assert_eq!(grown, Value::Bool(true), "the tree finished growing");
    let tree: Vec<EntityId> = sim.state.world.descendants(pod);
    let branches = tree
        .iter()
        .filter(|id| sim.state.world.name(**id) == "Branch")
        .count();
    let leaves = tree
        .iter()
        .filter(|id| sim.state.world.name(**id) == "Leaf")
        .count();
    assert!(branches >= 15, "{branches} branches");
    assert!(leaves >= 8, "{leaves} leaves");
    assert!(
        sim.state.world.descendants(verdance).len() > branches + leaves,
        "the whole tree is in the planet's hierarchy"
    );
    // The tree rides along: a leaf keeps its offset from the planet centre
    // in the planet's (spinning) frame while its world position changes.
    let leaf = *tree
        .iter()
        .find(|id| sim.state.world.name(**id) == "Leaf")
        .unwrap();
    let before = world_position(&sim, leaf);
    let d_before = before.distance(world_position(&sim, verdance));
    sim.step_frames(60, DT);
    let after = world_position(&sim, leaf);
    assert!(
        after.distance(before) > 0.1,
        "the tree moves with its world"
    );
    assert!(
        (after.distance(world_position(&sim, verdance)) - d_before).abs() < 1e-3,
        "rigidly attached"
    );
    assert_eq!(int(&sim, "seeded"), 1);
    assert_no_errors(&sim);
}

#[test]
fn the_star_burns_pods() {
    let mut sim = start("scenes/level1.scene.ron");
    sim.step_frames(5, DT);
    let sol = entity(&sim, "Sol");
    let aim = find_aim(&mut sim, sol).expect("an aim reaches the star");
    let pod = launch_at(&mut sim, aim);
    fly(&mut sim, pod, 60 * 10);
    assert_eq!(pod_state(&sim, pod), 2, "the pod is burning");
    let seed = sim.state.world.children(pod)[0];
    sim.step_frames(10, DT);
    let glow = sim
        .state
        .world
        .get::<ember_runtime::core::MeshRenderer>(seed)
        .unwrap()
        .material
        .emissive;
    assert!(glow.x > 5.0, "emissive flash {glow}");
    sim.step_frames(60, DT);
    assert!(!sim.state.world.contains(pod), "burnt up");
    assert_eq!(int(&sim, "burned"), 1);
    assert_eq!(int(&sim, "seeded"), 0);
    assert_no_errors(&sim);
}

#[test]
fn running_out_of_pods_loses_and_r_restarts() {
    let mut scene = load_scene("scenes/level1.scene.ron");
    let rec = scene
        .entities
        .iter_mut()
        .find(|e| e.name.as_ref().map(|n| n.0.as_str()) == Some("System"))
        .unwrap();
    rec.script
        .as_mut()
        .unwrap()
        .fields
        .insert("pods".into(), FieldValue::Int(2));
    let mut sim = start_scene(&scene);
    sim.step_frames(5, DT);
    let sol = entity(&sim, "Sol");
    for _ in 0..2 {
        assert!(!boolean(&sim, "lost"));
        let aim = find_aim(&mut sim, sol).unwrap();
        let pod = launch_at(&mut sim, aim);
        fly(&mut sim, pod, 60 * 10);
        sim.step_frames(60, DT);
    }
    assert_eq!(int(&sim, "pods"), 0);
    assert!(boolean(&sim, "lost"), "no pods and no seeded worlds: lost");
    assert!(!boolean(&sim, "won"));
    // Clicking does nothing without pods.
    sim.state.input.press_mouse(MouseButton::Left);
    sim.step_frames(2, DT);
    sim.state.input.release_mouse(MouseButton::Left);
    sim.step_frames(2, DT);
    assert_eq!(int(&sim, "launched"), 2);
    // R reloads the level with a fresh budget (from the scene file: 5).
    sim.state.input.press_key(Key::R);
    sim.step_frames(1, DT);
    sim.state.input.release_key(Key::R);
    sim.step_frames(1, DT);
    assert_eq!(sim.scene_name(), "First Light");
    assert_eq!(int(&sim, "pods"), 5);
    assert!(!boolean(&sim, "lost"));
    assert_no_errors(&sim);
}

#[test]
fn title_screen_opens_a_level() {
    let mut sim = start("scenes/title.scene.ron");
    sim.step_frames(10, DT);
    assert!(!boolean(&sim, "playable"));
    sim.state.input.press_key(Key::Digit3);
    sim.step_frames(1, DT);
    sim.state.input.release_key(Key::Digit3);
    sim.step_frames(1, DT);
    assert_eq!(sim.scene_name(), "Lunar Waltz");
    assert_eq!(int(&sim, "level_number"), 3);
    assert_no_errors(&sim);
}

/// Seeds every world of every system with predictor-found aims and checks
/// the win screen loads the next system, all the way back to the title.
#[test]
fn every_system_can_be_completed_and_advances_to_the_next() {
    let mut sim = start("scenes/level1.scene.ron");
    let expected = [
        "First Light",
        "Gas Giant Gambit",
        "Lunar Waltz",
        "Figure Eight",
    ];
    for (i, name) in expected.iter().enumerate() {
        assert_eq!(sim.scene_name(), *name);
        sim.step_frames(5, DT);
        let budget = int(&sim, "pods");
        let mut attempts = 0;
        while !boolean(&sim, "won") {
            attempts += 1;
            assert!(attempts <= budget, "{name}: out of pods");
            let open: Vec<EntityId> = targets(&sim)
                .into_iter()
                .filter(|t| !has_tag(&sim, *t, "seeded"))
                .collect();
            let aim = open
                .iter()
                .find_map(|t| find_aim(&mut sim, *t))
                .unwrap_or_else(|| panic!("{name}: no aim reaches any open world"));
            let pod = launch_at(&mut sim, aim);
            fly(&mut sim, pod, 60 * 30);
            sim.step_frames(2, DT);
        }
        eprintln!("{name}: won with {attempts} of {budget} pods");
        assert!(!boolean(&sim, "lost"));
        assert_eq!(int(&sim, "seeded"), int(&sim, "targets"));
        // The win screen advances on its own after a few seconds.
        sim.step_frames(60 * 6, DT);
        assert_no_errors(&sim);
        if i + 1 < expected.len() {
            assert_eq!(sim.scene_name(), expected[i + 1], "advanced after {name}");
        } else {
            assert_eq!(
                sim.scene_name(),
                "Title",
                "the last system returns to the title"
            );
        }
    }
}

/// Performance probe (run with `cargo test --release -p ember-runtime --test
/// orbit -- --ignored --nocapture`): ms per frame for the trajectory
/// prediction and for N-body gravity on many debris bodies.
#[test]
#[ignore]
fn perf_prediction_and_nbody() {
    fn ms_per_frame(sim: &mut Simulation, frames: u32) -> f64 {
        let t = Instant::now();
        sim.step_frames(frames, DT);
        t.elapsed().as_secs_f64() * 1000.0 / f64::from(frames)
    }
    for debris in [0i64, 100, 400, 1000] {
        let mut scene = load_scene("scenes/level2.scene.ron");
        let rec = scene
            .entities
            .iter_mut()
            .find(|e| e.name.as_ref().map(|n| n.0.as_str()) == Some("System"))
            .unwrap();
        let fields = &mut rec.script.as_mut().unwrap().fields;
        fields.insert("debris_count".into(), FieldValue::Int(debris));
        fields.insert("debris_inner".into(), FieldValue::Float(30.0));
        fields.insert("debris_outer".into(), FieldValue::Float(60.0));
        fields.insert("lost_radius".into(), FieldValue::Float(500.0));
        let mut sim = start_scene(&scene);
        sim.step_frames(10, DT);
        let idle = ms_per_frame(&mut sim, 120);
        // Aim (prediction every frame) without releasing.
        let px = aim_pixel(&sim, 80.0, 0.6);
        sim.state.input.set_mouse_position(px);
        sim.state.input.press_mouse(MouseButton::Left);
        sim.step_frames(1, DT);
        let steps = int(&sim, "pred_steps_used");
        let aiming = ms_per_frame(&mut sim, 120);
        eprintln!(
            "debris {debris:>5} | free bodies {:>5} | idle {idle:7.3} ms/frame | aiming {aiming:7.3} ms/frame | prediction ~{:6.3} ms for {steps} steps x {} attractors",
            int(&sim, "free_bodies"),
            aiming - idle,
            sim.state.world.find_by_tag("body").len()
        );
        assert_no_errors(&sim);
    }
}
