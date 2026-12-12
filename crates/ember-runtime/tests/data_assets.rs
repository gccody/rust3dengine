//! Data assets in scripts: `data.load<Item>(path)` builds a typed struct
//! from a `.data.ron` file, missing and wrong-typed fields take the
//! struct's defaults, other structs' files are refused, and an edited file
//! reaches the running game through `on_data_changed`.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, Script, World};
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

const ITEMS: &str = r#"
enum Rarity { Common, Rare }
struct Stats { hp: int = 1, speed: float = 2.0 }
struct Item {
    name: str = "?"
    damage: int = 1
    weight: float = 1.0
    tint: color = vec3(1, 1, 1)
    rarity: Rarity = Rarity.Common
    stats: Stats
    tags: [str]
}
"#;

const USER: &str = r#"
import "scripts/items.spk" as items
export var summary: str = ""
export var reloads: int = 0
export var files: str = ""

fn describe() {
    let sword = data.load<items.Item>("items/sword.data.ron")
    summary = f"{sword.name} {sword.damage} {sword.weight} {sword.tint.y} {sword.rarity} {sword.stats.hp} {sword.stats.speed} {sword.tags.len()}"
}

fn on_start() {
    describe()
    files = str(data.list("items").len()) + " " + str(data.exists("items/sword.data.ron")) + " " + str(data.exists("items/none.data.ron"))
}

fn on_data_changed(path: str) {
    if path == "items/sword.data.ron" {
        reloads += 1
        describe()
    }
}
"#;

const SWORD: &str = r#"(
  script: "scripts/items.spk",
  schema: "Item",
  values: {
    "name": "Sword",
    "damage": 12,
    "weight": 3,
    "tint": [1.0, 0.5, 0.25],
    "rarity": "Rare",
    "stats": {"hp": 7},
    "tags": ["sharp", "iron"],
  },
)
"#;

fn game(dir: &std::path::Path) -> (Simulation, EntityId) {
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir));
    let mut w = World::new();
    let id = w.spawn_named("User");
    w.insert(id, Script::new("scripts/user.spk")).unwrap();
    let scene = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let mut s = Simulation::new(
        &scene,
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.start();
    let id = s.state.world.find_by_name("User").unwrap();
    (s, id)
}

fn write(dir: &std::path::Path, path: &str, text: &str) {
    let p = dir.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, text).unwrap();
}

fn export(s: &Simulation, id: EntityId, name: &str) -> Value {
    s.state.script_export(id, name).unwrap()
}

fn lines(s: &Simulation, level: LogLevel) -> Vec<String> {
    s.state
        .log
        .entries()
        .filter(|e| e.level == level)
        .map(|e| format!("{}: {}", e.source, e.message))
        .collect()
}

#[test]
fn scripts_load_typed_data_and_see_edits() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "scripts/items.spk", ITEMS);
    write(dir.path(), "scripts/user.spk", USER);
    write(dir.path(), "items/sword.data.ron", SWORD);
    write(
        dir.path(),
        "items/shield.data.ron",
        "(script: \"scripts/items.spk\", schema: \"Item\")",
    );
    let (mut s, id) = game(dir.path());
    s.frame(DT);
    assert_eq!(lines(&s, LogLevel::Error), Vec::<String>::new());
    assert_eq!(
        export(&s, id, "summary"),
        Value::str("Sword 12 3.0 0.5 Rarity.Rare 7 2.0 2"),
        "typed values; the int 3 is a float weight; stats.speed is its default"
    );
    assert_eq!(export(&s, id, "files"), Value::str("2 true false"));

    // Edited while running: the script hears of it and loads it again.
    let file = dir.path().join("items/sword.data.ron");
    std::fs::write(&file, SWORD.replace("12", "40").replace("\"Rare\"", "7")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(10))
        .unwrap();
    let changed = s.poll_asset_changes();
    assert!(
        changed.contains(&"items/sword.data.ron".to_string()),
        "{changed:?}"
    );
    assert_eq!(export(&s, id, "reloads"), Value::Int(1));
    assert_eq!(
        export(&s, id, "summary"),
        Value::str("Sword 40 3.0 0.5 Rarity.Common 7 2.0 2"),
        "a field of the wrong type takes its default"
    );
    let warnings = lines(&s, LogLevel::Warn);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("items/sword.data.ron") && w.contains(".rarity")),
        "{warnings:?}"
    );
}

#[test]
fn wrong_files_and_types_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "scripts/items.spk", ITEMS);
    write(
        dir.path(),
        "items/other.data.ron",
        "(script: \"scripts/w.spk\", schema: \"Weapon\")",
    );
    write(
        dir.path(),
        "scripts/user.spk",
        r#"
import "scripts/items.spk" as items
export var step: int = 0
fn on_update(dt: float) {
    step += 1
    if step == 1 { let a = data.load<items.Item>("items/other.data.ron") }
    if step == 2 { let b = data.load<items.Item>("items/missing.data.ron") }
    if step == 3 { let c = data.load<items.Item>("items/x.png") }
}
"#,
    );
    let (mut s, _) = game(dir.path());
    for _ in 0..3 {
        s.frame(DT);
    }
    let errors = lines(&s, LogLevel::Error).join("\n");
    assert!(
        errors.contains(
            "`items/other.data.ron` holds a `Weapon` (declared in scripts/w.spk), not a `Item`"
        ),
        "{errors}"
    );
    assert!(errors.contains("items/missing.data.ron"), "{errors}");
    assert!(errors.contains("is not a data asset path"), "{errors}");

    // Only structs, named in the call.
    let check = |src: &str| {
        let rt = ember_runtime::ScriptRuntime::new(1_000_000).unwrap();
        let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(dir.path()));
        match rt.compile_in(assets.as_ref(), "scripts/t.spk", src) {
            Ok(_) => String::new(),
            Err(d) => d
                .iter()
                .map(|d| d.message.clone())
                .collect::<Vec<_>>()
                .join("\n"),
        }
    };
    assert!(
        check("fn f() { let n = data.load<int>(\"a.data.ron\") }")
            .contains("a data asset holds a struct")
    );
    assert!(
        check("fn f() { let n = data.load(\"a.data.ron\") }").contains("needs the type it returns")
    );
    assert!(
        check("struct H { who: entity }\nfn f() { let n = data.load<H>(\"a.data.ron\") }")
            .contains("cannot hold it")
    );
    // The `data` asset type picks data files.
    assert_eq!(check("export var item: data = \"items/a.data.ron\""), "");
}
