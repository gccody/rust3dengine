//! A real macOS export: the starter game packed with this build's
//! `ember-player` into an `.app`, then run from inside the bundle.
//!
//! The export tests in `src/export.rs` use fake Mach-O players, which check
//! the layout but cannot show that the shipped player starts: that it finds
//! its bundle in `Contents/Resources`, that the ad-hoc signature `codesign`
//! adds holds, and that it plays the game. This runs the bundled player for
//! `--version` and records a few frames offscreen (`--write-movie`, no
//! window), so it never touches the desktop. macOS only; the movie part
//! skips without a GPU adapter.

#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ember_runtime::export::{ExportOptions, export_game};
use ember_runtime::export_targets::ExportTarget;

fn starter() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/starter")
}

/// Copies a project tree (the export writes a save identifier into the
/// manifest, so it gets a copy of its own).
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn run(exe: &Path, args: &[&str], data: &Path) -> Output {
    Command::new(exe)
        .args(args)
        .env("EMBER_DATA_DIR", data)
        .env("RUST_BACKTRACE", "0")
        .stdin(Stdio::null())
        .output()
        .expect("the exported player runs")
}

#[test]
fn the_exported_app_is_signed_and_plays_from_its_bundle() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("starter");
    copy_dir(&starter(), &project);
    let out = root.path().join("out");
    let report = export_game(
        &ExportOptions {
            project_dir: project,
            out_dir: out.clone(),
            player_binary: PathBuf::from(env!("CARGO_BIN_EXE_ember-player")),
            target: ExportTarget::MacOs,
            native_scripts: false,
        },
        |_| Vec::new(),
    )
    .expect("the export succeeds");

    // <out>/starter-game.app/Contents/{Info.plist, MacOS/<stem>, Resources/<stem>.pak}
    let app = out.join("starter-game.app");
    assert_eq!(report.package, app);
    assert_eq!(report.executable, app.join("Contents/MacOS/starter-game"));
    assert_eq!(
        report.bundle,
        app.join("Contents/Resources/starter-game.pak")
    );
    assert!(
        report.bundle.is_file() && report.asset_count > 0,
        "{report:?}"
    );
    let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
    assert!(
        plist.contains("<key>CFBundleExecutable</key>\n    <string>starter-game</string>"),
        "{plist}"
    );
    assert!(report.signed, "codesign signs the app on a Mac");
    let verify = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&app)
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "the signature holds: {}",
        String::from_utf8_lossy(&verify.stderr)
    );

    let data = root.path().join("data");
    let version = run(&report.executable, &["--version"], &data);
    let stdout = String::from_utf8_lossy(&version.stdout);
    assert!(version.status.success(), "{version:?}");
    assert!(
        stdout.starts_with("ember-player: ") && stdout.contains("apple-darwin"),
        "{stdout}"
    );

    // The game itself, found through `Contents/Resources` (no `--project`).
    let frames = root.path().join("frames");
    let movie = run(
        &report.executable,
        &[
            "--write-movie",
            frames.to_str().unwrap(),
            "--movie-frames",
            "3",
            "--movie-size",
            "160x90",
        ],
        &data,
    );
    let log = String::from_utf8_lossy(&movie.stderr);
    if !movie.status.success() && log.contains("no suitable GPU adapter") {
        eprintln!("skipping the movie: no GPU adapter ({log})");
        return;
    }
    assert!(movie.status.success(), "the movie records: {log}");
    for frame in ["000001.png", "000002.png", "000003.png"] {
        let png = frames.join(frame);
        let size = std::fs::metadata(&png).map(|m| m.len()).unwrap_or(0);
        assert!(size > 100, "{} written ({size} bytes)", png.display());
    }
}
