//! Regression tests for runtime scene management problems found while
//! battle-testing it: additive scenes with linked prefab instances,
//! `on_destroy` edits to persistent entities, replacing and cancelling
//! asynchronous loads, the persistent-player pattern, HDRI pre-decoding and
//! prefab warnings on load.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::{EntityId, FieldValue, Joint, Script, Tags, Transform};
use ember_runtime::scene_manager::{DecodedAsset, prepare_scene};
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, Arc<dyn AssetSource>) {
    let dir = tempfile::tempdir().unwrap();
    for (p, text) in files {
        write(dir.path(), p, text.as_bytes());
    }
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    (dir, assets)
}

fn write(root: &Path, path: &str, bytes: &[u8]) {
    let full: PathBuf = root.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(&full, bytes).unwrap();
}

fn start(assets: Arc<dyn AssetSource>, path: &str) -> Simulation {
    let mut sim = Simulation::from_scene_path(
        path,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    sim
}

fn messages(sim: &Simulation, level: LogLevel) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == level)
        .map(|e| e.message.clone())
        .collect()
}

fn find(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity {name}"))
}

fn named(sim: &Simulation, name: &str) -> Vec<EntityId> {
    let w = &sim.state.world;
    w.entities()
        .into_iter()
        .filter(|e| w.name(*e) == name)
        .collect()
}

const RIG: &str = r#"(version: 2, root: 1, entities: [
    (id: 1, name: "Rig"),
    (id: 2, name: "Arm", parent: 1),
    (id: 3, name: "Hand", parent: 2, script: (path: "scripts/hand.spk")),
])"#;

const HAND: &str = r#"
export var buddy: entity
fn on_start() {}
"#;

/// A rig instance whose Arm got an added child, a scene entity pointing at
/// the Hand (script field and joint), and the Hand's script field
/// overridden to point at the scene's "Anchor".
const LEVEL: &str = r#"(version: 2, entities: [
    (id: 1, name: "Anchor"),
    (id: 2, prefab_instance: (path: "prefabs/rig.prefab.ron", entities: {"1": 2, "2": 3, "3": 4},
        overrides: {"3": (set: {"script": {"fields/buddy": {"Entity": 1}}})})),
    (id: 5, name: "Sticker", parent: 3),
    (id: 6, name: "Watcher", script: (path: "scripts/hand.spk", fields: {"buddy": Entity(4)}),
        joint: (target: 4)),
])"#;

const BASE: &str = r#"(version: 2, entities: [(id: 1, name: "Floor")])"#;

/// (Sticker's parent is Arm, Watcher.buddy is Hand, Watcher's joint
/// targets Hand, Hand.buddy is Anchor).
fn level_links(sim: &Simulation) -> (bool, bool, bool, bool) {
    let w = &sim.state.world;
    let hand = find(sim, "Hand");
    let buddy = |e: EntityId| match w.get::<Script>(e).unwrap().fields.get("buddy") {
        Some(FieldValue::Entity(x)) => *x,
        other => panic!("{other:?}"),
    };
    let watcher = find(sim, "Watcher");
    (
        w.parent(find(sim, "Sticker")) == Some(find(sim, "Arm")),
        buddy(watcher) == hand,
        w.get::<Joint>(watcher).map(|j| j.target) == Some(hand),
        buddy(hand) == find(sim, "Anchor"),
    )
}

#[test]
fn additive_scenes_keep_prefab_instances_and_references() {
    let (_d, assets) = project(&[
        ("prefabs/rig.prefab.ron", RIG),
        ("scripts/hand.spk", HAND),
        ("scenes/level.scene.ron", LEVEL),
        ("scenes/base.scene.ron", BASE),
    ]);
    // As the main scene.
    let mut main = start(assets.clone(), "scenes/level.scene.ron");
    main.step_frames(1, DT);
    assert_eq!(level_links(&main), (true, true, true, true));
    // Additively, after other entities took the ids the level file uses.
    let mut sim = start(assets, "scenes/base.scene.ron");
    sim.step_frames(1, DT);
    for i in 0..10 {
        sim.state.world.spawn_named(format!("Filler{i}"));
    }
    let h = sim.state.load_additive("scenes/level.scene.ron").unwrap();
    sim.step_frames(1, DT);
    let problems: Vec<String> = messages(&sim, LogLevel::Error)
        .into_iter()
        .chain(messages(&sim, LogLevel::Warn))
        .filter(|m| m.contains("prefab") || m.contains("override"))
        .collect();
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(level_links(&sim), (true, true, true, true));
    // The instance is still linked to its own (renumbered) entities.
    let rig = find(&sim, "Rig");
    let inst = sim
        .state
        .world
        .get::<ember_runtime::core::PrefabInstance>(rig)
        .map(|i| (*i).clone())
        .unwrap();
    assert_eq!(inst.entities["3"], find(&sim, "Hand"));
    // Unloading removes everything it brought, the added child included.
    let before = sim.state.world.len();
    sim.state.unload_scene(h).unwrap();
    sim.step_frames(1, DT);
    assert_eq!(sim.state.world.len(), before - 6);
    assert!(sim.state.world.find_by_name("Sticker").is_none());
}

