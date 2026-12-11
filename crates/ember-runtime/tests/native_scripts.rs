//! An export compiles the game's scripts to native code (`export_scripts`,
//! `docs/spark/aot.md`): the library ships where the player looks for it,
//! every module with code attaches when the player compiles the scripts
//! from the bundle, and the game plays exactly as it does in the
//! interpreter and JIT. Its own test binary: a loaded library stays loaded
//! for the rest of the process.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::pak::PakAssetSource;
use ember_runtime::core::project::ProjectManifest;
use ember_runtime::export::{ExportOptions, ExportTarget, export_game};
use ember_runtime::export_scripts::scripts_library_for_executable;
use ember_runtime::spark::aot;
use ember_runtime::{LogLevel, ScriptRuntime, Simulation};

const DT: f64 = 1.0 / 60.0;
const FRAMES: u32 = 240;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

/// Plays the startup scene from `assets` for [`FRAMES`] frames; returns a
/// digest of every entity's position and the errors logged.
fn play(assets: Arc<dyn AssetSource>) -> (u64, Vec<String>) {
    let manifest =
        ProjectManifest::from_ron(&assets.read_string("ember.project.ron").unwrap()).unwrap();
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::silent(),
        &manifest.simulation,
    )
    .unwrap();
    sim.start();
    sim.step_frames(FRAMES, DT);
    let mut h = DefaultHasher::new();
    for id in sim.state.world.entities() {
        let t = sim.state.world.global_transform(id).translation();
        (id, t.x.to_bits(), t.y.to_bits(), t.z.to_bits()).hash(&mut h);
    }
    let errors = sim
        .state
        .log
        .entries()
        .filter(|e| e.level == LogLevel::Error)
        .map(|e| e.message.clone())
        .collect();
    (h.finish(), errors)
}

#[test]
fn exported_scripts_run_as_native_code_and_play_the_same() {
    let Some(target) = ExportTarget::host() else {
        return;
    };
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/swarm");
    let work = tempfile::tempdir().unwrap();
    let project = work.path().join("swarm");
    copy_dir(&src, &project);

    // The reference: the project played in the interpreter and JIT
    // (before any library is loaded).
    let (reference, errors) = play(Arc::new(FsAssetSource::new(&project)));
    assert!(errors.is_empty(), "{errors:#?}");

    // This test's executable stands in for a player of this system.
    let player = std::env::current_exe().unwrap();
    let out = work.path().join("out");
    let report = export_game(
        &ExportOptions {
            project_dir: project.clone(),
            out_dir: out.clone(),
            player_binary: player,
            target,
            native_scripts: true,
        },
        |_| Vec::new(),
    )
    .unwrap();
    let Some(native) = report.native_scripts.clone() else {
        // No C compiler here (or no native-code tier): the export says so
        // and still ships the game.
        assert!(
            report.notes.iter().any(|n| n.contains("native code")),
            "{:?}",
            report.notes
        );
        eprintln!("skipped: {:?}", report.notes);
        return;
    };
    assert!(native.functions > 0 && native.modules > 0, "{native:?}");
    assert!(native.bytes > 0);
    assert_eq!(
        scripts_library_for_executable(&report.executable),
        Some(native.library.clone()),
        "the player finds the library where the export put it"
    );

    // The player: load the library, then compile the scripts from the
    // bundle. Every module the library has code for attaches. A copy is
    // loaded: Windows locks a loaded library, and the export below must
    // be able to remove the original (a library stays loaded for the
    // process's life).
    let loaded_dir = work.path().join("loaded");
    std::fs::create_dir_all(&loaded_dir).unwrap();
    let copy = loaded_dir.join(native.library.file_name().unwrap());
    std::fs::copy(&native.library, &copy).unwrap();
    let loaded = spark_aot_load(&copy);
    assert_eq!(loaded, native.modules);
    let pak: Arc<dyn AssetSource> = Arc::new(PakAssetSource::open(&report.bundle).unwrap());
    let runtime = ScriptRuntime::new(1_000_000).unwrap();
    let mut attached = 0;
    for path in pak.list() {
        if !path.ends_with(".spk") {
            continue;
        }
        let text = pak.read_string(&path).unwrap();
        let module = runtime.compile_in(pak.as_ref(), &path, &text).unwrap();
        if module.jit_stats().ahead_of_time {
            attached += 1;
        }
    }
    assert_eq!(attached, native.modules, "every module with code attaches");

    // The game plays exactly as before, now on native code.
    let (native_run, errors) = play(pak);
    assert!(errors.is_empty(), "{errors:#?}");
    assert_eq!(native_run, reference, "native code changed the game");

    // Exporting again without native scripts removes the library.
    let report = export_game(
        &ExportOptions {
            project_dir: project,
            out_dir: out,
            player_binary: std::env::current_exe().unwrap(),
            target,
            native_scripts: false,
        },
        |_| Vec::new(),
    )
    .unwrap();
    assert!(report.native_scripts.is_none());
    assert!(!native.library.exists());
}

/// Loads the library; returns the number of modules in it.
fn spark_aot_load(lib: &Path) -> usize {
    aot::load(lib).unwrap().modules
}
