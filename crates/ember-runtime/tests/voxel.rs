//! Plays Strata (projects/voxel), the endless block world built on
//! generated meshes, headless: chunks stream in around the player nearest
//! first (meshed through `set_mesh_data`, colliders only near the player),
//! the player walks, breaks and places blocks, runs far enough that the
//! floating origin moves and the chunks behind it are recycled, teleports
//! billions of blocks out and lands there, and its edits and position
//! survive a restart.
//!
//! `cargo test --release -p ember-runtime --test voxel -- --ignored
//! --nocapture` measures the streaming cost per frame while flying fast.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::project::{ProjectManifest, SimulationSettings};
use ember_runtime::core::save::{MemorySaveBackend, SaveBackend, StoreKind};
use ember_runtime::core::{
    EntityId, FieldValue, MeshCollider, MeshColliderShape, MeshRenderer, MeshSource, Script,
};
use ember_runtime::spark::Value;
use ember_runtime::testing::{TestSelection, run_tests};
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;
/// `view_distance` of scripts/terrain.spk.
const VIEW: i64 = 10;

fn voxel_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/voxel")
}

/// The game, with export overrides `(entity, field, value)` applied before
/// it starts and saves kept in `saves`.
fn start_with(
    overrides: &[(&str, &str, FieldValue)],
    saves: Option<&MemorySaveBackend>,
) -> Simulation {
    let dir = voxel_dir();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    for (name, field, value) in overrides {
        let e = id(&sim, name);
        let mut script = sim.state.world.get_mut::<Script>(e).unwrap();
        script.fields.insert((*field).to_string(), value.clone());
    }
    if let Some(saves) = saves {
        sim.set_save_backend(Arc::new(saves.clone()));
    }
    sim.start();
    sim
}

fn start() -> Simulation {
    start_with(&[], None)
}

fn id(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity named {name}"))
}

fn field(sim: &Simulation, e: EntityId, name: &str) -> Value {
    sim.state
        .script_export(e, name)
        .unwrap_or_else(|| panic!("entity {e} has no field {name}"))
}

fn int(sim: &Simulation, e: EntityId, name: &str) -> i64 {
    field(sim, e, name).as_int().unwrap()
}

fn boolean(sim: &Simulation, e: EntityId, name: &str) -> bool {
    field(sim, e, name).as_bool().unwrap()
}

fn call(sim: &mut Simulation, e: EntityId, function: &str, args: &[Value]) -> Value {
    sim.call_script_function(e, function, args)
        .unwrap_or_else(|err| panic!("{function}: {err}"))
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect()
}

fn assert_clean(sim: &Simulation) {
    let errors = errors(sim);
    assert!(errors.is_empty(), "{errors:#?}");
}

/// Steps until the player stands on streamed-in ground.
fn land(sim: &mut Simulation) {
    let world = id(sim, "World");
    let player = id(sim, "Player");
    for _ in 0..900 {
        sim.step_frames(1, DT);
        if boolean(sim, world, "ready") && boolean(sim, player, "spawned") {
            break;
        }
    }
    assert!(boolean(sim, world, "ready"), "the world never got ready");
    assert!(boolean(sim, player, "spawned"), "the player never landed");
    // Let the player settle on the ground.
    sim.step_frames(30, DT);
    assert_clean(sim);
}

/// Steps until every chunk in view is meshed.
fn settle(sim: &mut Simulation) {
    let world = id(sim, "World");
    for _ in 0..900 {
        if !boolean(sim, world, "streaming") {
            return;
        }
        sim.step_frames(1, DT);
    }
    panic!("the view never finished streaming");
}

fn click(sim: &mut Simulation, button: MouseButton) {
    sim.state.input.press_mouse(button);
    sim.step_frames(1, DT);
    sim.state.input.release_mouse(button);
    sim.step_frames(1, DT);
}

fn tap(sim: &mut Simulation, key: Key) {
    sim.state.input.press_key(key);
    sim.step_frames(1, DT);
    sim.state.input.release_key(key);
    sim.step_frames(1, DT);
}

/// The world origin (block coordinates of the engine's zero).
fn origin(sim: &Simulation) -> [i64; 2] {
    let world = id(sim, "World");
    [int(sim, world, "origin_x"), int(sim, world, "origin_z")]
}

/// The world block column (origin + engine position) the player stands
/// in, and its engine position.
fn player_column(sim: &Simulation) -> ([i64; 2], Vec3) {
    let player = id(sim, "Player");
    let p = sim.state.world.global_transform(player).translation();
    let [ox, oz] = origin(sim);
    ([ox + p.x.floor() as i64, oz + p.z.floor() as i64], p)
}

