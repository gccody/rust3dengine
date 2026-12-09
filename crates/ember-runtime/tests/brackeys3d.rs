//! Plays the Ember port of Brackeys' "3D game in Godot" tutorial
//! (`projects/brackeys3d`, generated from the Godot project by
//! `tools/godot_to_ember.py`) headless: the converted level loads with its
//! linked prefabs, materials, lights and colliders; the ported
//! ProtoController walks, sprints, jumps, looks around with a captured mouse,
//! freeflies through walls, pushes barrels and walks through the doorway
//! the Godot scene opened with an editable-children override; and the
//! benchmark scene flies its camera path and quits.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{EulerRot, Quat, Vec2, Vec3};
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::core::{
    BodyType, EntityId, MeshCollider, MeshColliderShape, MeshRenderer, PointLight, PrefabInstance,
    RigidBody, Transform,
};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn project_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/brackeys3d")
}

fn start_scene(scene: &str) -> Simulation {
    let dir = project_dir();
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

fn start() -> Simulation {
    let mut sim = start_scene("scenes/main.scene.ron");
    sim.step_frames(20, DT);
    sim
}

fn player(sim: &Simulation) -> EntityId {
    let found = sim.state.world.find_by_tag("player");
    assert_eq!(found.len(), 1, "one player");
    found[0]
}

fn named(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity `{name}`"))
}

/// Every entity with a `T`, ascending ids.
fn with<T: Clone + Send + Sync + 'static>(sim: &Simulation) -> Vec<(EntityId, T)> {
    let world = &sim.state.world;
    world
        .entities()
        .into_iter()
        .filter_map(|e| world.get::<T>(e).map(|c| (e, (*c).clone())))
        .collect()
}

fn pos(sim: &Simulation, e: EntityId) -> Vec3 {
    sim.state.world.global_transform(e).translation()
}

fn yaw(sim: &Simulation, e: EntityId) -> f32 {
    let r = sim.state.world.get::<Transform>(e).unwrap().rotation;
    r.to_euler(EulerRot::YXZ).0
}

/// Moves the player (feet) to `at`, facing `yaw_degrees` (0 looks along -Z).
fn place_player(sim: &mut Simulation, at: Vec3, yaw_degrees: f32) {
    let p = player(sim);
    let rotation = Quat::from_rotation_y(yaw_degrees.to_radians());
    sim.state
        .world
        .insert(
            p,
            Transform {
                translation: at,
                rotation,
                ..Transform::default()
            },
        )
        .unwrap();
    // The script keeps its own look angles (like the Godot controller).
    let look = Value::Vec2(Vec2::new(0.0, yaw_degrees.to_radians()));
    sim.state
        .set_script_global(p, "look_rotation", look)
        .unwrap();
    sim.step_frames(2, DT);
}

