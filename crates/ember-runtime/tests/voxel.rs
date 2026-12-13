//! Plays Strata (projects/voxel), the endless block world built on
//! generated meshes, headless: chunks stream in around the player nearest
//! first (meshed through `set_mesh_data`, colliders only near the player),
//! the far land beyond them fills the view out to 2048 blocks in coarser
//! and coarser tiles, the player walks, breaks and places blocks, runs far
//! enough that the floating origin moves and the chunks and tiles behind it
//! are recycled without ever opening a hole in the view, teleports billions
//! of blocks out and lands there, and its edits and position survive a
//! restart.
//!
//! `cargo test --release -p ember-runtime --test voxel -- --ignored
//! --nocapture` measures the streaming cost per frame while flying fast,
//! and what a frame of the landed view costs to render offscreen with the
//! renderer's facing culling and slim vertex streams on and off.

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
use ember_runtime::render::{SceneRenderer, game_camera};
use ember_runtime::renderer::{GpuContext, GpuTiming, wgpu};
use ember_runtime::spark::Value;
use ember_runtime::testing::{TestSelection, run_tests};
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;
/// `detail_distance` of scripts/terrain.spk: chunks drawn block by block.
const DETAIL: i64 = 12;
/// `view_distance` of scripts/terrain.spk in blocks: how far the land goes.
const REACH: i64 = 128 * 16;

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

