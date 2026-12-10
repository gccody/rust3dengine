//! Plays the Ember port of Godot's TPS demo (`projects/tps_demo`) headless:
//! the level spawns the player and the red robots, the player's autopilot
//! walks (root motion through the blend spaces), jumps, lands, aims and
//! fires bullets, the robots notice it, turn, walk and shoot their lasers,
//! and bullets destroy robots, which the level brings back.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::{EntityId, MeshRenderer, Tags, Transform};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn start_scene(scene: &str) -> Simulation {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/tps_demo");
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

fn int(sim: &Simulation, e: EntityId, name: &str) -> i64 {
    match sim.state.script_export(e, name) {
        Some(Value::Int(v)) => v,
        other => panic!("`{name}` is {other:?}"),
    }
}

fn problems(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| matches!(e.level, LogLevel::Error | LogLevel::Warn))
        .map(|e| format!("{:?} [{}] {}", e.level, e.source, e.message))
        .collect()
}

/// The level with the player on autopilot (or standing still).
fn level(autopilot: bool) -> (Simulation, EntityId) {
    let mut sim = start_scene("scenes/level.scene.ron");
    sim.step_frames(1, DT);
    let players = tagged(&sim, "player");
    assert_eq!(players.len(), 1, "one player");
    let player = players[0];
    sim.state
        .set_script_export(player, "autopilot", Value::Bool(autopilot))
        .unwrap();
    (sim, player)
}

/// The first entity named `name` below `root`.
fn under(sim: &Simulation, root: EntityId, name: &str) -> EntityId {
    let w = &sim.state.world;
    let mut stack = vec![root];
    while let Some(e) = stack.pop() {
        if w.name(e) == name {
            return e;
        }
        stack.extend(w.children(e));
    }
    panic!("no {name} under {root:?}")
}

fn named(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity `{name}`"))
}

fn boolean(sim: &Simulation, e: EntityId, name: &str) -> bool {
    match sim.state.script_export(e, name) {
        Some(Value::Bool(v)) => v,
        other => panic!("`{name}` is {other:?}"),
    }
}

/// Moves the player `distance` m in front of `robot` (whose front is +Z),
/// `degrees` off its axis, and returns the robot's front.
fn face_robot(
    sim: &mut Simulation,
    player: EntityId,
    robot: EntityId,
    distance: f32,
    degrees: f32,
) -> Vec3 {
    let (_, r, t) = sim
        .state
        .world
        .global_transform(robot)
        .0
        .to_scale_rotation_translation();
    let front = r * Vec3::Z;
    let off = Quat::from_rotation_y(degrees.to_radians()) * front;
    let mut transform = sim.state.world.get_mut::<Transform>(player).unwrap();
    transform.translation = t + off * distance + Vec3::Y * 0.1;
    front
}

#[test]
fn the_player_walks_jumps_lands_and_shoots() {
    let (mut sim, player) = level(true);
    assert_eq!(
        tagged(&sim, "robot").len(),
        4,
        "a robot at every spawn point"
    );
    let start = position(&sim, player);
    let camera = under(&sim, player, "PlayerCamera");
    // Forward walks away from the camera, which follows behind and above.
    sim.step_frames(60, DT);
    let from = position(&sim, player);
    sim.step_frames(60, DT);
    let walked = (position(&sim, player) - from).with_y(0.0);
    let eye = sim.state.world.global_transform(camera);
    let view = eye.0.transform_vector3(Vec3::NEG_Z).normalize();
    let pivot = position(&sim, under(&sim, player, "CameraBase"));
    let behind = (pivot - eye.translation()).normalize();
    assert!(walked.length() > 0.5, "walked {walked}");
    assert!(
        walked.normalize().dot(view.with_y(0.0).normalize()) > 0.8,
        "walked {walked} while the camera looks along {view}"
    );
    assert!(
        behind.dot(view) > 0.9,
        "the camera does not look at its pivot: {behind} vs {view}"
    );
    assert!(view.y < -0.2, "the camera looks down on the player: {view}");
    let mut lowest = start.y;
    let mut shortest_arm = f32::MAX;
    for _ in 0..22 * 60 {
        sim.step_frames(1, DT);
        lowest = lowest.min(position(&sim, player).y);
        let arm = sim
            .state
            .world
            .get::<Transform>(camera)
            .unwrap()
            .translation
            .z;
        shortest_arm = shortest_arm.min(arm);
    }
    // Aiming against a crate (about 19 s in) the arm reaches into it; like
    // Godot's spring arm it ignores what it starts inside.
    assert!(
        shortest_arm > 1.0,
        "the camera was pulled in to {shortest_arm}"
    );
    let p = position(&sim, player);
    assert!(problems(&sim).is_empty(), "{:#?}", problems(&sim));
    // Root motion carried the capsule: the walk covers metres, not centimetres.
    assert!(
        p.distance(start) > 3.0,
        "the player stayed at {p} (start {start})"
    );
    assert!(
        lowest > start.y - 5.0,
        "the player fell through to {lowest}"
    );
    assert!(int(&sim, player, "jumps") >= 2);
    assert!(int(&sim, player, "landings") >= 2);
    assert!(int(&sim, player, "shots") >= 4);
    assert_eq!(int(&sim, player, "respawns"), 0);
}

