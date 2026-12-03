//! Compile diagnostics as the editor, RPC clients and the console see them:
//! "did you mean" help and quick fixes for misspelt engine names, exact
//! columns for underlining, and warnings next to errors.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{Script, World};
use ember_runtime::{LogLevel, ScriptDiagnostic, ScriptRuntime, ScriptSeverity, Simulation};

fn assets(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

/// The single error of compiling `src` against the engine API.
fn error_of(src: &str) -> ScriptDiagnostic {
    let rt = ScriptRuntime::new(1_000_000).unwrap();
    let a = assets(&[]);
    let errs = rt
        .compile_in(a.as_ref(), "scripts/t.spk", src)
        .err()
        .unwrap();
    assert_eq!(errs.len(), 1, "{errs:?}");
    errs.into_iter().next().unwrap()
}

/// The text a diagnostic underlines (`line`, `col..end_col`).
fn underlined(src: &str, d: &ScriptDiagnostic) -> String {
    let line = src.lines().nth(d.line as usize - 1).unwrap();
    line.chars()
        .skip(d.col as usize - 1)
        .take((d.end_col - d.col) as usize)
        .collect()
}

#[test]
fn misspelt_engine_names_get_help_and_a_quick_fix() {
    for (src, typo, fix) in [
        ("var s: string = \"a\"\n", "string", "str"),
        (
            "fn on_start() { let a: Vector3 = vec3(0, 0, 0) }\n",
            "Vector3",
            "vec3",
        ),
        (
            "fn on_start() { self.positon = vec3(0, 0, 0) }\n",
            "positon",
            "position",
        ),
        (
            "fn on_start() { inptu.key_down(\"a\") }\n",
            "inptu",
            "input",
        ),
        ("fn on_start() { world.fnd(\"x\") }\n", "fnd", "find"),
        ("fn on_start() { print(math.sqr(2.0)) }\n", "sqr", "sqrt"),
        (
            "fn on_start() { self.add_charcter_controller() }\n",
            "add_charcter_controller",
            "add_character_controller",
        ),
        (
            "fn on_start() { self.move_and_slid(vec3(0, 0, 0), 0.1) }\n",
            "move_and_slid",
            "move_and_slide",
        ),
        (
            "fn show_message(t: str) { }\nfn on_start() { show_mesage(\"x\") }\n",
            "show_mesage",
            "show_message",
        ),
        (
            "fn on_start() {\n    let speed = 1.0\n    print(sped)\n}\n",
            "sped",
            "speed",
        ),
    ] {
        let d = error_of(src);
        assert_eq!(d.severity, ScriptSeverity::Error);
        assert!(d.is_error());
        assert_eq!(underlined(src, &d), typo, "{src}");
        assert_eq!(d.suggestion.as_deref(), Some(fix), "{src}");
        assert_eq!(d.help, vec![format!("did you mean `{fix}`?")], "{src}");
        assert!(
            d.rendered.contains(&format!("help: did you mean `{fix}`?")),
            "{}",
            d.rendered
        );
    }
}

#[test]
fn diagnostics_serialize_for_rpc_clients() {
    let d = error_of("fn on_start() {\n    let speed = 1.0\n    print(sped)\n}\n");
    let v = serde_json::to_value(&d).unwrap();
    assert_eq!(v["severity"], "error");
    assert_eq!(v["line"], 3);
    assert_eq!(v["col"], 11);
    assert_eq!(v["end_col"], 15);
    assert_eq!(v["suggestion"], "speed");
    assert_eq!(v["help"][0], "did you mean `speed`?");
}

#[test]
fn columns_count_characters() {
    // The string before the typo has multi-byte characters.
    let src = "fn on_start() { print(\"héllo wörld\" + nme) }\n";
    let d = error_of(src);
    assert_eq!(underlined(src, &d), "nme");
    assert_eq!(d.end_col - d.col, 3);
}

#[test]
fn lint_reports_warnings_of_scripts_that_compile() {
    let rt = ScriptRuntime::new(1_000_000).unwrap();
    let a = assets(&[]);
    let src = "fn on_updte(dt: float) { }\n";
    // compile_in succeeds, so the warning is only visible through lint_in.
    assert!(rt.compile_in(a.as_ref(), "scripts/t.spk", src).is_ok());
    let (module, diags) = rt.lint_in(a.as_ref(), "scripts/t.spk", src);
    assert!(module.is_some());
    assert_eq!(diags.len(), 1, "{diags:?}");
    let w = &diags[0];
    assert_eq!(w.severity, ScriptSeverity::Warning);
    assert!(!w.is_error());
    assert_eq!(underlined(src, w), "on_updte");
    assert_eq!(w.suggestion.as_deref(), Some("on_update"));
    // A failing compile returns no module and its errors.
    let (module, diags) = rt.lint_in(a.as_ref(), "scripts/t.spk", "fn on_start() { x }\n");
    assert!(module.is_none());
    assert!(diags.iter().any(ScriptDiagnostic::is_error));
}

#[test]
fn the_console_shows_help_and_warnings() {
    let mut w = World::new();
    let a = w.spawn_named("Typo");
    w.insert(a, Script::new("scripts/typo.spk")).unwrap();
    let b = w.spawn_named("Broken");
    w.insert(b, Script::new("scripts/broken.spk")).unwrap();
    let scene = SceneFile::from_world(&w, "Test", SceneSettings::default());
    let files = [
        ("scripts/typo.spk", "fn on_updte(dt: float) { }\n"),
        (
            "scripts/broken.spk",
            "fn on_start() {\n    self.positon = vec3(0, 0, 0)\n}\n",
        ),
    ];
    let mut sim = Simulation::new(
        &scene,
        assets(&files),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.step_frames(2, 1.0 / 60.0);
    let entries: Vec<_> = sim.state.log.entries().cloned().collect();
    let warning = entries
        .iter()
        .find(|e| e.source == "scripts/typo.spk")
        .unwrap_or_else(|| panic!("{entries:?}"));
    assert_eq!(warning.level, LogLevel::Warn);
    assert!(
        warning.message.contains("did you mean `on_update`?"),
        "{}",
        warning.message
    );
    let error = entries
        .iter()
        .find(|e| e.source == "scripts/broken.spk")
        .unwrap_or_else(|| panic!("{entries:?}"));
    assert_eq!(error.level, LogLevel::Error);
    assert!(
        error.message.contains("help: did you mean `position`?"),
        "{}",
        error.message
    );
    // The warning is logged once, not every frame.
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.source == "scripts/typo.spk")
            .count(),
        1
    );
    assert_eq!(sim.scripts().diagnostics("scripts/typo.spk").len(), 1);
}