fn hold(sim: &mut Simulation, keys: &[Key], frames: u32) {
    for k in keys {
        sim.state.input.press_key(*k);
    }
    sim.step_frames(frames, DT);
    for k in keys {
        sim.state.input.release_key(*k);
    }
    sim.step_frames(1, DT);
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

#[test]
fn the_converted_level_loads_complete() {
    let sim = start();
    let world = &sim.state.world;
    let instances = |path: &str| {
        with::<PrefabInstance>(&sim)
            .iter()
            .filter(|(_, i)| i.path == path)
            .count()
    };
    // Counts of main.tscn's instanced scenes.
    assert_eq!(instances("prefabs/floor_stone.prefab.ron"), 36);
    assert_eq!(instances("prefabs/ceiling.prefab.ron"), 30);
    assert_eq!(instances("prefabs/wall.prefab.ron"), 28);
    assert_eq!(instances("prefabs/wall_corner.prefab.ron"), 14);
    assert_eq!(instances("prefabs/chair.prefab.ron"), 10);
    assert_eq!(instances("prefabs/barrel.prefab.ron"), 8);
    assert_eq!(instances("prefabs/torch_mounted.prefab.ron"), 5);
    // Godot's instance names survive as name overrides.
    assert!(world.find_by_name("Wall24").is_some());
    assert!(world.find_by_name("WallDoorway2").is_some());

    // Every torch has its shadowed orange light; barrels are dynamic 1 kg bodies.
    let lights = with::<PointLight>(&sim);
    assert_eq!(lights.len(), 5);
    assert!(
        lights
            .iter()
            .all(|(_, l)| l.cast_shadows && l.range == 15.0)
    );
    let barrels: Vec<_> = with::<RigidBody>(&sim)
        .into_iter()
        .filter(|(_, b)| b.body_type == BodyType::Dynamic)
        .collect();
    assert_eq!(barrels.len(), 8);
    assert!(barrels.iter().all(|(_, b)| b.mass == 1.0));

    // Godot's convex and concave shapes are inline mesh colliders (no
    // collision files), and every one of them became a physics collider.
    let meshes = with::<MeshCollider>(&sim);
    let count = |convex: bool| {
        meshes
            .iter()
            .filter(|(_, m)| match m.shape {
                MeshColliderShape::ConvexPoints { .. } => convex,
                MeshColliderShape::TriangleList { .. } => !convex,
                _ => false,
            })
            .count()
    };
    assert!(count(true) >= 8, "barrels, crates and kegs");
    assert!(count(false) >= 2, "the doorway frames");
    assert_eq!(count(true) + count(false), meshes.len());
    assert!(
        meshes
            .iter()
            .all(|(id, _)| sim.state.physics.has_collider(*id))
    );

    // Models use the converted StandardMaterial3D assets.
    let dungeon = with::<MeshRenderer>(&sim)
        .iter()
        .filter(|(_, m)| {
            m.material_asset.as_deref() == Some("assets/materials/mat_dungeon.material.ron")
        })
        .count();
    assert!(dungeon > 150, "{dungeon} meshes use the dungeon material");

    // The player stands on the floor where Godot put it, facing the doorway.
    let p = player(&sim);
    let at = pos(&sim, p);
    assert!(at.distance(Vec3::new(9.4, 0.0, 25.9)) < 0.05, "{at}");
    assert!((yaw(&sim, p).to_degrees() + 40.0).abs() < 0.1);
    assert_eq!(
        sim.state.script_export(p, "can_sprint"),
        Some(Value::Bool(true)),
        "the instance's exported overrides became script fields"
    );
    assert_clean(&sim);
}

#[test]
fn walks_sprints_and_jumps_like_the_godot_controller() {
    let mut sim = start();
    let p = player(&sim);
    // Walk west along the start room's free lane (z = 24.8), facing -X.
    place_player(&mut sim, Vec3::new(13.0, 0.0, 24.8), 90.0);

    // base_speed 7 m/s, instantly (CharacterBody3D sets the velocity).
    let a = pos(&sim, p);
    hold(&mut sim, &[Key::W], 30);
    let walked = pos(&sim, p) - a;
    assert!(walked.x < -3.3 && walked.x > -3.8, "walked {walked}");
    assert!(walked.z.abs() < 0.05 && walked.y.abs() < 0.02, "{walked}");

    // sprint_speed 10 m/s with Shift.
    place_player(&mut sim, Vec3::new(14.5, 0.0, 24.8), 90.0);
    let a = pos(&sim, p);
    hold(&mut sim, &[Key::Shift, Key::W], 30);
    let sprinted = pos(&sim, p) - a;
    assert!(
        sprinted.x < -4.8 && sprinted.x > -5.3,
        "sprinted {sprinted}"
    );

    // jump_velocity 4.5 m/s under 9.8 m/s² peaks near 1.03 m.
    let ground = pos(&sim, p).y;
    tap(&mut sim, Key::Space);
    let mut peak = ground;
    for _ in 0..90 {
        sim.step_frames(1, DT);
        peak = peak.max(pos(&sim, p).y);
    }
    let height = peak - ground;
    assert!((0.95..1.1).contains(&height), "jumped {height} m");
    assert!((pos(&sim, p).y - ground).abs() < 0.02, "landed again");
    assert_clean(&sim);
}

#[test]
fn mouse_look_needs_a_click_and_escape_releases_it() {
    let mut sim = start();
    let p = player(&sim);
    let head = named(&sim, "Head");
    let before = yaw(&sim, p);

    // Not captured yet: motion is ignored.
    sim.state.input.add_mouse_motion(Vec2::new(100.0, 0.0));
    sim.step_frames(1, DT);
    assert!((yaw(&sim, p) - before).abs() < 1e-5);

    sim.state.input.press_mouse(MouseButton::Left);
    sim.step_frames(1, DT);
    sim.state.input.release_mouse(MouseButton::Left);
    assert!(sim.state.cursor_locked, "clicking captures the mouse");

    // look_speed 0.002 rad per pixel; moving right turns right (yaw down).
    sim.state.input.add_mouse_motion(Vec2::new(100.0, 0.0));
    sim.step_frames(1, DT);
    let turned = yaw(&sim, p) - before;
    assert!((turned + 0.2).abs() < 1e-3, "turned {turned}");

    // Pitch is the head's and stops at 85 degrees.
    sim.state.input.add_mouse_motion(Vec2::new(0.0, -5000.0));
    sim.step_frames(1, DT);
    let pitch = sim
        .state
        .world
        .get::<Transform>(head)
        .unwrap()
        .rotation
        .to_euler(EulerRot::YXZ)
        .1;
    assert!((pitch.to_degrees() - 85.0).abs() < 0.01, "pitch {pitch}");

    tap(&mut sim, Key::Escape);
    assert!(!sim.state.cursor_locked, "Escape releases the mouse");
    assert_clean(&sim);
}

#[test]
fn walls_stop_the_player_and_freefly_passes_through_them() {
    let mut sim = start();
    let p = player(&sim);
    // The start room's west wall stands at x = 6.2 (its collider is 1 m thick).
    place_player(&mut sim, Vec3::new(9.0, 0.0, 24.8), 90.0);
    hold(&mut sim, &[Key::W], 60);
    let x = pos(&sim, p).x;
    assert!(
        (7.0..7.4).contains(&x),
        "stopped by the wall at x = {x} (wall face 6.7, capsule radius 0.4)"
    );

    // ` toggles freefly: no gravity, no collisions, flying where the head looks.
    tap(&mut sim, Key::Grave);
    assert_eq!(
        sim.state.script_global(p, "freeflying"),
        Some(Value::Bool(true))
    );
    hold(&mut sim, &[Key::W], 30);
    let flown = pos(&sim, p);
    assert!(flown.x < 1.0, "flew through the wall to x = {}", flown.x);
    assert!(flown.y.abs() < 0.01, "no gravity while flying");

    tap(&mut sim, Key::Grave);
    assert_eq!(
        sim.state.script_global(p, "freeflying"),
        Some(Value::Bool(false))
    );
    assert_clean(&sim);
}

#[test]
fn the_player_pushes_barrels() {
    let mut sim = start();
    let p = player(&sim);
    // An upright barrel in the storage room, with room to push it north.
    let target = named(&sim, "Barrel4");
    let barrel = pos(&sim, target);
    // Stand 2.5 m south of it and walk north into it.
    place_player(&mut sim, barrel + Vec3::new(0.0, 0.0, 2.5), 0.0);
    hold(&mut sim, &[Key::W], 60);
    let moved = pos(&sim, target) - barrel;
    assert!(
        moved.length() > 0.3,
        "the barrel at {barrel} moved by {moved}"
    );
    assert!(pos(&sim, p).z < barrel.z + 2.0, "the player kept walking");
    assert_clean(&sim);
}

#[test]
fn the_overridden_doorway_is_open() {
    let mut sim = start();
    let p = player(&sim);
    // WallDoorway2 (14.2, 0, 20.5) leads from the start room into the hall;
    // main.tscn swings its door open with an editable-children override.
    place_player(&mut sim, Vec3::new(14.2, 0.0, 23.0), 0.0);
    hold(&mut sim, &[Key::W], 60);
    let z = pos(&sim, p).z;
    assert!(z < 18.0, "walked through the doorway to z = {z}");
    assert_clean(&sim);
}

#[test]
fn the_benchmark_flies_its_path_and_quits() {
    let mut sim = start_scene("scenes/benchmark.scene.ron");
    let bench = named(&sim, "Benchmark");
    sim.state
        .set_script_export(bench, "frames", Value::Int(60))
        .unwrap();
    sim.state
        .set_script_export(bench, "warmup", Value::Int(5))
        .unwrap();
    let start = pos(&sim, bench);
    let mut quit = false;
    for _ in 0..200 {
        sim.step_frames(1, DT);
        if sim.state.quit_requested {
            quit = true;
            break;
        }
    }
    assert!(quit, "the benchmark quits when done");
    assert_eq!(
        sim.state.script_export(bench, "finished"),
        Some(Value::Bool(true))
    );
    assert!(pos(&sim, bench).distance(start) > 1.0, "the camera moved");
    assert!(
        !sim.state.world.is_active(player(&sim)),
        "the player is switched off"
    );
    assert!(
        sim.state
            .log
            .entries()
            .any(|e| e.message.starts_with("BENCH ember frames=60 ")),
        "prints the result"
    );
    assert_clean(&sim);
}