/// Steps until the chunks and the far land are all on screen and nothing
/// replaced is left.
fn settle_all(sim: &mut Simulation) {
    let world = id(sim, "World");
    for _ in 0..1200 {
        if !boolean(sim, world, "streaming")
            && !boolean(sim, world, "horizon_streaming")
            && int(sim, world, "visible_chunks") == int(sim, world, "near_chunks")
            && int(sim, world, "tiles_drawn") == int(sim, world, "tiles")
            && int(sim, world, "fading") == 0
        {
            return;
        }
        sim.step_frames(1, DT);
    }
    panic!(
        "the view and the far land never finished streaming: streaming {}, far land {}, chunks {} of {}, tiles {} of {}, {} fading",
        boolean(sim, world, "streaming"),
        boolean(sim, world, "horizon_streaming"),
        int(sim, world, "visible_chunks"),
        int(sim, world, "near_chunks"),
        int(sim, world, "tiles_drawn"),
        int(sim, world, "tiles"),
        int(sim, world, "fading")
    );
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

/// Visible generated meshes of entities whose name starts with `prefix`
/// ("Chunk " or "Far land").
fn drawn(sim: &Simulation, prefix: &str) -> i64 {
    let w = &sim.state.world;
    w.entities()
        .into_iter()
        .filter(|&e| w.name(e).starts_with(prefix))
        .filter(|&e| {
            w.get::<MeshRenderer>(e)
                .is_some_and(|mr| mr.visible && matches!(mr.mesh, MeshSource::Generated(_)))
        })
        .count() as i64
}

fn drawn_chunks(sim: &Simulation) -> i64 {
    drawn(sim, "Chunk ")
}

/// Whether chunk offset (dx, dz) from the centre chunk is drawn block by
/// block: the pair-of-chunks tile it is in lies within the detail range of
/// the centre chunk's middle (horizon.spk's `near_chunk`).
fn near(center: [i64; 2], dx: i64, dz: i64) -> bool {
    let f = [center[0] * 16 + 8, center[1] * 16 + 8];
    let c = [center[0] + dx, center[1] + dz];
    let gap = |k: usize| {
        let x0 = (c[k] >> 1) * 32;
        (x0 - f[k]).max(f[k] - x0 - 32).max(0)
    };
    gap(0).pow(2) + gap(1).pow(2) < (DETAIL * 16).pow(2)
}

/// Chunks drawn block by block around centre chunk `center`.
fn view_chunks(center: [i64; 2]) -> i64 {
    let r = DETAIL + 3;
    let mut n = 0;
    for dz in -r..=r {
        for dx in -r..=r {
            n += i64::from(near(center, dx, dz));
        }
    }
    n
}

/// Chunks within five of the detail range (what streaming keeps loaded,
/// at most), with the ring of neighbours.
fn keep_disc() -> i64 {
    let r = DETAIL + 6;
    let mut n = 0;
    for dz in -r..=r {
        for dx in -r..=r {
            n += i64::from(dx * dx + dz * dz <= r * r);
        }
    }
    n
}

fn center(sim: &Simulation) -> [i64; 2] {
    let world = id(sim, "World");
    [int(sim, world, "center_x"), int(sim, world, "center_z")]
}

/// What draws world column (x, z): 0 a chunk, a far-land tile's level, -1
/// nothing.
fn drawn_at(sim: &mut Simulation, x: i64, z: i64) -> i64 {
    let world = id(sim, "World");
    call(sim, world, "drawn_at", &[Value::Int(x), Value::Int(z)])
        .as_int()
        .unwrap()
}

/// How world column (x, z) is drawn, counting cross-fades: 1 whole, 2 by
/// a cross-fade that leaves no pixel empty, 0 with empty pixels.
fn coverage_at(sim: &mut Simulation, x: i64, z: i64) -> i64 {
    let world = id(sim, "World");
    call(sim, world, "coverage_at", &[Value::Int(x), Value::Int(z)])
        .as_int()
        .unwrap()
}

/// Asserts that the land is drawn all around the player, out to the edge
/// of the view, with no pixel left empty by a cross-fade, and returns the
/// level drawn at each sampled distance (the largest found over the
/// directions) and how many samples were mid cross-fade.
fn assert_no_holes(sim: &mut Simulation, context: &str) -> (Vec<i64>, usize) {
    let ([x, z], _) = player_column(sim);
    let distances = [20, 150, 230, 400, 700, 1000, 1500, REACH - 150];
    let mut levels = vec![0; distances.len()];
    let mut fading = 0;
    for k in 0..24 {
        let a = std::f64::consts::TAU * k as f64 / 24.0;
        for (i, d) in distances.iter().enumerate() {
            let px = x + (a.cos() * *d as f64) as i64;
            let pz = z + (a.sin() * *d as f64) as i64;
            let level = drawn_at(sim, px, pz);
            assert!(
                level >= 0,
                "{context}: nothing drawn {d} blocks out at {px}, {pz}"
            );
            levels[i] = levels[i].max(level);
            match coverage_at(sim, px, pz) {
                1 => {}
                2 => fading += 1,
                _ => panic!(
                    "{context}: a cross-fade leaves pixels empty {d} blocks out at {px}, {pz}"
                ),
            }
        }
    }
    (levels, fading)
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
    let view = view_chunks(center(&sim));
    assert!(view > 400, "{view} chunks in the detail range");
    assert_eq!(int(&sim, world, "near_chunks"), view);
    assert_eq!(int(&sim, world, "meshed_chunks"), view);
    let loaded = int(&sim, world, "loaded_chunks");
    assert!(
        loaded > view && loaded <= view + 8 * (DETAIL + 4),
        "{loaded} chunks loaded: the detail range and the ring of neighbours around it"
    );
    assert_eq!(int(&sim, world, "chunk_entities"), loaded);
    assert_eq!(drawn_chunks(&sim), view);

    // Every chunk in view is a generated mesh with the block material; only
    // the 5 x 5 around the player's chunk collide (the 3 x 3 at once, the
    // ring around it built ahead), with the drawn mesh.
    let [cx, cz] = center(&sim);
    let mut total = 0;
    let mut colliders = 0;
    for dz in -(DETAIL + 3)..=DETAIL + 3 {
        for dx in -(DETAIL + 3)..=DETAIL + 3 {
            if !near([cx, cz], dx, dz) {
                assert!(
                    chunk(&mut sim, cx + dx, cz + dz).is_none_or(|e| !sim
                        .state
                        .world
                        .get::<MeshRenderer>(e)
                        .unwrap()
                        .visible),
                    "chunk {dx},{dz} is beyond the detail range"
                );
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

    // The far land: a few hundred tiles out to the edge of the view, with
    // nothing missing and cells coarser further out.
    settle_all(&mut sim);
    let tiles = int(&sim, world, "tiles");
    assert!((100..800).contains(&tiles), "{tiles} far-land tiles");
    assert_eq!(drawn(&sim, "Far land"), tiles);
    assert_eq!(int(&sim, world, "tile_entities"), tiles);
    let (levels, fading) = assert_no_holes(&mut sim, "after loading");
    assert_eq!(fading, 0, "settled: nothing is mid cross-fade");
    assert_eq!(levels[0], 0, "chunks around the player");
    assert!(levels.windows(2).all(|w| w[0] <= w[1]), "{levels:?}");
    assert!(levels[levels.len() - 1] >= 4, "{levels:?}");
    let far_tris = int(&sim, world, "tile_triangles");
    assert!(
        (100_000..8_000_000).contains(&far_tris),
        "{far_tris} far-land triangles"
    );
    let mut counted = 0;
    let w = &sim.state.world;
    for e in w.entities() {
        if !w.name(e).starts_with("Far land") {
            continue;
        }
        let mr = w.get::<MeshRenderer>(e).unwrap();
        let MeshSource::Generated(mesh) = &mr.mesh else {
            panic!("far land is a generated mesh");
        };
        assert!(mesh.validate().is_ok());
        assert_eq!(
            mr.material_asset.as_deref(),
            Some("assets/materials/blocks.material.ron")
        );
        assert!(
            w.get::<MeshCollider>(e).is_none(),
            "the far land is only drawn"
        );
        counted += mesh.triangle_count() as i64;
    }
    assert_eq!(counted, far_tris);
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
    settle_all(&mut sim);
    let world = id(&sim, "World");
    let player = id(&sim, "Player");
    let entities = int(&sim, world, "chunk_entities");
    let tile_entities = int(&sim, world, "tile_entities");

    // Sprint ahead for ten seconds, jumping over steps. The world column
    // under the player moves smoothly across every recentring while the
    // engine position stays near zero.
    sim.state.input.press_key(Key::W);
    sim.state.input.press_key(Key::Shift);
    sim.state.input.press_key(Key::Space);
    let (mut last, _) = player_column(&sim);
    let first = last;
    for frame in 0..600 {
        sim.step_frames(1, DT);
        if frame % 10 == 0 {
            assert_no_holes(&mut sim, &format!("running, frame {frame}"));
        }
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
    settle_all(&mut sim);
    assert!(
        int(&sim, world, "chunks_unloaded") > 0,
        "chunks behind the player were dropped"
    );
    let view = view_chunks(center(&sim));
    assert!(int(&sim, world, "meshed_chunks") >= view);
    assert_eq!(int(&sim, world, "visible_chunks"), view);
    // Chunks are kept to five beyond the detail range (turning back finds
    // them), and the pool never outgrows that disc.
    let pool = int(&sim, world, "chunk_entities");
    assert!(
        pool > entities && pool <= keep_disc(),
        "{entities} then {pool} chunk entities: reused, bounded"
    );
    assert_eq!(drawn_chunks(&sim), view);
    assert_eq!(drawn(&sim, "Far land"), int(&sim, world, "tiles"));
    assert!(
        int(&sim, world, "tile_entities") <= tile_entities + tile_entities / 8,
        "far-land entities are reused"
    );
    assert_no_holes(&mut sim, "after running");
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
    let tiles_before = int(&sim, world, "tile_entities");
    land(&mut sim);
    settle_all(&mut sim);
    let (col, pos) = player_column(&sim);
    assert_eq!(col, far);
    assert!(pos.x.abs() < 16.0 && pos.z.abs() < 16.0, "{pos}");
    let view = view_chunks(center(&sim));
    assert!(int(&sim, world, "chunks_unloaded") >= unloaded + view);
    assert_eq!(int(&sim, world, "meshed_chunks"), view);
    assert_eq!(int(&sim, world, "visible_chunks"), view);
    assert!(int(&sim, world, "chunk_entities") <= keep_disc());
    assert_eq!(drawn_chunks(&sim), view);
    // The far land out there, from the same entities.
    assert_no_holes(&mut sim, "after the teleport");
    let tiles_after = int(&sim, world, "tile_entities");
    assert!(
        tiles_after <= tiles_before + tiles_before / 8,
        "{tiles_before} then {tiles_after} far-land entities"
    );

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

/// Flying as fast as flight goes, the far land is replaced tile by tile
/// and the chunks ahead stream in, and at no frame does a hole open: what
/// leaves the view stays until what replaces it is drawn.
#[test]
fn flying_fast_never_opens_a_hole() {
    let mut sim = start();
    land(&mut sim);
    settle_all(&mut sim);
    let world = id(&sim, "World");
    let built = int(&sim, world, "tiles_built");
    tap(&mut sim, Key::F);
    sim.state.input.press_key(Key::Space);
    sim.state.input.press_key(Key::Shift);
    sim.step_frames(120, DT);
    sim.state.input.release_key(Key::Space);
    sim.state.input.press_key(Key::W);
    let (start_col, _) = player_column(&sim);
    let mut crossfading = 0;
    for frame in 0..900 {
        sim.step_frames(1, DT);
        if frame % 15 == 0 {
            crossfading += assert_no_holes(&mut sim, &format!("flying, frame {frame}")).1;
        }
    }
    assert!(
        crossfading > 100,
        "the checks saw cross-fades ({crossfading} samples)"
    );
    let (col, _) = player_column(&sim);
    let flown = (((col[0] - start_col[0]).pow(2) + (col[1] - start_col[1]).pow(2)) as f64).sqrt();
    assert!(flown > 400.0, "flew {flown} blocks");
    assert!(
        int(&sim, world, "tiles_built") > built + 30,
        "tiles were replaced on the way"
    );
    // Stop (cross-fades take longer than crossing a chunk at this speed).
    sim.state.input.release_key(Key::W);
    sim.state.input.release_key(Key::Shift);
    settle_all(&mut sim);
    assert_no_holes(&mut sim, "after flying");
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
    settle_all(&mut sim);
    let far_land = settle_start.elapsed();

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
    let tiles_built = int(&sim, world, "tiles_built");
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
            "landed after {:.0} ms; the rest of the chunks ({}) {:.0} ms later, the far land ({} tiles) after {:.0} ms",
            first_view.as_secs_f64() * 1000.0,
            int(&sim, world, "near_chunks"),
            full_view.as_secs_f64() * 1000.0,
            int(&sim, world, "tiles"),
            far_land.as_secs_f64() * 1000.0
        );
        println!(
            "flying {frames} frames to {col:?}: {} chunks generated, {} meshes built, {} tiles built",
            int(&sim, world, "chunks_generated") - generated,
            int(&sim, world, "meshes_built") - built,
            int(&sim, world, "tiles_built") - tiles_built
        );
        println!(
            "frame (simulation + scripts): mean {mean:.2} ms, p99 {p99:.2} ms, max {max:.2} ms"
        );
        println!(
            "{} chunk entities, {} loaded, {} triangles; {} tile entities, {} far triangles",
            int(&sim, world, "chunk_entities"),
            int(&sim, world, "loaded_chunks"),
            int(&sim, world, "triangles"),
            int(&sim, world, "tile_entities"),
            int(&sim, world, "tile_triangles")
        );
    }
    assert_clean(&sim);
}

/// What a frame of the landed view costs to render offscreen (1920 x 1080,
/// no window) with the renderer's facing culling and slim vertex streams on
/// and off, alternating so drift in clocks and heat hits every setting (run
/// in release with `--ignored --nocapture`; skipped without a GPU).
#[test]
#[ignore = "benchmark: run in release with --ignored --nocapture"]
fn render_cost_of_the_landed_view() {
    let Ok(ctx) = GpuContext::new_headless() else {
        #[allow(clippy::print_stdout)]
        {
            println!("no GPU adapter: skipped");
        }
        return;
    };
    let mut sim = start();
    land(&mut sim);
    settle_all(&mut sim);
    let files = FsAssetSource::new(voxel_dir());
    let (width, height) = (1920, 1080);
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("benchmark target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut renderer = SceneRenderer::new(&ctx, format).unwrap();
    renderer.set_gpu_timing(GpuTiming::On);
    let configs: [(&str, bool, bool); 3] = [
        ("facing culling + slim streams", true, true),
        ("no facing culling", false, true),
        ("no slim streams", true, false),
    ];
    let frames = 120;
    let rounds = 5;
    let mut wall: Vec<Vec<f64>> = vec![Vec::new(); configs.len()];
    let mut gpu: Vec<Vec<f64>> = vec![Vec::new(); configs.len()];
    let mut triangles = vec![0u64; configs.len()];
    let mut draws = vec![0u32; configs.len()];
    for round in 0..=rounds {
        for (i, &(_, facing, slim)) in configs.iter().enumerate() {
            renderer.set_facing_culling(facing);
            renderer.set_slim_vertex_streams(slim);
            let start = Instant::now();
            let mut gpu_sum = 0.0;
            let mut gpu_n = 0;
            for _ in 0..frames {
                let camera = game_camera(&sim.state.world);
                renderer.render(
                    &ctx,
                    &sim.state.world,
                    &sim.state.settings,
                    &files,
                    camera,
                    &[],
                    &[],
                    &[],
                    &view,
                    width,
                    height,
                );
                if let Some(ms) = renderer.frame_stats().gpu_total_ms() {
                    gpu_sum += f64::from(ms);
                    gpu_n += 1;
                }
            }
            let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
            // The first round warms caches and pipelines up.
            if round > 0 {
                wall[i].push(start.elapsed().as_secs_f64() * 1000.0 / f64::from(frames));
                if gpu_n > 0 {
                    gpu[i].push(gpu_sum / f64::from(gpu_n));
                }
                let stats = renderer.frame_stats();
                triangles[i] = stats.triangles;
                draws[i] = stats.draw_calls;
            }
        }
    }
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied()
    };
    #[allow(clippy::print_stdout)]
    {
        println!("{}", ctx.adapter.get_info().name);
        for (i, (name, _, _)) in configs.iter().enumerate() {
            let gpu_ms = median(&mut gpu[i])
                .map(|g| format!("{g:.3} ms"))
                .unwrap_or_else(|| "n/a".into());
            println!(
                "{name:32} frame {:.3} ms, gpu {gpu_ms}, {} triangles, {} draws",
                median(&mut wall[i]).unwrap_or(0.0),
                triangles[i],
                draws[i]
            );
        }
    }
    assert_clean(&sim);
}