/// The block under the player's crosshair (world coordinates), if any.
fn target(sim: &Simulation, player: EntityId) -> Option<[i64; 3]> {
    if !boolean(sim, player, "has_target") {
        return None;
    }
    Some([
        int(sim, player, "target_x"),
        int(sim, player, "target_y"),
        int(sim, player, "target_z"),
    ])
}

/// The entity drawing chunk (cx, cz), if it is meshed.
fn chunk(sim: &mut Simulation, cx: i64, cz: i64) -> Option<EntityId> {
    let world = id(sim, "World");
    let e = call(
        sim,
        world,
        "chunk_entity",
        &[Value::Int(cx), Value::Int(cz)],
    )
    .as_entity()
    .unwrap();
    (e != 0).then_some(EntityId(e))
}

fn block(sim: &mut Simulation, [x, y, z]: [i64; 3]) -> i64 {
    let world = id(sim, "World");
    let args = [Value::Int(x), Value::Int(y), Value::Int(z)];
    call(sim, world, "block", &args).as_int().unwrap()
}

/// Visible generated chunk meshes in the world (freed chunks have none).
fn drawn_chunks(sim: &Simulation) -> i64 {
    sim.state
        .world
        .ecs()
        .query::<&MeshRenderer>()
        .iter()
        .filter(|mr| mr.visible && matches!(mr.mesh, MeshSource::Generated(_)))
        .count() as i64
}

