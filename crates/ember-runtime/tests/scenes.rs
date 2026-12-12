//! Runtime scene management: atomic switches, `on_destroy` on scene change,
//! persistent entities, additive and asynchronous loading, linked prefab
//! instances in running scenes and asset hot reload.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, FieldValue, Name, Persistent, Script, World};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

const COUNTER: &str = r#"
export var frames: int = 0
export var starts: int = 0
export var target: entity
fn on_start() {
    starts += 1
    print("start " + self.name)
}
fn on_update(dt: float) { frames += 1 }
fn on_destroy() { print("destroy " + self.name) }
"#;

/// A project folder with the given text files.
fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, Arc<dyn AssetSource>) {
    let dir = tempfile::tempdir().unwrap();
    for (p, text) in files {
        write(dir.path(), p, text.as_bytes());
    }
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
    (dir, assets)
}

/// Writes a file and gives it a modification time later than any earlier
/// write (so change detection never depends on the clock's resolution).
fn write(root: &Path, path: &str, bytes: &[u8]) {
    let full: PathBuf = root.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    let previous = std::fs::metadata(&full).and_then(|m| m.modified()).ok();
    std::fs::write(&full, bytes).unwrap();
    let t = previous
        .map(|t| t + Duration::from_secs(5))
        .unwrap_or_else(SystemTime::now);
    std::fs::File::options()
        .write(true)
        .open(&full)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

fn scene_text(build: impl FnOnce(&mut World)) -> String {
    let mut w = World::new();
    build(&mut w);
    SceneFile::from_world(&w, "Test", SceneSettings::default())
        .to_ron()
        .unwrap()
}

fn scripted(w: &mut World, name: &str, path: &str) -> EntityId {
    let id = w.spawn_named(name);
    w.insert(id, Script::new(path)).unwrap();
    id
}

/// Scene A: a persistent manager pointing at an enemy, the enemy, and a
/// plain counter.
fn scene_a() -> String {
    scene_text(|w| {
        let manager = scripted(w, "Manager", "scripts/counter.spk");
        let enemy = scripted(w, "Enemy", "scripts/counter.spk");
        scripted(w, "Plain", "scripts/counter.spk");
        let mut s = Script::new("scripts/counter.spk");
        s.fields.insert("target".into(), FieldValue::Entity(enemy));
        w.insert(manager, s).unwrap();
        w.insert(manager, Persistent {}).unwrap();
        let child = w.spawn_named("Manager Child");
        w.set_parent(child, Some(manager)).unwrap();
    })
}

/// Scene B: entities whose ids collide with scene A's.
fn scene_b() -> String {
    scene_text(|w| {
        let a = scripted(w, "B1", "scripts/counter.spk");
        let b = w.spawn_named("B2");
        let mut s = Script::new("scripts/counter.spk");
        s.fields.insert("target".into(), FieldValue::Entity(b));
        w.insert(a, s).unwrap();
    })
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

fn count(sim: &Simulation, message: &str) -> usize {
    sim.state
        .log
        .entries()
        .filter(|e| e.message == message)
        .count()
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

fn int_export(sim: &Simulation, id: EntityId, name: &str) -> i64 {
    match sim.state.script_export(id, name) {
        Some(Value::Int(i)) => i,
        other => panic!("{name}: {other:?}"),
    }
}

fn find(sim: &Simulation, name: &str) -> EntityId {
    sim.state
        .world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no entity {name}"))
}

#[test]
fn persistent_entities_survive_scene_load_and_on_destroy_runs_once() {
    let (_dir, assets) = project(&[
        ("scripts/counter.spk", COUNTER),
        ("scenes/a.scene.ron", &scene_a()),
        ("scenes/b.scene.ron", &scene_b()),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(3, DT);
    let manager = find(&sim, "Manager");
    let child = find(&sim, "Manager Child");
    let enemy = find(&sim, "Enemy");
    assert_eq!(int_export(&sim, manager, "frames"), 3);
    assert_eq!(sim.state.scene_path(), "scenes/a.scene.ron");

    sim.state.requested_scene = Some("scenes/b.scene.ron".into());
    sim.step_frames(1, DT);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    assert_eq!(sim.state.scene_path(), "scenes/b.scene.ron");
    // on_destroy ran exactly once for every script that went away, and not
    // for the persistent manager.
    assert_eq!(count(&sim, "destroy Enemy"), 1);
    assert_eq!(count(&sim, "destroy Plain"), 1);
    assert_eq!(count(&sim, "destroy Manager"), 0);
    sim.step_frames(5, DT);
    assert_eq!(count(&sim, "destroy Enemy"), 1);

    // The manager kept its id, its child, its script state and did not
    // start again.
    assert_eq!(find(&sim, "Manager"), manager);
    assert_eq!(sim.state.world.parent(child), Some(manager));
    assert_eq!(int_export(&sim, manager, "starts"), 1);
    assert_eq!(int_export(&sim, manager, "frames"), 9);
    assert_eq!(count(&sim, "start Manager"), 1);
    // Its reference to the old enemy now reads as destroyed instead of
    // naming an entity of the new scene.
    assert_eq!(
        sim.state.script_export(manager, "target"),
        Some(Value::Entity(enemy.0))
    );
    assert!(!sim.state.is_alive(enemy));
    // Scene B's entities got fresh ids; its internal reference followed.
    let b1 = find(&sim, "B1");
    let b2 = find(&sim, "B2");
    assert!(b1 > child && b2 > child, "{b1} {b2} vs {child}");
    assert_eq!(
        sim.state.script_export(b1, "target"),
        Some(Value::Entity(b2.0))
    );
    assert_eq!(count(&sim, "start B1"), 1);
    assert!(sim.state.world.find_by_name("Enemy").is_none());
}

#[test]
fn without_persistent_entities_scene_ids_are_kept() {
    let (_dir, assets) = project(&[
        ("scripts/counter.spk", COUNTER),
        ("scenes/b.scene.ron", &scene_b()),
        ("scenes/c.scene.ron", &scene_b()),
    ]);
    let mut sim = start(assets, "scenes/b.scene.ron");
    sim.step_frames(1, DT);
    sim.state.requested_scene = Some("scenes/c.scene.ron".into());
    sim.step_frames(1, DT);
    assert_eq!(find(&sim, "B1"), EntityId(1));
    assert_eq!(count(&sim, "destroy B1"), 1);
    assert_eq!(count(&sim, "start B1"), 2);
}

#[test]
fn a_failing_scene_load_keeps_the_running_scene() {
    let (_dir, assets) = project(&[
        ("scripts/counter.spk", COUNTER),
        ("scenes/a.scene.ron", &scene_a()),
        (
            "scenes/broken.scene.ron",
            "(version: 2, entities: [(id: 1), (id: 1)])",
        ),
        (
            "scenes/garbage.scene.ron",
            "(version: 2, entities: [(id: )])",
        ),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(2, DT);
    let before = sim.state.world.entities();
    let plain = find(&sim, "Plain");
    for path in ["scenes/broken.scene.ron", "scenes/garbage.scene.ron"] {
        sim.state.requested_scene = Some(path.into());
        sim.step_frames(1, DT);
        assert_eq!(sim.state.world.entities(), before);
        assert!(
            errors(&sim).iter().any(|e| e.contains(path)),
            "{:?}",
            errors(&sim)
        );
    }
    assert_eq!(count(&sim, "destroy Plain"), 0);
    sim.step_frames(1, DT);
    assert_eq!(
        int_export(&sim, plain, "frames"),
        5,
        "the old scene keeps running"
    );
    assert_eq!(sim.state.scene_path(), "scenes/a.scene.ron");

    // The same through the API.
    let mut bad = SceneFile::new("Bad");
    bad.entities = SceneFile::from_ron("(version: 2, entities: [(id: 4)])")
        .unwrap()
        .entities;
    bad.entities.push(bad.entities[0].clone());
    assert!(sim.load_scene(&bad).is_err());
    assert_eq!(sim.state.world.entities(), before);
    assert_eq!(sim.scene_switches(), 0, "failed loads switch nothing");
}

#[test]
fn scripts_switch_scenes_and_scene_load_validates() {
    let switcher = r#"
export var frames: int = 0
fn on_update(dt: float) {
    frames += 1
    if frames == 2 { scene.load("scenes/b.scene.ron") }
}
"#;
    let (_dir, assets) = project(&[
        ("scripts/switcher.spk", switcher),
        ("scripts/counter.spk", COUNTER),
        (
            "scenes/a.scene.ron",
            &scene_text(|w| {
                scripted(w, "Switcher", "scripts/switcher.spk");
            }),
        ),
        ("scenes/b.scene.ron", &scene_b()),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(1, DT);
    assert_eq!(sim.scene_switches(), 0);
    sim.step_frames(2, DT);
    assert!(sim.state.world.find_by_name("B1").is_some());
    assert!(sim.state.world.find_by_name("Switcher").is_none());
    // The player sees the switch and keeps its loading time out of the clock.
    assert_eq!(sim.scene_switches(), 1);
}

#[test]
fn additive_scenes_load_next_to_the_running_one_and_unload() {
    let (_dir, assets) = project(&[
        ("scripts/counter.spk", COUNTER),
        ("scenes/a.scene.ron", &scene_a()),
        ("scenes/b.scene.ron", &scene_b()),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(1, DT);
    let before = sim.state.world.len();
    let h = sim.state.load_additive("scenes/b.scene.ron").unwrap();
    let h2 = sim.state.load_additive("scenes/b.scene.ron").unwrap();
    assert_ne!(h, h2);
    assert_eq!(sim.state.world.len(), before + 4);
    sim.step_frames(1, DT);
    // Both copies started and reference their own B2.
    assert_eq!(count(&sim, "start B1"), 2);
    let b1s: Vec<EntityId> = sim
        .state
        .world
        .entities()
        .into_iter()
        .filter(|e| sim.state.world.name(*e) == "B1")
        .collect();
    assert_eq!(b1s.len(), 2);
    for b1 in &b1s {
        let Some(Value::Entity(t)) = sim.state.script_export(*b1, "target") else {
            panic!("no target");
        };
        assert_eq!(sim.state.world.name(EntityId(t)), "B2");
    }
    assert_ne!(
        sim.state.script_export(b1s[0], "target"),
        sim.state.script_export(b1s[1], "target")
    );
    assert_eq!(sim.state.scenes().additive().len(), 2);
    // Unloading destroys that scene's entities (on_destroy runs).
    sim.state.unload_scene(h).unwrap();
    sim.step_frames(1, DT);
    assert_eq!(count(&sim, "destroy B1"), 1);
    assert_eq!(sim.state.world.len(), before + 2);
    assert!(sim.state.unload_scene(h).is_err());
    assert!(sim.state.load_additive("scenes/missing.scene.ron").is_err());
    assert!(sim.state.load_additive("../escape.scene.ron").is_err());
    // A main scene switch drops the remaining additive scene too.
    sim.state.requested_scene = Some("scenes/b.scene.ron".into());
    sim.step_frames(1, DT);
    assert!(sim.state.scenes().additive().is_empty());
    assert_eq!(count(&sim, "destroy B1"), 2);
}

#[test]
fn async_loading_reports_monotonic_progress_and_completes() {
    let (_dir, assets) = project(&[
        ("scripts/counter.spk", COUNTER),
        ("scenes/a.scene.ron", &scene_a()),
        ("scenes/b.scene.ron", &scene_b()),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(1, DT);
    assert!(!sim.state.is_loading_scene());
    assert_eq!(sim.state.scene_load_progress(), 1.0);
    sim.state.load_scene_async("scenes/b.scene.ron").unwrap();
    assert!(sim.state.is_loading_scene());
    // Requesting the scene that is already loading keeps that load.
    sim.state.load_scene_async("scenes/b.scene.ron").unwrap();
    assert_eq!(sim.state.scenes().loading(), Some("scenes/b.scene.ron"));
    let mut seen = vec![sim.state.scene_load_progress()];
    sim.step_frames(1, DT);
    seen.push(sim.state.scene_load_progress());
    sim.state.wait_for_scene_load();
    seen.push(sim.state.scene_load_progress());
    let mut frames = 0;
    while sim.state.is_loading_scene() {
        sim.step_frames(1, DT);
        seen.push(sim.state.scene_load_progress());
        frames += 1;
        assert!(frames < 5, "the switch happens at the end of a frame");
    }
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    assert_eq!(*seen.last().unwrap(), 1.0);
    assert_eq!(sim.state.scene_path(), "scenes/b.scene.ron");
    assert!(sim.state.world.find_by_name("B1").is_some());
    assert_eq!(count(&sim, "destroy Enemy"), 1);
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

#[test]
fn async_loading_waits_for_budgeted_gpu_uploads() {
    let crate_glb = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb"),
    )
    .unwrap();
    let (dir, assets) = project(&[
        ("scripts/counter.spk", COUNTER),
        ("scenes/a.scene.ron", &scene_b()),
        (
            "scenes/models.scene.ron",
            r#"(version: 2, entities: [(id: 1, name: "Crate", mesh_renderer: (mesh: Gltf(path: "models/crate.glb", node: 0)))])"#,
        ),
    ]);
    write(dir.path(), "models/crate.glb", &crate_glb);
    let mut sim = start(assets, "scenes/a.scene.ron");
    // A renderer drains the queue.
    sim.state.asset_uploads.attach_consumer();
    sim.state
        .load_scene_async("scenes/models.scene.ron")
        .unwrap();
    sim.state.wait_for_scene_load();
    sim.step_frames(1, DT);
    // The model was decoded off the main thread and waits for its upload;
    // the switch waits too.
    assert!(sim.state.is_loading_scene());
    assert_eq!(sim.state.asset_uploads.len(), 1);
    let p = sim.state.scene_load_progress();
    assert!((0.9..1.0).contains(&p), "{p}");
    sim.step_frames(2, DT);
    assert_eq!(sim.state.scene_path(), "scenes/a.scene.ron");
    let asset = sim.state.asset_uploads.pop().unwrap();
    assert_eq!(asset.path(), "models/crate.glb");
    assert!(asset.size_bytes() > 0);
    sim.step_frames(1, DT);
    assert!(!sim.state.is_loading_scene());
    assert_eq!(sim.state.scene_path(), "scenes/models.scene.ron");
}

#[test]
fn async_load_failures_keep_the_running_scene() {
    let (_dir, assets) = project(&[
        ("scripts/counter.spk", COUNTER),
        ("scenes/a.scene.ron", &scene_a()),
        (
            "scenes/broken.scene.ron",
            "(version: 2, entities: [(id: 0)])",
        ),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    assert!(
        sim.state
            .load_scene_async("scenes/missing.scene.ron")
            .is_err()
    );
    sim.state
        .load_scene_async("scenes/broken.scene.ron")
        .unwrap();
    sim.state.wait_for_scene_load();
    sim.step_frames(1, DT);
    assert!(!sim.state.is_loading_scene());
    assert!(
        errors(&sim).iter().any(|e| e.contains("broken.scene.ron")),
        "{:?}",
        errors(&sim)
    );
    assert!(sim.state.world.find_by_name("Enemy").is_some());
    assert_eq!(count(&sim, "destroy Enemy"), 0);
}

#[test]
fn scene_bindings_are_reachable_from_scripts() {
    let src = r#"
export var progress: float = 0.0
export var loading: bool = true
export var current: str = ""
export var handle: int = 0
export var loaded: bool = false
export var persistent: bool = false
fn on_start() {
    progress = scene.progress()
    loading = scene.is_loading()
    current = scene.current()
    handle = scene.load_additive("scenes/b.scene.ron")
    loaded = scene.is_loaded(handle)
    self.persistent = true
    persistent = self.persistent
}
"#;
    let (_dir, assets) = project(&[
        ("scripts/s.spk", src),
        ("scripts/counter.spk", COUNTER),
        (
            "scenes/a.scene.ron",
            &scene_text(|w| {
                scripted(w, "S", "scripts/s.spk");
            }),
        ),
        ("scenes/b.scene.ron", &scene_b()),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(1, DT);
    let s = find(&sim, "S");
    assert_eq!(
        sim.state.script_export(s, "progress"),
        Some(Value::Float(1.0))
    );
    assert_eq!(
        sim.state.script_export(s, "loading"),
        Some(Value::Bool(false))
    );
    assert_eq!(
        sim.state.script_export(s, "current"),
        Some(Value::str("scenes/a.scene.ron"))
    );
    assert_eq!(
        sim.state.script_export(s, "loaded"),
        Some(Value::Bool(true))
    );
    assert_eq!(
        sim.state.script_export(s, "persistent"),
        Some(Value::Bool(true))
    );
    assert!(sim.state.world.has::<Persistent>(s));
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

const PREFAB_V1: &str = r#"(version: 2, root: 1, entities: [
    (id: 1, name: "Bolt", tags: ["bolt"]),
    (id: 2, name: "Glow", parent: 1, point_light: (range: 3.0)),
])"#;

#[test]
fn linked_instances_expand_when_a_scene_starts() {
    let (_dir, assets) = project(&[
        ("prefabs/bolt.prefab.ron", PREFAB_V1),
        (
            "scenes/a.scene.ron",
            r#"(version: 2, entities: [
                (id: 5, prefab_instance: (path: "prefabs/bolt.prefab.ron", entities: {"1": 5, "2": 6},
                    overrides: {"1": (set: {"name": {"": "Big Bolt"}})})),
            ])"#,
        ),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(1, DT);
    let root = EntityId(5);
    assert_eq!(sim.state.world.name(root), "Big Bolt");
    assert_eq!(sim.state.world.children(root), vec![EntityId(6)]);
    assert_eq!(sim.state.world.name(EntityId(6)), "Glow");
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

#[test]
fn scene_changes_free_sounds_the_new_scene_does_not_use() {
    let (dir, assets) = project(&[
        (
            "scenes/a.scene.ron",
            r#"(version: 2, entities: [(id: 1, name: "Hum", audio_source: (path: "sounds/hum.wav", play_on_start: true))])"#,
        ),
        (
            "scenes/b.scene.ron",
            r#"(version: 2, entities: [(id: 1, name: "Beep", audio_source: (path: "sounds/beep.wav"))])"#,
        ),
    ]);
    write(dir.path(), "sounds/hum.wav", &wav(0.2));
    write(dir.path(), "sounds/beep.wav", &wav(0.1));
    let mut sim = start(assets, "scenes/a.scene.ron");
    sim.step_frames(1, DT);
    assert!(sim.state.audio.has_clip("sounds/hum.wav"));
    sim.state.load_scene_async("scenes/b.scene.ron").unwrap();
    sim.state.wait_for_scene_load();
    sim.step_frames(1, DT);
    assert_eq!(sim.state.scene_path(), "scenes/b.scene.ron");
    assert!(!sim.state.audio.has_clip("sounds/hum.wav"));
    assert!(
        sim.state.audio.has_clip("sounds/beep.wav"),
        "decoded by the loader thread"
    );
}

#[test]
fn hot_reload_picks_up_changed_prefabs_and_sounds() {
    let (dir, assets) = project(&[
        ("prefabs/bolt.prefab.ron", PREFAB_V1),
        ("scenes/a.scene.ron", &scene_text(|_| {})),
    ]);
    write(dir.path(), "sounds/a.wav", &wav(0.25));
    write(dir.path(), "sounds/bad.wav", b"not a sound");
    let mut sim = start(assets, "scenes/a.scene.ron");
    let first = sim
        .state
        .instantiate_prefab("prefabs/bolt.prefab.ron", Vec3::ZERO)
        .unwrap();
    assert_eq!(sim.state.world.name(first), "Bolt");
    ember_runtime::bindings::ensure_clip(&mut sim.state, "sounds/a.wav").unwrap();
    assert!(ember_runtime::bindings::ensure_clip(&mut sim.state, "sounds/bad.wav").is_err());
    assert!(sim.poll_asset_changes().is_empty());

    write(
        dir.path(),
        "prefabs/bolt.prefab.ron",
        PREFAB_V1.replace("\"Bolt\"", "\"Arrow\"").as_bytes(),
    );
    write(dir.path(), "sounds/a.wav", &wav(0.5));
    write(dir.path(), "sounds/bad.wav", &wav(0.1));
    let changed = sim.poll_asset_changes();
    assert_eq!(
        changed,
        vec![
            "prefabs/bolt.prefab.ron".to_string(),
            "sounds/a.wav".to_string(),
            "sounds/bad.wav".to_string()
        ]
    );
    let second = sim
        .state
        .instantiate_prefab("prefabs/bolt.prefab.ron", Vec3::ZERO)
        .unwrap();
    assert_eq!(sim.state.world.name(second), "Arrow");
    assert_eq!(
        sim.state.world.get::<Name>(first).unwrap().0,
        "Bolt",
        "placed copies are unlinked"
    );
    let d = sim.state.audio.clip_duration("sounds/a.wav").unwrap();
    assert!((d.as_secs_f32() - 0.5).abs() < 0.01, "{d:?}");
    assert!(
        sim.state.audio.has_clip("sounds/bad.wav"),
        "a failed load is retried"
    );
    assert!(sim.poll_asset_changes().is_empty());
}

#[test]
fn prefabs_that_scripts_name_are_loaded_before_their_first_spawn() {
    const SPAWNER: &str = r#"
var kinds = ["prefabs/bolt.prefab.ron", "prefabs/missing.prefab.ron"]
export var extra: str = ""
fn spawn(i: int) -> entity { return world.instantiate(kinds[i], vec3(0, 0, 0)) }
"#;
    let (dir, assets) = project(&[
        ("prefabs/bolt.prefab.ron", PREFAB_V1),
        (
            "prefabs/lamp.prefab.ron",
            r#"(version: 2, root: 1, entities: [(id: 1, name: "Lamp")])"#,
        ),
        ("scripts/spawner.spk", SPAWNER),
        (
            "scenes/a.scene.ron",
            &scene_text(|w| {
                let id = w.spawn_named("Spawner");
                let mut s = Script::new("scripts/spawner.spk");
                s.fields.insert(
                    "extra".into(),
                    FieldValue::Str("prefabs/lamp.prefab.ron".into()),
                );
                w.insert(id, s).unwrap();
            }),
        ),
    ]);
    let mut sim = start(assets, "scenes/a.scene.ron");
    // Named by a string constant and by a field: loaded (and expanded) while the scene
    // started, before anything spawned them. A name that does not load is no error
    // until something spawns it.
    let cached = sim.state.prefabs.cached_paths();
    assert_eq!(
        cached,
        vec![
            "prefabs/bolt.prefab.ron".to_string(),
            "prefabs/lamp.prefab.ron".to_string()
        ]
    );
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    let bolt = sim
        .state
        .instantiate_prefab("prefabs/bolt.prefab.ron", Vec3::ZERO)
        .unwrap();
    assert_eq!(sim.state.world.name(bolt), "Bolt");

    // A changed prefab is loaded again when the change is noticed, not by the next
    // spawn, and the next spawn uses it.
    write(
        dir.path(),
        "prefabs/bolt.prefab.ron",
        PREFAB_V1.replace("\"Bolt\"", "\"Arrow\"").as_bytes(),
    );
    assert_eq!(
        sim.poll_asset_changes(),
        vec!["prefabs/bolt.prefab.ron".to_string()]
    );
    assert!(
        sim.state
            .prefabs
            .cached_paths()
            .contains(&"prefabs/bolt.prefab.ron".to_string()),
        "loaded again"
    );
    let arrow = sim
        .state
        .instantiate_prefab("prefabs/bolt.prefab.ron", Vec3::ZERO)
        .unwrap();
    assert_eq!(sim.state.world.name(arrow), "Arrow");
    // Spawning the missing one still reports it.
    assert!(
        sim.state
            .instantiate_prefab("prefabs/missing.prefab.ron", Vec3::ZERO)
            .is_err()
    );
}

/// A mono 16-bit PCM WAV of silence.
fn wav(seconds: f32) -> Vec<u8> {
    let rate = 8000u32;
    let samples = (seconds * rate as f32) as u32;
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + samples * 2).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(samples * 2).to_le_bytes());
    b.resize(b.len() + samples as usize * 2, 0);
    b
}

#[test]
fn renderer_reloads_changed_assets_retries_failures_and_evicts() {
    use ember_runtime::render::{SceneRenderer, game_camera};
    use ember_runtime::renderer::GpuContext;
    use ember_runtime::renderer::wgpu::TextureFormat;
    use ember_runtime::scene_manager::{AssetUploadQueue, prepare_scene};
    let Ok(ctx) = GpuContext::new_headless() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let crate_glb = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb"),
    )
    .unwrap();
    let model_scene = r#"(version: 2, entities: [(id: 1, mesh_renderer: (mesh: Gltf(path: "models/crate.glb", node: 0)))])"#;
    let (dir, assets) = project(&[("scenes/m.scene.ron", model_scene)]);
    write(dir.path(), "models/crate.glb", &crate_glb);
    let world = SceneFile::from_ron(model_scene)
        .unwrap()
        .to_world()
        .unwrap();
    let settings = SceneSettings::default();
    let mut r = SceneRenderer::new(&ctx, TextureFormat::Rgba8UnormSrgb).unwrap();
    let draw = |r: &mut SceneRenderer, w: &World| {
        r.render_to_rgba(
            &ctx,
            w,
            &settings,
            assets.as_ref(),
            game_camera(w),
            &[],
            &[],
            32,
            32,
        )
        .unwrap();
    };
    draw(&mut r, &world);
    assert!(r.take_errors().is_empty());
    assert!(r.is_cached("models/crate.glb"));
    assert!(r.reload_changed_assets(assets.as_ref()).is_empty());

    // A broken file fails once and is not retried every frame...
    write(dir.path(), "models/crate.glb", b"broken");
    assert_eq!(
        r.reload_changed_assets(assets.as_ref()),
        vec!["models/crate.glb"]
    );
    draw(&mut r, &world);
    assert_eq!(r.take_errors().len(), 1);
    draw(&mut r, &world);
    assert!(r.take_errors().is_empty());
    // ...but is retried once the file is fixed.
    write(dir.path(), "models/crate.glb", &crate_glb);
    assert_eq!(
        r.reload_changed_assets(assets.as_ref()),
        vec!["models/crate.glb"]
    );
    draw(&mut r, &world);
    assert!(r.take_errors().is_empty());
    assert!(r.is_cached("models/crate.glb"));

    // Rendering another world frees what it does not use.
    draw(&mut r, &World::new());
    assert_eq!(r.cached_asset_count(), (0, 0));

    // Assets decoded by an asynchronous load are uploaded within a budget
    // (at least one asset per call).
    let prepared = prepare_scene(&assets, "scenes/m.scene.ron", Some(10.0), &|_| {}).unwrap();
    let mut queue = AssetUploadQueue::default();
    for asset in prepared.decoded {
        queue.push(asset);
    }
    assert_eq!(queue.len(), 1);
    assert!(!queue.has_consumer());
    assert_eq!(r.upload_pending(&ctx, assets.as_ref(), &mut queue, 1), 1);
    assert!(queue.has_consumer());
    assert!(queue.is_empty());
    assert_eq!(queue.progress(), 1.0);
    assert!(r.is_cached("models/crate.glb"));
    draw(&mut r, &world);
    assert!(r.take_errors().is_empty());
}

/// A host can make `scene.load` of a path use an in-memory scene instead of
/// the file (the editor's play mode: a restart restarts what is being
/// played, unsaved edits included). Other scenes still come from disk, and
/// `load_async` of the overridden path switches too.
#[test]
fn scene_overrides_replace_the_file_on_load() {
    const RESTART: &str = r#"
var frames = 0
fn on_update(dt: float) {
    frames += 1
    if frames == 2 { scene.load(scene.current()) }
}
"#;
    const RESTART_ASYNC: &str = r#"
var frames = 0
fn on_update(dt: float) {
    frames += 1
    if frames == 2 { scene.load_async(scene.current()) }
}
"#;
    let on_disk = scene_text(|w| {
        w.spawn_named("Saved");
    });
    let (_dir, assets) = project(&[
        ("scripts/restart.spk", RESTART),
        ("scripts/restart_async.spk", RESTART_ASYNC),
        ("scenes/main.scene.ron", &on_disk),
    ]);
    for script in ["scripts/restart.spk", "scripts/restart_async.spk"] {
        // The edited scene: not saved, with an entity the file lacks.
        let mut w = World::new();
        scripted(&mut w, "Restarter", script);
        w.spawn_named("Unsaved");
        let edited = SceneFile::from_world(&w, "Main", SceneSettings::default());
        let mut sim = Simulation::new(
            &edited,
            assets.clone(),
            Audio::silent(),
            &SimulationSettings::default(),
        )
        .unwrap();
        sim.set_scene_path("scenes/main.scene.ron");
        sim.set_scene_override("scenes/main.scene.ron", edited.clone())
            .unwrap();
        sim.start();
        sim.step_frames(6, DT);
        assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
        // (Each restarted scene restarts again two frames later.)
        assert!(
            count(&sim, "loaded scene scenes/main.scene.ron") >= 1,
            "{script}"
        );
        assert!(
            sim.state.world.find_by_name("Unsaved").is_some(),
            "{script}"
        );
        assert!(sim.state.world.find_by_name("Saved").is_none(), "{script}");
    }
    // Invalid paths are refused.
    let mut sim = start(assets, "scenes/main.scene.ron");
    let empty = SceneFile::from_world(&World::new(), "E", SceneSettings::default());
    assert!(sim.set_scene_override("../outside.ron", empty).is_err());
}
