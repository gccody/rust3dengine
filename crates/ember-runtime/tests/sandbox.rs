//! Runs the sandbox project — the scene that exercises every engine feature —
//! headless, and checks the in-script API test results.

use std::path::PathBuf;
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::spark::{Value, render_all};
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

fn sandbox_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox")
}

#[test]
fn every_sandbox_script_compiles() {
    let assets = FsAssetSource::new(sandbox_dir());
    let runtime = ScriptRuntime::new(1_000_000).expect("registry builds");
    let diags = runtime.check_all(&assets);
    assert!(
        diags.is_empty(),
        "{}",
        diags
            .iter()
            .map(|d| d.rendered.clone())
            .collect::<Vec<_>>()
            .join("\n")
    );
    let scripts = assets
        .list()
        .into_iter()
        .filter(|p| p.ends_with(".spk"))
        .count();
    assert!(
        scripts >= 8,
        "expected the sandbox scripts, found {scripts}"
    );
}

#[test]
fn sandbox_scene_passes_api_test() {
    let dir = sandbox_dir();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.configure_audio(&manifest.audio);
    // The API test is switched off in the scene so newcomers pressing Play
    // see the sandbox without test output; the test switches it on.
    let api = sim
        .state
        .world
        .find_by_name("API Test")
        .expect("API Test entity");
    assert!(
        !sim.state.world.is_active(api),
        "the API test must be inactive in the shipped scene"
    );
    sim.state.world.set_active(api, true).unwrap();
    sim.start();
    sim.step_frames(150, 1.0 / 60.0);

    let errors: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect();
    let prints: Vec<String> = sim.state.log.entries().map(|e| e.message.clone()).collect();
    assert!(
        errors.is_empty(),
        "errors:\n{}\nlog:\n{}",
        errors.join("\n"),
        prints.join("\n")
    );

    let export = |name: &str| sim.state.script_export(api, name);
    assert_eq!(
        export("completed"),
        Some(Value::Bool(true)),
        "log:\n{}",
        prints.join("\n")
    );
    assert_eq!(
        export("failures"),
        Some(Value::Int(0)),
        "log:\n{}",
        prints.join("\n")
    );
    let checks = export("checks").and_then(|v| v.as_int()).unwrap();
    assert!(checks > 80, "only {checks} checks ran");
    // Headless there is no monitor and no display scaling; the script
    // itself only checks what also holds in a window.
    assert_eq!(export("resolutions_seen"), Some(Value::Int(0)));
    assert_eq!(export("scale_seen"), Some(Value::Float(1.0)));

    // Gameplay side effects: the spawner produced crates, physics ran.
    assert!(!sim.state.world.find_by_tag("crate").is_empty());
    let player = sim.state.world.find_by_name("Player").unwrap();
    let y = sim.state.world.global_transform(player).translation().y;
    assert!(
        (0.5..2.0).contains(&y),
        "player rests on the floor, y = {y}"
    );
    assert!(
        !sim.state.ui.is_empty(),
        "the API test draws a HUD every frame"
    );
}

/// Pressing Play in the sandbox shows the scene, not the API test: no test
/// output in the console, no test HUD, no errors.
#[test]
fn sandbox_plays_without_test_output() {
    let dir = sandbox_dir();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.configure_audio(&manifest.audio);
    sim.start();
    sim.step_frames(90, 1.0 / 60.0);
    let log: Vec<String> = sim
        .state
        .log
        .entries()
        .map(|e| format!("[{}] {:?} {}", e.source, e.level, e.message))
        .collect();
    assert!(
        !log.iter()
            .any(|l| l.contains("api_test") || l.contains("FAIL")),
        "{log:#?}"
    );
    assert!(
        !sim.state.log.entries().any(|e| e.level == LogLevel::Error),
        "{log:#?}"
    );
    let api = sim.state.world.find_by_name("API Test").unwrap();
    assert!(
        !matches!(sim.state.script_export(api, "checks"), Some(Value::Int(n)) if n > 0),
        "the API test did not run"
    );
    assert!(
        sim.state.world.find_by_name("Probe Button").is_none(),
        "the API test's UI probe is not on screen"
    );
}