/// Chunks within `VIEW` of the centre.
fn view_chunks() -> i64 {
    let mut n = 0;
    for dz in -VIEW..=VIEW {
        for dx in -VIEW..=VIEW {
            if dx * dx + dz * dz <= VIEW * VIEW {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn every_script_compiles_and_its_tests_pass() {
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(voxel_dir()));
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
    // Nor warnings: the player and the editor console show them.
    for path in assets.list() {
        if !path.ends_with(".spk") {
            continue;
        }
        let source = String::from_utf8(assets.read(&path).unwrap()).unwrap();
        let (module, diags) = runtime.lint_in(assets.as_ref(), &path, &source);
        assert!(module.is_some(), "{path} compiles");
        assert!(
            diags.is_empty(),
            "{path}: {}",
            diags
                .iter()
                .map(|d| d.rendered.clone())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    let report = run_tests(
        assets,
        &SimulationSettings::default(),
        &TestSelection::default(),
    );
    assert!(report.ok() && report.passed >= 7, "{report:#?}");
    assert!(
        report
            .results
            .iter()
            .any(|r| r.case.name == "a chunk meshes, and edits rebuild it"),
        "{report:#?}"
    );
}

#[test]
fn the_world_streams_in_around_the_player() {
    let mut sim = start();
    land(&mut sim);
    let world = id(&sim, "World");
    settle(&mut sim);
    assert_eq!(int(&sim, world, "meshed_chunks"), view_chunks());
    let loaded = int(&sim, world, "loaded_chunks");
    assert!(
        loaded > view_chunks() && loaded <= view_chunks() + 8 * (VIEW + 1),
        "{loaded} chunks loaded: the view and the ring of neighbours around it"
    );
    assert_eq!(int(&sim, world, "chunk_entities"), loaded);
    assert_eq!(drawn_chunks(&sim), view_chunks());

    // Every chunk in view is a generated mesh with the block material; only
    // the 5 x 5 around the player's chunk collide (the 3 x 3 at once, the
    // ring around it built ahead), with the drawn mesh.
    let (cx, cz) = (int(&sim, world, "center_x"), int(&sim, world, "center_z"));
    let mut total = 0;
    let mut colliders = 0;
    for dz in -VIEW..=VIEW {
        for dx in -VIEW..=VIEW {
            if dx * dx + dz * dz > VIEW * VIEW {
                continue;
            }
            let e = chunk(&mut sim, cx + dx, cz + dz).expect("a meshed chunk");
            assert_eq!(
                sim.state.world.name(e),
                format!("Chunk {},{}", cx + dx, cz + dz)
            );
            let mr = sim.state.world.get::<MeshRenderer>(e).unwrap();
            let MeshSource::Generated(mesh) = &mr.mesh else {
                panic!("chunk {dx},{dz} is not a generated mesh");
            };
            assert!(mesh.validate().is_ok());
            assert_eq!(mesh.uvs.len(), mesh.positions.len());
            assert_eq!(mesh.colors.len(), mesh.positions.len());
            total += mesh.triangle_count() as i64;
            assert_eq!(
                mr.material_asset.as_deref(),
                Some("assets/materials/blocks.material.ron")
            );
            let collider = sim.state.world.get::<MeshCollider>(e);
            if dx.abs() <= 2 && dz.abs() <= 2 {
                let collider = collider.expect("chunks next to the player collide");
                assert!(
                    matches!(&collider.shape, MeshColliderShape::TriMesh { mesh } if *mesh == mr.mesh),
                    "chunk {dx},{dz}: the collider uses the drawn mesh"
                );
                colliders += 1;
            } else {
                assert!(collider.is_none(), "chunk {dx},{dz} is only drawn");
            }
        }
    }
    assert_eq!(colliders, 25);
    assert_eq!(int(&sim, world, "collider_chunks"), 25);
    assert_eq!(total, int(&sim, world, "triangles"));
    assert!(
        (100_000..5_000_000).contains(&total),
        "{total} triangles in view"
    );
    assert_clean(&sim);
}

#[test]
fn the_player_walks_breaks_and_places_blocks() {
    let mut sim = start();
    land(&mut sim);
    let world = id(&sim, "World");
    let player = id(&sim, "Player");
    let (start_col, start_pos) = player_column(&sim);
    assert!(start_pos.y > 2.0, "stands on the terrain: {start_pos}");

    // Walk forward for a second, jumping up the one-block steps of the hills.
    sim.state.input.press_key(Key::W);
    sim.state.input.press_key(Key::Space);
    sim.step_frames(60, DT);
    sim.state.input.release_key(Key::W);
    sim.state.input.release_key(Key::Space);
    sim.step_frames(90, DT);
    let (col, walked) = player_column(&sim);
    let moved = Vec2::new(walked.x - start_pos.x, walked.z - start_pos.z).length();
    assert!(moved > 2.0, "walked {moved} m");
    assert_ne!(col, start_col);
    assert!(walked.y > 1.0, "still on the ground: {walked}");

    // Look straight down: the block under the feet is the target.
    sim.state.input.add_mouse_motion(Vec2::new(0.0, 2000.0));
    sim.step_frames(2, DT);
    let below = target(&sim, player).expect("a block under the feet");
    assert_eq!([below[0], below[2]], col);
    assert!((below[1] as f32) < walked.y);

    // Placing into the cell the player stands in is refused.
    let built = int(&sim, world, "meshes_built");
    click(&mut sim, MouseButton::Right);
    assert_eq!(int(&sim, player, "placed"), 0, "no block inside the player");

    // Break it: the edit counts and its chunk gets a new mesh at once (one
    // more hole means different triangles) that its collider follows.
    let chunk_e = chunk(&mut sim, below[0] >> 4, below[2] >> 4).unwrap();
    let mesh_of = |sim: &Simulation| {
        sim.state
            .world
            .get::<MeshRenderer>(chunk_e)
            .unwrap()
            .mesh
            .clone()
    };
    let before = mesh_of(&sim);
    click(&mut sim, MouseButton::Left);
    assert_eq!(int(&sim, player, "broken"), 1);
    assert_eq!(int(&sim, world, "edit_count"), 1);
    assert_eq!(block(&mut sim, below), 0, "air now");
    assert!(int(&sim, world, "meshes_built") > built, "chunk rebuilt");
    let after = mesh_of(&sim);
    assert_ne!(before, after, "the chunk's mesh changed");
    let collider = sim
        .state
        .world
        .get::<MeshCollider>(chunk_e)
        .unwrap()
        .shape
        .clone();
    assert!(
        matches!(&collider, MeshColliderShape::TriMesh { mesh } if *mesh == after),
        "the collider follows the new mesh"
    );
    sim.step_frames(5, DT);
    // The view ray now goes through the hole to the block under it.
    let deeper = target(&sim, player).expect("the block under the hole");
    assert_eq!(deeper[1], below[1] - 1);
    assert_clean(&sim);

    // Raise the view from straight down until it rests on ground the player
    // could build on (a block whose free face is outside the player).
    let mut found = None;
    for _ in 0..30 {
        sim.state.input.add_mouse_motion(Vec2::new(0.0, -20.0));
        sim.step_frames(2, DT);
        let Some(t) = target(&sim, player) else {
            continue;
        };
        // The cell in front, relative to the origin like the body.
        let [ox, oz] = origin(&sim);
        let p = Vec3::new(
            (int(&sim, player, "place_x") - ox) as f32,
            int(&sim, player, "place_y") as f32,
            (int(&sim, player, "place_z") - oz) as f32,
        );
        let (_, body) = player_column(&sim);
        let clear_x = p.x + 1.0 <= body.x - 0.3 || p.x >= body.x + 0.3;
        let clear_y = p.y + 1.0 <= body.y - 0.9 || p.y >= body.y + 0.9;
        let clear_z = p.z + 1.0 <= body.z - 0.3 || p.z >= body.z + 0.3;
        if clear_x || clear_y || clear_z {
            found = Some(t);
            break;
        }
    }
    let ground = found.expect("ground to build on in reach");
    tap(&mut sim, Key::Digit7);
    assert_eq!(int(&sim, player, "slot"), 6);
    click(&mut sim, MouseButton::Right);
    assert_eq!(int(&sim, player, "placed"), 1);
    assert_eq!(int(&sim, world, "edit_count"), 2);
    let on_top = target(&sim, player).expect("the placed block");
    assert_ne!(on_top, ground, "the view ray now stops at the new block");
    assert_eq!(block(&mut sim, on_top), 7, "boards");

    tap(&mut sim, Key::F5);
    assert_eq!(int(&sim, player, "saves"), 1);

    // F flies: Space rises with no gravity pulling back, F lands again.
    tap(&mut sim, Key::F);
    assert!(boolean(&sim, player, "flying"));
    let (_, before) = player_column(&sim);
    sim.state.input.press_key(Key::Space);
    sim.step_frames(60, DT);
    sim.state.input.release_key(Key::Space);
    sim.step_frames(30, DT);
    let (_, up) = player_column(&sim);
    assert!(up.y > before.y + 4.0, "flew up from {before} to {up}");
    tap(&mut sim, Key::F);
    assert!(!boolean(&sim, player, "flying"));
    sim.step_frames(120, DT);
    let (_, down) = player_column(&sim);
    assert!(down.y < up.y - 2.0, "fell back from {up} to {down}");
    assert_clean(&sim);
}

#[test]
fn the_world_has_no_edges() {
    // A short recentring distance, so a few seconds of running move the
    // origin.
    let mut sim = start_with(&[("World", "recenter_distance", FieldValue::Int(40))], None);
    land(&mut sim);
    settle(&mut sim);
    let world = id(&sim, "World");
    let player = id(&sim, "Player");
    let entities = int(&sim, world, "chunk_entities");

    // Sprint ahead for ten seconds, jumping over steps. The world column
    // under the player moves smoothly across every recentring while the
    // engine position stays near zero.
    sim.state.input.press_key(Key::W);
    sim.state.input.press_key(Key::Shift);
    sim.state.input.press_key(Key::Space);
    let (mut last, _) = player_column(&sim);
    let first = last;
    for _ in 0..600 {
        sim.step_frames(1, DT);
        let (col, pos) = player_column(&sim);
        let step = (col[0] - last[0]).abs().max((col[1] - last[1]).abs());
        assert!(step <= 1, "the player jumped from {last:?} to {col:?}");
        assert!(
            pos.x.abs() < 60.0 && pos.z.abs() < 60.0,
            "engine position {pos} stays small"
        );
        last = col;
    }
    sim.state.input.release_key(Key::W);
    sim.state.input.release_key(Key::Shift);
    sim.state.input.release_key(Key::Space);
    let ran = (((last[0] - first[0]).pow(2) + (last[1] - first[1]).pow(2)) as f64).sqrt();
    assert!(ran > 40.0, "ran {ran} blocks");
    assert!(int(&sim, player, "recenters") >= 1, "the origin moved");
    settle(&mut sim);
    assert!(
        int(&sim, world, "chunks_unloaded") > 0,
        "chunks behind the player were dropped"
    );
    assert!(int(&sim, world, "meshed_chunks") >= view_chunks());
    assert_eq!(int(&sim, world, "visible_chunks"), view_chunks());
    assert!(
        int(&sim, world, "chunk_entities") <= entities + 4 * VIEW,
        "chunk entities are reused"
    );
    assert_eq!(drawn_chunks(&sim), view_chunks());
    assert_clean(&sim);

    // Billions of blocks out (on the negative side of z): the whole view is
    // replaced, from the same pool of entities, and the player lands.
    let far = [3_000_000_123_i64, -2_000_000_045];
    call(
        &mut sim,
        player,
        "teleport",
        &[Value::Int(far[0]), Value::Int(far[1])],
    );
    assert!(!boolean(&sim, player, "spawned"));
    let unloaded = int(&sim, world, "chunks_unloaded");
    land(&mut sim);
    settle(&mut sim);
    let (col, pos) = player_column(&sim);
    assert_eq!(col, far);
    assert!(pos.x.abs() < 16.0 && pos.z.abs() < 16.0, "{pos}");
    assert!(int(&sim, world, "chunks_unloaded") >= unloaded + view_chunks());
    assert_eq!(int(&sim, world, "meshed_chunks"), view_chunks());
    assert_eq!(int(&sim, world, "visible_chunks"), view_chunks());
    assert!(int(&sim, world, "chunk_entities") <= entities + 4 * VIEW + 16);
    assert_eq!(drawn_chunks(&sim), view_chunks());

    // Digging works out there too.
    sim.state.input.add_mouse_motion(Vec2::new(0.0, 2000.0));
    sim.step_frames(2, DT);
    let below = target(&sim, player).expect("ground under the feet");
    assert_eq!([below[0], below[2]], far);
    click(&mut sim, MouseButton::Left);
    assert_eq!(block(&mut sim, below), 0);
    assert_eq!(int(&sim, world, "edit_count"), 1);
    assert_clean(&sim);
}

#[test]
fn edits_and_the_position_survive_a_restart() {
    let saves = MemorySaveBackend::new();
    let mut sim = start_with(&[], Some(&saves));
    land(&mut sim);
    let world = id(&sim, "World");
    let player = id(&sim, "Player");
    assert!(!boolean(&sim, world, "loaded_save"));
    let far = [-123_456_789_i64, 987_654_321];
    call(
        &mut sim,
        player,
        "teleport",
        &[Value::Int(far[0]), Value::Int(far[1])],
    );
    land(&mut sim);
    sim.state.input.add_mouse_motion(Vec2::new(0.0, 2000.0));
    sim.step_frames(2, DT);
    let below = target(&sim, player).expect("ground under the feet");
    click(&mut sim, MouseButton::Left);
    assert_eq!(block(&mut sim, below), 0);
    tap(&mut sim, Key::F5);
    assert_eq!(int(&sim, player, "saves"), 1);
    assert_clean(&sim);
    drop(sim);
    assert!(
        saves
            .list(StoreKind::Saves)
            .unwrap()
            .iter()
            .any(|s| s == "world")
    );

    // A new run starts where the player saved, with the hole still there.
    let mut sim = start_with(&[], Some(&saves));
    land(&mut sim);
    let world = id(&sim, "World");
    assert!(boolean(&sim, world, "loaded_save"));
    assert_eq!(int(&sim, world, "edit_count"), 1);
    let (col, _) = player_column(&sim);
    assert_eq!(col, far);
    assert_eq!(block(&mut sim, below), 0);
    assert_clean(&sim);
}

/// Streaming cost while flying fast through new land (run in release with
/// `--ignored --nocapture`).
#[test]
#[ignore = "benchmark: run in release with --ignored --nocapture"]
fn streaming_cost_while_flying() {
    let started = Instant::now();
    let mut sim = start();
    land(&mut sim);
    let first_view = started.elapsed();
    let world = id(&sim, "World");
    let settle_start = Instant::now();
    settle(&mut sim);
    let full_view = settle_start.elapsed();

    // Fly above the mountains, then straight ahead as fast as flight goes
    // (36 m/s: a new row of chunks every half second).
    tap(&mut sim, Key::F);
    sim.state.input.press_key(Key::Space);
    sim.state.input.press_key(Key::Shift);
    sim.step_frames(240, DT);
    sim.state.input.release_key(Key::Space);
    sim.state.input.press_key(Key::W);
    let frames = 1800;
    let mut times = Vec::with_capacity(frames);
    let built = int(&sim, world, "meshes_built");
    let generated = int(&sim, world, "chunks_generated");
    for _ in 0..frames {
        let t = Instant::now();
        sim.step_frames(1, DT);
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let (col, _) = player_column(&sim);
    times.sort_by(f64::total_cmp);
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    let p99 = times[times.len() * 99 / 100];
    let max = times[times.len() - 1];
    #[allow(clippy::print_stdout)]
    {
        println!(
            "landed after {:.0} ms; the rest of the view ({} chunks) {:.0} ms later",
            first_view.as_secs_f64() * 1000.0,
            view_chunks(),
            full_view.as_secs_f64() * 1000.0
        );
        println!(
            "flying {frames} frames to {col:?}: {} chunks generated, {} meshes built",
            int(&sim, world, "chunks_generated") - generated,
            int(&sim, world, "meshes_built") - built
        );
        println!(
            "frame (simulation + scripts): mean {mean:.2} ms, p99 {p99:.2} ms, max {max:.2} ms"
        );
        println!(
            "{} chunk entities, {} loaded, {} triangles",
            int(&sim, world, "chunk_entities"),
            int(&sim, world, "loaded_chunks"),
            int(&sim, world, "triangles")
        );
    }
    assert_clean(&sim);
}