const MANAGER: &str = r#"
export var score: int = 0
fn on_start() { self.persistent = true }
"#;

const LEVEL_SCRIPT: &str = r#"
fn on_destroy() {
    let m = world.find("Manager")
    m.position = vec3(7.0, 8.0, 9.0)
    m.add_tag("level1_done")
}
"#;

#[test]
fn on_destroy_changes_to_persistent_entities_are_kept() {
    let (_d, assets) = project(&[
        ("scripts/manager.spk", MANAGER),
        ("scripts/level.spk", LEVEL_SCRIPT),
        (
            "scenes/one.scene.ron",
            r#"(version: 2, entities: [
                (id: 1, name: "Manager", script: (path: "scripts/manager.spk")),
                (id: 2, name: "Level", script: (path: "scripts/level.spk")),
            ])"#,
        ),
        ("scenes/two.scene.ron", BASE),
    ]);
    let mut sim = start(assets, "scenes/one.scene.ron");
    sim.step_frames(2, DT);
    let m = find(&sim, "Manager");
    sim.state.requested_scene = Some("scenes/two.scene.ron".into());
    sim.step_frames(1, DT);
    assert!(
        messages(&sim, LogLevel::Error).is_empty(),
        "{:?}",
        messages(&sim, LogLevel::Error)
    );
    assert_eq!(sim.state.scene_path(), "scenes/two.scene.ron");
    let w = &sim.state.world;
    assert!(w.contains(m), "the manager keeps its id");
    assert_eq!(
        w.get::<Transform>(m).unwrap().translation.x,
        7.0,
        "position set in on_destroy"
    );
    assert!(w.get::<Tags>(m).unwrap().contains("level1_done"));
    assert!(sim.state.world.find_by_name("Level").is_none());
    assert_eq!(
        sim.state.world.find_by_name("Floor").map(|f| f > m),
        Some(true),
        "the incoming scene got fresh ids"
    );
}