#[test]
fn bullets_destroy_a_robot_and_the_level_brings_it_back() {
    let (mut sim, player) = level(true);
    let robot = tagged(&sim, "robot")[0];
    face_robot(&mut sim, player, robot, 9.0, 0.0);
    let level = named(&sim, "Level");
    let mut destroyed_at = None;
    for s in 0..40 {
        sim.step_frames(60, DT);
        if destroyed_at.is_none() && int(&sim, level, "robots_destroyed") > 0 {
            destroyed_at = Some(s);
        }
    }
    assert!(problems(&sim).is_empty(), "{:#?}", problems(&sim));
    let destroyed_at = destroyed_at.expect("the player destroyed a robot");
    assert!(destroyed_at < 15, "it took {destroyed_at} s");
    assert!(int(&sim, player, "shots") >= 5);
    // Fifteen seconds later a new robot stands at the spawn point.
    assert!(int(&sim, level, "robots_spawned") >= 5);
}

#[test]
fn robots_turn_aim_and_shoot_the_player() {
    let (mut sim, player) = level(false);
    let robot = tagged(&sim, "robot")[0];
    // Off to the robot's side: it has to turn before it can aim.
    let front = face_robot(&mut sim, player, robot, 8.0, 40.0);
    let laser = under(&sim, robot, "RayMesh");
    let mut state_seen = [false; 4];
    let mut beam_seen = false;
    for _ in 0..25 * 60 {
        sim.step_frames(1, DT);
        let state = int(&sim, robot, "state");
        state_seen[state.clamp(0, 3) as usize] = true;
        beam_seen |= sim
            .state
            .world
            .get::<MeshRenderer>(laser)
            .is_some_and(|m| m.visible);
        if int(&sim, player, "laser_hits") > 0 {
            break;
        }
    }
    assert!(problems(&sim).is_empty(), "{:#?}", problems(&sim));
    assert!(
        state_seen[1] && state_seen[2] && state_seen[3],
        "{state_seen:?}"
    );
    assert!(int(&sim, robot, "shots_fired") >= 1);
    assert!(beam_seen, "the laser beam showed");
    assert_eq!(int(&sim, player, "laser_hits"), 1);
    assert!(!boolean(&sim, robot, "dead"));
    // It turned towards the player.
    let (_, r, t) = sim
        .state
        .world
        .global_transform(robot)
        .0
        .to_scale_rotation_translation();
    let to_player = (position(&sim, player) - t).with_y(0.0).normalize();
    assert!(
        (r * Vec3::Z).dot(to_player) > 0.95,
        "faces {} not {to_player}",
        r * Vec3::Z
    );
    assert!(front.dot(to_player) < 0.9);
}

