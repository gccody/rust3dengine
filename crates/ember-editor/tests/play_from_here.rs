//! Play From Here with the real projects: the sandbox's player, the
//! starter template's Player Character and the arena's first-person player
//! (a capsule with no body mesh) start on the chosen spot (over
//! RPC, as the scene view's command does), stay there once physics and
//! their scripts have run, and the edited scene keeps its own start.

use std::path::Path;

use ember_editor::core::EditorCore;
use ember_editor::rpc::methods::{Effects, dispatch};
use ember_editor::templates::{ProjectTemplate, apply_template};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EntityId, Name};
use serde_json::{Value, json};

fn call(core: &mut EditorCore, method: &str, params: Value) -> Value {
    let mut effects = Effects::default();
    dispatch(core, None, method, &params, &mut effects)
        .unwrap_or_else(|e| panic!("{method}: {}", e.message))
}

/// Copies a project folder (without its `.ember` state) into `to`.
fn copy_project(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == ".ember" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            copy_project(&path, &to.join(&name));
        } else {
            std::fs::copy(&path, to.join(&name)).unwrap();
        }
    }
}

fn player(core: &EditorCore) -> EntityId {
    let w = &core.world;
    w.find_by_tag("player")
        .into_iter()
        .find(|id| w.get::<Name>(*id).is_some_and(|n| n.0 == "Player"))
        .expect("the project has a Player tagged `player`")
}

/// Plays from the top of the surface under (x, z), runs a second of the
/// game and checks the player stands there. Returns where it started.
fn plays_from(core: &mut EditorCore, x: f32, z: f32, top: f32) -> Vec3 {
    let p = player(core);
    let start = core.world.global_transform(p).translation();
    let r = call(
        core,
        "play.from_here",
        json!({"origin": [x, 30.0, z], "direction": [0.0, -1.0, 0.0]}),
    );
    assert_eq!(r["player"].as_u64(), Some(p.0), "{r}");
    let at = Vec3::from_slice(
        &r["position"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap() as f32)
            .collect::<Vec<_>>(),
    );
    assert!(
        (at.x - x).abs() < 1e-3 && (at.z - z).abs() < 1e-3 && at.y > top,
        "starts above the spot: {at}"
    );
    call(core, "play.step", json!({"frames": 60}));
    let now = core.active_world().global_transform(p).translation();
    assert!(
        (now.x - x).abs() < 0.3 && (now.z - z).abs() < 0.3,
        "stays on the spot: {now}"
    );
    assert!(
        now.y > top && now.y < top + 2.0,
        "stands on the surface at {top}, not in it or falling: {now}"
    );
    call(core, "play.stop", json!({}));
    assert_eq!(
        core.world.global_transform(p).translation(),
        start,
        "the scene keeps its own start"
    );
    at
}

/// Copies `projects/<name>` into a temporary folder and opens it.
fn open_copy(name: &str) -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../projects")
        .join(name);
    copy_project(&root, dir.path());
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.set_audio_enabled(false);
    (dir, core)
}

#[test]
fn the_arena_player_starts_standing_on_its_capsule() {
    // Arena's player has no body mesh (only a rifle at chest height): its
    // 0.9 m capsule below the origin decides where the feet are.
    let (_dir, mut core) = open_copy("arena");
    // On the open floor beside the spawn (z = 10 is a jump pad).
    let at = plays_from(&mut core, 3.0, 14.0, 0.0);
    assert!(
        (0.9..1.1).contains(&at.y),
        "the capsule's bottom starts just above the floor: {at}"
    );
}

#[test]
fn the_sandbox_player_starts_on_the_terrace() {
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox");
    copy_project(&root, dir.path());
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.set_audio_enabled(false);
    // The terrace east of the start: its top is 0.8 m up.
    plays_from(&mut core, 12.0, -3.0, 0.8);
}