#[test]
fn a_second_async_load_replaces_the_first_and_loads_can_be_cancelled() {
    let (_d, assets) = project(&[
        ("scenes/a.scene.ron", BASE),
        (
            "scenes/b.scene.ron",
            r#"(version: 2, entities: [(id: 1, name: "B")])"#,
        ),
        (
            "scenes/c.scene.ron",
            r#"(version: 2, entities: [(id: 1, name: "C")])"#,
        ),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.state.load_scene_async("scenes/b.scene.ron").unwrap();
    sim.state.load_scene_async("scenes/c.scene.ron").unwrap();
    assert_eq!(sim.state.scenes().loading(), Some("scenes/c.scene.ron"));
    sim.state.wait_for_scene_load();
    sim.step_frames(2, DT);
    assert_eq!(sim.state.scene_path(), "scenes/c.scene.ron");
    assert!(sim.state.world.find_by_name("B").is_none());
    assert!(!sim.state.is_loading_scene());
    // Cancelling keeps the running scene.
    assert!(!sim.state.cancel_scene_load_request());
    sim.state.load_scene_async("scenes/b.scene.ron").unwrap();
    assert!(sim.state.cancel_scene_load_request());
    assert!(!sim.state.is_loading_scene());
    sim.step_frames(3, DT);
    assert_eq!(sim.state.scene_path(), "scenes/c.scene.ron");
    assert!(
        sim.state
            .load_scene_async("scenes/missing.scene.ron")
            .is_err()
    );
}

#[test]
fn cancel_load_is_reachable_from_scripts() {
    let script = r#"
fn on_start() {
    scene.load_async("scenes/b.scene.ron")
    let cancelled = scene.cancel_load()
    print("cancelled " + str(cancelled) + " loading " + str(scene.is_loading()))
}
"#;
    let (_d, assets) = project(&[
        ("scripts/s.spk", script),
        (
            "scenes/a.scene.ron",
            r#"(version: 2, entities: [(id: 1, name: "S", script: (path: "scripts/s.spk"))])"#,
        ),
        ("scenes/b.scene.ron", BASE),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(3, DT);
    assert!(
        messages(&sim, LogLevel::Info)
            .iter()
            .any(|m| m.contains("cancelled true loading false")),
        "{:?}",
        messages(&sim, LogLevel::Info)
    );
    assert_eq!(sim.state.scene_path(), "scenes/a.scene.ron");
}

/// The pattern `docs/scripting-api.md` recommends for a persistent player
/// placed in every level.
const PLAYER: &str = r#"
fn on_start() {
    for other in world.find_all("player") {
        if other.id() != self.id() and other.persistent {
            world.destroy(self)
            return
        }
    }
    self.persistent = true
}
"#;

#[test]
fn the_documented_persistent_player_pattern_keeps_one_player() {
    let prefab = r#"(version: 2, root: 1, entities: [
        (id: 1, name: "Player", tags: ["player"], script: (path: "scripts/player.spk")),
        (id: 2, name: "Gun", parent: 1),
    ])"#;
    let level = |floor: &str| {
        format!(
            r#"(version: 2, entities: [
                (id: 1, name: "{floor}"),
                (id: 2, prefab_instance: (path: "prefabs/player.prefab.ron")),
            ])"#
        )
    };
    let (_d, assets) = project(&[
        ("prefabs/player.prefab.ron", prefab),
        ("scripts/player.spk", PLAYER),
        ("scenes/a.scene.ron", &level("Floor A")),
        ("scenes/b.scene.ron", &level("Floor B")),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(1, DT);
    let player = find(&sim, "Player");
    sim.state.requested_scene = Some("scenes/b.scene.ron".into());
    sim.step_frames(2, DT);
    assert!(messages(&sim, LogLevel::Error).is_empty());
    assert_eq!(named(&sim, "Player"), vec![player]);
    assert_eq!(named(&sim, "Gun").len(), 1);
    assert!(sim.state.world.find_by_name("Floor B").is_some());
}

/// A 2x1 Radiance HDR image (flat scanlines).
fn tiny_hdr() -> Vec<u8> {
    let mut b = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 2\n".to_vec();
    b.extend_from_slice(&[128, 128, 128, 129, 64, 64, 64, 129]);
    b
}

#[test]
fn asynchronous_loads_decode_the_environment_hdri_ahead_of_time() {
    let (dir, assets) = project(&[(
        "scenes/sky.scene.ron",
        r#"(version: 2, settings: (environment: (hdri: Some("sky.hdr"))), entities: [(id: 1, name: "X")])"#,
    )]);
    write(dir.path(), "sky.hdr", &tiny_hdr());
    let prepared = prepare_scene(&assets, "scenes/sky.scene.ron", Some(10.0), &|_| {}).unwrap();
    let env = prepared.decoded.iter().find_map(|a| match a {
        DecodedAsset::Environment { path, image } => Some((path.clone(), image.width)),
        _ => None,
    });
    assert_eq!(
        env,
        Some(("sky.hdr".to_string(), 2)),
        "{:?}",
        prepared.warnings
    );
    // Synchronous loads decode nothing ahead.
    let prepared = prepare_scene(&assets, "scenes/sky.scene.ron", None, &|_| {}).unwrap();
    assert!(prepared.decoded.is_empty());
}

#[test]
fn prefab_override_warnings_reach_the_log_when_a_scene_loads() {
    let scene = r#"(version: 2, entities: [
        (id: 1, prefab_instance: (path: "prefabs/rig.prefab.ron",
            overrides: {"2": (set: {"name": {"no_such_field": 1}})})),
    ])"#;
    let (_d, assets) = project(&[
        ("prefabs/rig.prefab.ron", RIG),
        ("scripts/hand.spk", HAND),
        ("scenes/s.scene.ron", scene),
    ]);
    let sim = start(assets, "scenes/s.scene.ron");
    let warnings = messages(&sim, LogLevel::Warn);
    assert!(
        warnings.iter().any(|m| m.contains("no_such_field")),
        "{warnings:?}"
    );
}
