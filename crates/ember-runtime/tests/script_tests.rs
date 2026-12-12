//! The Spark test runner (`ember_runtime::testing`): tests use the engine
//! API in a fresh game each, failures point at their line, broken files are
//! reported, editor code is skipped, and games never see the tests.

use std::sync::Arc;

use ember_runtime::Simulation;
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{Script, World};
use ember_runtime::testing::{TestSelection, discover, run_tests};

fn assets(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

const PLAYER: &str = "\
export var speed: float = 2.0
var moved = 0.0
fn on_update(dt: float) {
    moved += speed * dt
    self.position = vec3(moved, 0.0, 0.0)
}
test \"moves at its speed\" {
    on_update(0.5)
    on_update(0.5)
    assert_eq(moved, 2.0)
    assert_eq(self.position.x, 2.0)
    assert_eq(self.name, \"Test\")
}
test \"spawned entities stay in their test\" {
    assert(not world.find(\"Coin\").valid(), \"a fresh game\")
    let c = world.spawn(\"Coin\")
    assert(world.find(\"Coin\") == c)
    print(\"spawned\")
}
test \"again\" {
    assert(not world.find(\"Coin\").valid(), \"the coin of the last test is gone\")
}
test \"too slow\" {
    speed = 1.0
    on_update(1.0)
    check_far(moved)
}
fn check_far(x: float) {
    assert(x > 5.0, f\"only moved {x}\")
}
";

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("scripts/player.spk", PLAYER),
        (
            "scripts/broken.spk",
            "test \"x\" {\n    assert_eq(1, \"one\")\n}\n",
        ),
        ("scripts/plain.spk", "fn f() { }\n"),
        // Editor plugins run against the editor API: not game tests.
        ("editor/tool.spk", "test \"t\" { }\n"),
    ]
}

#[test]
fn tests_run_in_fresh_games_and_report_where_they_failed() {
    let a = assets(&files());
    let names: Vec<(String, String)> = discover(a.as_ref())
        .into_iter()
        .map(|c| (c.path, c.name))
        .collect();
    assert_eq!(
        names,
        [
            ("scripts/broken.spk".to_string(), "x".to_string()),
            ("scripts/player.spk".into(), "moves at its speed".into()),
            (
                "scripts/player.spk".into(),
                "spawned entities stay in their test".into()
            ),
            ("scripts/player.spk".into(), "again".into()),
            ("scripts/player.spk".into(), "too slow".into()),
        ]
    );
    let report = run_tests(
        Arc::clone(&a),
        &SimulationSettings::default(),
        &TestSelection::default(),
    );
    assert_eq!((report.passed, report.failed), (3, 1), "{report:#?}");
    assert!(!report.ok());
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].path, "scripts/broken.spk");
    assert_eq!(report.errors[0].line, 2);
    assert!(
        report.errors[0]
            .message
            .contains("expected `int`, found `str`"),
        "{}",
        report.errors[0].message
    );
    let spawned = &report.results[1];
    assert!(spawned.passed);
    assert_eq!(spawned.output, ["spawned"]);
    let slow = report.results.iter().find(|r| !r.passed).unwrap();
    assert_eq!(slow.case.name, "too slow");
    assert_eq!(
        slow.message.as_deref(),
        Some("assertion failed: only moved 1.0")
    );
    let where_: Vec<(&str, u32)> = slow
        .trace
        .iter()
        .map(|f| (f.function.as_str(), f.line))
        .collect();
    assert_eq!(where_, [("check_far", 29), ("test \"too slow\"", 26)]);
    // One test.
    let one = run_tests(
        a,
        &SimulationSettings::default(),
        &TestSelection {
            path: Some("scripts/player.spk".into()),
            name: Some("again".into()),
            filter: None,
        },
    );
    assert_eq!((one.passed, one.failed, one.errors.len()), (1, 0, 0));
}

#[test]
fn games_run_scripts_with_broken_tests() {
    // Play mode compiles without tests: a test that does not compile does
    // not stop the game.
    let a = assets(&[(
        "scripts/s.spk",
        "export var n: int = 0\nfn on_update(dt: float) { n += 1 }\ntest \"broken\" {\n    assert_eq(n, \"x\")\n}\n",
    )]);
    let mut w = World::new();
    let e = w.spawn_named("E");
    w.insert(e, Script::new("scripts/s.spk")).unwrap();
    let scene = SceneFile::from_world(&w, "T", SceneSettings::default());
    let mut sim =
        Simulation::new(&scene, a, Audio::silent(), &SimulationSettings::default()).unwrap();
    sim.frame(1.0 / 60.0);
    assert_eq!(
        sim.state.script_export(e, "n").and_then(|v| v.as_int()),
        Some(1)
    );
    let errors: Vec<_> = sim
        .state
        .log
        .entries()
        .filter(|l| l.level == ember_runtime::LogLevel::Error)
        .map(|l| l.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}
