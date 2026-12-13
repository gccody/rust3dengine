//! Plays Strata (projects/voxel), the block-world demo built on generated
//! meshes, headless: the world generates and meshes every chunk through
//! `set_mesh_data`, the player lands on the chunk colliders, walks, breaks
//! and places blocks (the chunk meshes and colliders follow), cannot place
//! a block inside itself, and saves its edits.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec2;
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::project::{ProjectManifest, SimulationSettings};
use ember_runtime::core::{EntityId, MeshCollider, MeshRenderer, MeshSource};
use ember_runtime::spark::Value;
use ember_runtime::testing::{TestSelection, run_tests};
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn voxel_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/voxel")
}

fn start() -> Simulation {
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
    sim.start();
    sim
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

/// Steps until the world is meshed and the player stands on it.
fn ready(sim: &mut Simulation) {
    let world = id(sim, "World");
    let player = id(sim, "Player");
    for _ in 0..900 {
        sim.step_frames(1, DT);
        if boolean(sim, world, "ready") && boolean(sim, player, "spawned") {
            break;
        }
    }
    assert!(boolean(sim, world, "ready"), "the world never finished");
    // Let the player settle on the ground.
    sim.step_frames(30, DT);
    assert_clean(sim);
}

fn click(sim: &mut Simulation, button: MouseButton) {
    sim.state.input.press_mouse(button);
    sim.step_frames(1, DT);
    sim.state.input.release_mouse(button);
    sim.step_frames(1, DT);
}

/// The block under the player's crosshair, if any.
fn target(sim: &Simulation, player: EntityId) -> Option<[i64; 3]> {
    if !boolean(sim, player, "has_target") {
        return None;
    }
    let t = field(sim, player, "target").as_vec3().unwrap();
    Some([t.x as i64, t.y as i64, t.z as i64])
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
    let report = run_tests(
        assets,
        &SimulationSettings::default(),
        &TestSelection::default(),
    );
    assert!(report.ok() && report.passed >= 3, "{report:#?}");
}

#[test]
fn the_world_is_meshed_into_chunks_with_colliders() {
    let mut sim = start();
    ready(&mut sim);
    let world = id(&sim, "World");
    assert_eq!(int(&sim, world, "chunks_meshed"), 64);
    let triangles = int(&sim, world, "triangles");
    assert!(
        (20_000..2_000_000).contains(&triangles),
        "{triangles} triangles"
    );
    let mut total = 0;
    for cz in 0..8 {
        for cx in 0..8 {
            let chunk = id(&sim, &format!("Chunk {cx},{cz}"));
            let mr = sim.state.world.get::<MeshRenderer>(chunk).unwrap();
            let MeshSource::Generated(mesh) = &mr.mesh else {
                panic!("chunk {cx},{cz} is not a generated mesh");
            };
            assert!(mesh.validate().is_ok());
            assert_eq!(mesh.uvs.len(), mesh.positions.len());
            assert_eq!(mesh.colors.len(), mesh.positions.len());
            total += mesh.triangle_count() as i64;
            assert_eq!(
                mr.material_asset.as_deref(),
                Some("assets/materials/blocks.material.ron")
            );
            let collider = sim.state.world.get::<MeshCollider>(chunk).unwrap();
            assert!(
                matches!(&collider.shape, ember_runtime::core::MeshColliderShape::TriMesh { mesh } if *mesh == mr.mesh),
                "chunk {cx},{cz}: the collider uses the drawn mesh"
            );
        }
    }
    assert_eq!(total, triangles);
}

#[test]
fn the_player_walks_breaks_and_places_blocks() {
    let mut sim = start();
    ready(&mut sim);
    let world = id(&sim, "World");
    let player = id(&sim, "Player");
    assert!(boolean(&sim, player, "spawned"));
    let feet = |sim: &Simulation| sim.state.world.global_transform(player).translation();
    let start_pos = feet(&sim);
    assert!(start_pos.y > 2.0, "stands on the terrain: {start_pos}");

    // Walk forward for a second, jumping up the one-block steps of the hills.
    sim.state.input.press_key(Key::W);
    sim.state.input.press_key(Key::Space);
    sim.step_frames(60, DT);
    sim.state.input.release_key(Key::W);
    sim.state.input.release_key(Key::Space);
    sim.step_frames(90, DT);
    let walked = feet(&sim);
    let moved = Vec2::new(walked.x - start_pos.x, walked.z - start_pos.z).length();
    assert!(moved > 2.0, "walked {moved} m");
    assert!(walked.y > 1.0, "still on the ground: {walked}");

    // Look straight down: the block under the feet is the target.
    sim.state.input.add_mouse_motion(Vec2::new(0.0, 2000.0));
    sim.step_frames(2, DT);
    let below = target(&sim, player).expect("a block under the feet");
    assert_eq!(below[0], walked.x.floor() as i64);
    assert_eq!(below[2], walked.z.floor() as i64);
    assert!((below[1] as f32) < walked.y);

    // Placing into the cell the player stands in is refused.
    let built = int(&sim, world, "meshes_built");
    click(&mut sim, MouseButton::Right);
    assert_eq!(int(&sim, player, "placed"), 0, "no block inside the player");

    // Break it: the edit counts and its chunk gets a new mesh (one more
    // hole means different triangles) that its collider follows.
    let chunk = id(&sim, &format!("Chunk {},{}", below[0] / 16, below[2] / 16));
    let mesh_of = |sim: &Simulation| {
        sim.state
            .world
            .get::<MeshRenderer>(chunk)
            .unwrap()
            .mesh
            .clone()
    };
    let before = mesh_of(&sim);
    click(&mut sim, MouseButton::Left);
    assert_eq!(int(&sim, player, "broken"), 1);
    assert_eq!(int(&sim, world, "edit_count"), 1);
    sim.step_frames(5, DT);
    assert!(int(&sim, world, "meshes_built") > built, "chunk rebuilt");
    let after = mesh_of(&sim);
    assert_ne!(before, after, "the chunk's mesh changed");
    let collider = sim
        .state
        .world
        .get::<MeshCollider>(chunk)
        .unwrap()
        .shape
        .clone();
    assert!(
        matches!(&collider, ember_runtime::core::MeshColliderShape::TriMesh { mesh } if *mesh == after),
        "the collider follows the new mesh"
    );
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
        let p = field(&sim, player, "place_at").as_vec3().unwrap();
        let body = feet(&sim);
        let clear_x = p.x + 1.0 <= body.x - 0.3 || p.x >= body.x + 0.3;
        let clear_y = p.y + 1.0 <= body.y - 0.9 || p.y >= body.y + 0.9;
        let clear_z = p.z + 1.0 <= body.z - 0.3 || p.z >= body.z + 0.3;
        if clear_x || clear_y || clear_z {
            found = Some(t);
            break;
        }
    }
    let ground = found.expect("ground to build on in reach");
    sim.state.input.press_key(Key::Digit7);
    sim.step_frames(1, DT);
    sim.state.input.release_key(Key::Digit7);
    sim.step_frames(1, DT);
    assert_eq!(int(&sim, player, "slot"), 6);
    click(&mut sim, MouseButton::Right);
    assert_eq!(int(&sim, player, "placed"), 1);
    assert_eq!(int(&sim, world, "edit_count"), 2);
    let on_top = target(&sim, player).expect("the placed block");
    assert_ne!(on_top, ground, "the view ray now stops at the new block");

    // Save the edits.
    sim.state.input.press_key(Key::F5);
    sim.step_frames(1, DT);
    sim.state.input.release_key(Key::F5);
    sim.step_frames(1, DT);
    assert_eq!(int(&sim, player, "saves"), 1);
    assert_clean(&sim);
}
