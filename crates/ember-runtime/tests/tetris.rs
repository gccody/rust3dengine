//! Plays the Tetris example headless through simulated input.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::input::Key;
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::spark::Value;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;

fn start() -> Simulation {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/tetris");
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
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

fn tap(sim: &mut Simulation, key: Key) {
    sim.state.input.press_key(key);
    sim.step_frames(1, DT);
    sim.state.input.release_key(key);
    sim.step_frames(1, DT);
}

fn int(sim: &Simulation, name: &str) -> i64 {
    let game = sim.state.world.find_by_name("Game").unwrap();
    sim.state
        .script_export(game, name)
        .and_then(|v| v.as_int())
        .unwrap()
}

fn errors(sim: &Simulation) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect()
}

#[test]
fn board_is_built_and_pieces_fall() {
    let mut sim = start();
    let game = sim.state.world.find_by_name("Game").unwrap();
    assert_eq!(
        sim.state.world.children(game).len(),
        200,
        "one cube per cell"
    );
    assert_eq!(int(&sim, "pieces"), 1);
    // A piece locks after falling 20 rows at 0.6 s per row (~12 s).
    sim.step_frames(60 * 14, DT);
    assert!(int(&sim, "pieces") >= 2, "gravity locked the first piece");
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
}

#[test]
fn moving_rotating_and_hard_dropping_until_game_over() {
    let mut sim = start();
    let mut drops = 0;
    while sim
        .state
        .script_export(sim.state.world.find_by_name("Game").unwrap(), "game_over")
        != Some(Value::Bool(true))
    {
        // Vary placement so rows sometimes fill.
        let moves = drops % 9;
        tap(&mut sim, Key::Up);
        for _ in 0..moves {
            tap(
                &mut sim,
                if drops % 2 == 0 {
                    Key::Left
                } else {
                    Key::Right
                },
            );
        }
        tap(&mut sim, Key::Space);
        drops += 1;
        assert!(drops < 500, "game never ended");
    }
    assert!(int(&sim, "pieces") >= 10);
    assert!(int(&sim, "score") >= 2 * (int(&sim, "pieces") - 1));
    assert!(errors(&sim).is_empty(), "{:?}", errors(&sim));
    assert!(
        sim.state
            .log
            .entries()
            .any(|e| e.message.starts_with("GAME OVER"))
    );

    // R restarts.
    tap(&mut sim, Key::R);
    assert_eq!(int(&sim, "score"), 0);
    assert_eq!(int(&sim, "pieces"), 1);
}