/// The mixer demo's readout is a debug overlay: hidden while playing until
/// H shows it, and H hides it again.
#[test]
fn the_mixer_readout_starts_hidden_and_h_toggles_it() {
    use ember_runtime::core::input::Key;
    use ember_runtime::hud::UiCommand;
    let dir = sandbox_dir();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.configure_audio(&manifest.audio);
    sim.start();
    let readout = |sim: &Simulation| {
        sim.hud_commands()
            .iter()
            .any(|c| matches!(c, UiCommand::Text { text, .. } if text.starts_with("Mixer")))
    };
    sim.step_frames(20, 1.0 / 60.0);
    assert!(!readout(&sim), "the readout is off by default");
    let press = |sim: &mut Simulation| {
        sim.state.input.press_key(Key::H);
        sim.step_frames(1, 1.0 / 60.0);
        sim.state.input.release_key(Key::H);
        sim.step_frames(1, 1.0 / 60.0);
    };
    press(&mut sim);
    assert!(readout(&sim), "H shows the readout");
    press(&mut sim);
    assert!(!readout(&sim), "H hides it again");
}

/// Type-checks every ```spark block of a Markdown file against the engine's
/// API and returns how many there were; panics listing every example that
/// fails to compile or compiles with warnings. Blocks without a function
/// are API listings and are wrapped in an `on_update` hook.
fn compile_doc_snippets(runtime: &ScriptRuntime, doc: &str) -> usize {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Normalize line endings (Windows checkouts may use CRLF).
    let text = std::fs::read_to_string(root.join(doc))
        .unwrap()
        .replace("\r\n", "\n");
    let mut rest = text.as_str();
    let mut checked = 0;
    let mut problems = Vec::new();
    while let Some(start) = rest.find("```spark\n") {
        let body = &rest[start + 9..];
        let end = body.find("```").expect("unterminated code block");
        let code = &body[..end];
        let listing = !code.contains("fn ");
        let source = if listing {
            format!("fn on_update(dt: float) {{\n{code}\n}}")
        } else {
            code.to_string()
        };
        match runtime.compile(&format!("{doc}#{checked}"), &source) {
            Err(diags) => problems.push(format!(
                "example in {doc} does not compile:\n{}\n{}",
                source,
                diags
                    .iter()
                    .map(|d| d.rendered.clone())
                    .collect::<Vec<_>>()
                    .join("\n")
            )),
            // Readers copy examples verbatim: they must not show warnings
            // either. An API listing (wrapped above) introduces variables
            // for the reader's own code, so only those may go unused.
            Ok(module) => {
                let warnings: Vec<_> = module
                    .warnings()
                    .iter()
                    .filter(|w| !(listing && w.message.starts_with("unused variable")))
                    .cloned()
                    .collect();
                if !warnings.is_empty() {
                    problems.push(format!(
                        "example in {doc} compiles with warnings:\n{source}\n{}",
                        render_all(&warnings, &source, doc)
                    ));
                }
            }
        }
        checked += 1;
        rest = &body[end + 3..];
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
    checked
}

/// Every ```spark block in the user-facing docs must compile against the
/// real engine API, so documentation can never drift from the bindings.
#[test]
fn documentation_examples_compile() {
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let mut checked = 0;
    for doc in [
        "README.md",
        "docs/scripting-api.md",
        "docs/sound.md",
        "docs/animation.md",
        "docs/multiplayer.md",
        ".claude/skills/spark-scripting/SKILL.md",
    ] {
        checked += compile_doc_snippets(&runtime, doc);
    }
    assert!(checked >= 3, "found only {checked} examples");
}

/// The tutorial's scripts are typed in by newcomers: every one must work.
#[test]
fn getting_started_examples_compile() {
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let checked = compile_doc_snippets(&runtime, "docs/getting-started.md");
    assert!(checked >= 4, "found only {checked} examples");
}

/// The Lua cheat sheet promises that every Spark example compiles.
#[test]
fn lua_cheat_sheet_examples_compile() {
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let checked = compile_doc_snippets(&runtime, "docs/spark/coming-from-lua.md");
    assert!(checked >= 12, "found only {checked} examples");
}

/// The sandbox player is driven by input actions: the left stick of any
/// gamepad and the keyboard both walk, Space (or South) jumps.
#[test]
fn sandbox_player_walks_and_jumps_with_actions() {
    use ember_runtime::core::input::{GamepadAxis, GamepadButton, Key};

    let dir = sandbox_dir();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.configure_audio(&manifest.audio);
    assert!(
        sim.state.actions.map().get("move").is_some(),
        "input.ron loaded"
    );
    let player = sim.state.world.find_by_name("Player").unwrap();
    let pos = |sim: &Simulation| sim.state.world.global_transform(player).translation();
    sim.step_frames(60, 1.0 / 60.0); // land

    // Stick up walks forward (-Z).
    let pad = sim.state.input.connect_gamepad("Test Pad").unwrap();
    let start = pos(&sim);
    sim.state
        .input
        .set_gamepad_axis(pad, GamepadAxis::LeftY, 1.0)
        .unwrap();
    sim.step_frames(40, 1.0 / 60.0);
    assert!(pos(&sim).z < start.z - 0.5, "{start} -> {}", pos(&sim));
    sim.state
        .input
        .set_gamepad_axis(pad, GamepadAxis::LeftY, 0.0)
        .unwrap();

    // The keyboard works at the same time: D walks right (+X).
    let start = pos(&sim);
    sim.state.input.press_key(Key::D);
    sim.step_frames(40, 1.0 / 60.0);
    sim.state.input.release_key(Key::D);
    assert!(pos(&sim).x > start.x + 0.5, "{start} -> {}", pos(&sim));
    sim.step_frames(60, 1.0 / 60.0);

    // A jump press on the pad, during frames shorter than a physics step,
    // still jumps exactly once.
    let ground = pos(&sim).y;
    sim.state
        .input
        .press_gamepad_button(pad, GamepadButton::South)
        .unwrap();
    sim.frame(0.005);
    sim.state
        .input
        .release_gamepad_button(pad, GamepadButton::South)
        .unwrap();
    let mut peak = ground;
    for _ in 0..40 {
        sim.frame(1.0 / 60.0);
        peak = peak.max(pos(&sim).y);
    }
    assert!(peak > ground + 0.3, "jumped: {ground} -> {peak}");
    let errors: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

/// The sandbox player is a character controller: it walks up the four
/// 0.2 m steps onto the terrace and up the 35° ramp, and respawns (with its
/// fall stopped) after falling off the world.
#[test]
fn sandbox_player_climbs_steps_and_the_steep_ramp() {
    use ember_runtime::core::Transform;
    use ember_runtime::core::glam::Vec3;
    use ember_runtime::core::input::Key;

    let dir = sandbox_dir();
    let manifest = ProjectManifest::load(&dir).unwrap();
    let assets: Arc<dyn AssetSource> = Arc::new(FsAssetSource::new(&dir));
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.configure_audio(&manifest.audio);
    let player = sim.state.world.find_by_name("Player").unwrap();
    let pos = |sim: &Simulation| sim.state.world.global_transform(player).translation();
    let place = |sim: &mut Simulation, at: Vec3| {
        sim.state
            .world
            .insert(player, Transform::from_translation(at))
            .unwrap();
        sim.step_frames(15, 1.0 / 60.0);
    };
    let walk = |sim: &mut Simulation, key: Key, done: &dyn Fn(Vec3) -> bool| {
        sim.state.input.press_key(key);
        for _ in 0..240 {
            if done(sim.state.world.global_transform(player).translation()) {
                break;
            }
            sim.step_frames(1, 1.0 / 60.0);
        }
        sim.state.input.release_key(key);
        sim.step_frames(20, 1.0 / 60.0);
    };
    sim.step_frames(10, 1.0 / 60.0);

    place(&mut sim, Vec3::new(7.5, 1.0, 0.0));
    walk(&mut sim, Key::D, &|p| p.x > 11.0);
    let at = pos(&sim);
    assert!(
        (at.y - 1.8).abs() < 0.08,
        "on the terrace by the steps: {at}"
    );

    place(&mut sim, Vec3::new(7.5, 1.0, -3.5));
    walk(&mut sim, Key::D, &|p| p.x > 11.0);
    let at = pos(&sim);
    assert!(
        (at.y - 1.8).abs() < 0.08,
        "on the terrace by the ramp: {at}"
    );

    // Off the edge of the world: respawned above the start, not still
    // falling at full speed.
    place(&mut sim, Vec3::new(40.0, 1.0, 0.0));
    sim.step_frames(150, 1.0 / 60.0);
    let at = pos(&sim);
    assert!(at.y > -1.0 && at.y < 4.0, "respawned: {at}");
    let errors: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}