#[test]
fn the_starter_player_character_starts_on_a_stone() {
    let dir = tempfile::tempdir().unwrap();
    {
        // A project made from the starter template, as File › New does.
        EditorCore::open(dir.path(), true).unwrap();
    }
    apply_template(dir.path(), ProjectTemplate::Starter).unwrap();
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.set_audio_enabled(false);
    // "Stone 1": its top is 0.6 m up.
    plays_from(&mut core, 5.0, -1.5, 0.6);
}

/// A starter project with a Spawn Point (on the open ground, away from the
/// chosen spot) and a Title Screen, as Create › Gameplay makes them.
fn starter_with_spawn_and_title(spawn_script: Option<&str>) -> (tempfile::TempDir, EditorCore) {
    use ember_editor::core::GameplayPreset;
    let dir = tempfile::tempdir().unwrap();
    {
        EditorCore::open(dir.path(), true).unwrap();
    }
    apply_template(dir.path(), ProjectTemplate::Starter).unwrap();
    let mut core = EditorCore::open(dir.path(), false).unwrap();
    core.set_audio_enabled(false);
    if let Some(source) = spawn_script {
        // A project made before Play From Here told scripts about itself.
        core.write_script("scripts/spawn_point.spk", source, true)
            .unwrap();
    }
    core.create_gameplay(GameplayPreset::SpawnPoint, Vec3::new(-4.0, 0.0, 4.0), None)
        .unwrap();
    core.create_gameplay(GameplayPreset::TitleScreen, Vec3::ZERO, None)
        .unwrap();
    (dir, core)
}

fn title_open(core: &EditorCore) -> bool {
    let title = core.world.find_by_name("Title Screen").unwrap();
    core.script_field(title, "open").unwrap() == spark::Value::Bool(true)
}

#[test]
fn play_from_here_skips_the_title_screen_and_the_spawn_pad() {
    let (_dir, mut core) = starter_with_spawn_and_title(None);
    // A normal Play opens on the title screen.
    core.start_play().unwrap();
    assert!(title_open(&core), "Play shows the title screen");
    core.stop_play();
    // Play From Here goes straight into the game, on the chosen stone.
    plays_from_keeping_play(&mut core, 5.0, -1.5, 0.6);
    assert!(!title_open(&core), "no title screen with Play From Here");
    let spawn = core.world.find_by_name("Spawn Point").unwrap();
    let Ok(spark::Value::Vec3(respawn)) = core.script_field(spawn, "respawn_position") else {
        panic!("the spawn point has a respawn position");
    };
    assert!(
        (respawn.x - 5.0).abs() < 0.3 && (respawn.z + 1.5).abs() < 0.3,
        "respawns come back to the chosen spot: {respawn}"
    );
    core.stop_play();
}

#[test]
fn an_older_spawn_script_cannot_undo_play_from_here() {
    // The Spawn point template before `game.play_from_here()`: it always
    // moves the player onto its pad in `on_start`.
    let old = ember_editor::script_templates::source("Spawn point")
        .replace("game.play_from_here()", "false");
    assert!(old.contains("place_at_start"));
    let (_dir, mut core) = starter_with_spawn_and_title(Some(&old));
    plays_from_keeping_play(&mut core, 5.0, -1.5, 0.6);
    core.stop_play();
}

/// [`plays_from`] without stopping play at the end.
fn plays_from_keeping_play(core: &mut EditorCore, x: f32, z: f32, top: f32) {
    let p = player(core);
    call(
        core,
        "play.from_here",
        json!({"origin": [x, 30.0, z], "direction": [0.0, -1.0, 0.0]}),
    );
    call(core, "play.step", json!({"frames": 60}));
    let now = core.active_world().global_transform(p).translation();
    assert!(
        (now.x - x).abs() < 0.3 && (now.z - z).abs() < 0.3 && now.y > top && now.y < top + 2.0,
        "stands on the chosen spot: {now}"
    );
}