/// The level's larger meshes draw through the levels of detail their models' import
/// settings generate (`tools/make_scene.py` computes the node indices): level `k` of a
/// mesh is its node's generated `<name>_LOD<k>` sibling in the engine's own layout.
#[test]
fn level_meshes_use_their_generated_levels_of_detail() {
    use ember_runtime::asset_import::{ModelDetail, parse_model};
    use ember_runtime::core::scene::SceneFile;
    use ember_runtime::core::{Lod, MeshSource};
    use std::collections::BTreeMap;
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/tps_demo");
    let assets = FsAssetSource::new(&dir);
    let text = std::fs::read_to_string(dir.join("scenes/level.scene.ron")).unwrap();
    let world = SceneFile::from_ron(&text).unwrap().to_world().unwrap();
    let mut layouts = BTreeMap::new();
    let mut count = 0;
    for e in world.entities() {
        let Some(lod) = world.get::<Lod>(e) else {
            continue;
        };
        let renderer = world.get::<MeshRenderer>(e).unwrap();
        let MeshSource::Gltf { path, node } = &renderer.mesh else {
            panic!("{e}: not a model mesh");
        };
        let layout = layouts.entry(path.clone()).or_insert_with(|| {
            parse_model(&assets, path, ModelDetail::Layout)
                .unwrap()
                .scene
                .nodes
        });
        let lod0 = &layout[*node];
        assert_eq!(lod.levels.len(), 2, "{e}");
        for (k, level) in lod.levels.iter().enumerate() {
            let MeshSource::Gltf { path: p, node: n } = &level.mesh else {
                panic!("{e}: level {k} is not a model mesh");
            };
            assert_eq!(p, path);
            let generated = &layout[*n];
            assert_eq!(generated.name, format!("{}_LOD{}", lod0.name, k + 1), "{e}");
            assert_eq!(generated.parent, lod0.parent, "{e}");
            assert!(generated.mesh.is_some(), "{e}");
        }
        count += 1;
    }
    assert!(count > 400, "{count} meshes with levels of detail");
}

/// How far the simplifier gets on the level's heavy meshes (the import settings' two
/// levels at half the triangles each): triangles of the meshes of at least 1,000
/// triangles at each level, and how many stall above the target. Run with `cargo test
/// --release -p ember-runtime --test tps_demo -- --ignored --nocapture lod_triangle_report`.
#[test]
#[ignore = "report"]
#[allow(clippy::print_stdout)]
fn lod_triangle_report() {
    use ember_runtime::renderer::gltf_import::{ParseOptions, parse_gltf_with_options};
    use ember_runtime::renderer::mesh_process::{optimize, simplify_chain};
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/tps_demo");
    let mut totals = [0usize; 3];
    let mut stalled = [0usize; 2];
    let mut meshes = 0;
    for model in ["core", "structure", "props"] {
        let bytes = std::fs::read(dir.join(format!("assets/models/{model}.glb"))).unwrap();
        let scene = parse_gltf_with_options(
            &bytes,
            &|_| None,
            ParseOptions {
                decode_textures: false,
                ..ParseOptions::default()
            },
        )
        .unwrap();
        for prims in &scene.meshes {
            let tris: usize = prims.iter().map(|p| p.mesh.triangle_count()).sum();
            if tris < 1000 {
                continue;
            }
            meshes += 1;
            totals[0] += tris;
            let mut levels = [0usize; 2];
            for p in prims {
                let mut mesh = p.mesh.clone();
                optimize(&mut mesh);
                let chain = simplify_chain(&mesh, 2, 0.5, &|_| {});
                for (k, level) in chain.iter().enumerate() {
                    levels[k] += level.triangle_count();
                }
            }
            totals[1] += levels[0];
            totals[2] += levels[1];
            if levels[0] * 10 > tris * 6 {
                stalled[0] += 1;
            }
            if levels[1] * 10 > tris * 3 {
                stalled[1] += 1;
            }
        }
    }
    println!(
        "{meshes} meshes of >= 1000 triangles: LOD0 {} LOD1 {} ({:.0}%) LOD2 {} ({:.0}%); above 60% at LOD1: {}, above 30% at LOD2: {}",
        totals[0],
        totals[1],
        100.0 * totals[1] as f64 / totals[0] as f64,
        totals[2],
        100.0 * totals[2] as f64 / totals[0] as f64,
        stalled[0],
        stalled[1]
    );
}
