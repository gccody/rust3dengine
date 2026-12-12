//! A real Windows export, run under Wine: the starter game with an icon
//! and publisher details, exported with a Windows player, then started
//! from the export folder.
//!
//! The export tests in `src/export.rs` brand a tiny fake executable; this
//! brands the real player (sections, a symbol table, a large image) and
//! checks that the result still loads and plays: Wine's loader is strict
//! about section layout, the image size and the resource directory, so a
//! mistake in `ember_runtime::pe_resources` shows here as a game that
//! does not start. The game prints `--version` and records a few frames
//! offscreen (`--write-movie`, no window, no display needed).
//!
//! Ignored by default: it needs Wine and a player built for
//! `x86_64-pc-windows-gnu`, found at `EMBER_WINDOWS_PLAYER` or in the
//! usual cargo output folders (`cargo build --target x86_64-pc-windows-gnu
//! -p ember-runtime --bin ember-player`; debug builds work too). Wine runs
//! in a private prefix (`EMBER_WINE_PREFIX` reuses one, which saves the
//! prefix's first start-up), never the user's own.
//!
//! `cargo test -p ember-runtime --test windows_export -- --ignored`

#![cfg(not(windows))]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ember_runtime::core::project::ProjectManifest;
use ember_runtime::export::{ExportOptions, export_game};
use ember_runtime::export_targets::ExportTarget;
use ember_runtime::pe_resources::{
    RT_GROUP_ICON, RT_ICON, RT_VERSION, ResName, read_resources, read_version_strings,
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A Windows player: `EMBER_WINDOWS_PLAYER`, else the first one built.
fn windows_player() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EMBER_WINDOWS_PLAYER") {
        return Some(PathBuf::from(p));
    }
    let triple = "x86_64-pc-windows-gnu";
    [
        format!("target/dist-build/{triple}/dist"),
        format!("target/{triple}/dist"),
        format!("target/{triple}/release"),
        format!("target/{triple}/debug"),
    ]
    .iter()
    .map(|d| workspace().join(d).join("ember-player.exe"))
    .find(|p| p.is_file())
}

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

/// Runs `exe` under Wine without a display, in `prefix`. Wine (11.0 on
/// Ubuntu here) now and then kills a process with SIGKILL as it exits,
/// after its work is done; the unbranded player shows it as often, and not
/// at all with Wine's debug channels on. Such runs are retried.
fn wine(exe: &Path, args: &[&str], prefix: &Path, data: &Path) -> Output {
    use std::os::unix::process::ExitStatusExt;
    let mut out = wine_once(exe, args, prefix, data);
    for _ in 0..4 {
        if out.status.signal() != Some(9) {
            break;
        }
        eprintln!("Wine killed the process as it exited; again");
        out = wine_once(exe, args, prefix, data);
    }
    out
}

fn wine_once(exe: &Path, args: &[&str], prefix: &Path, data: &Path) -> Output {
    Command::new("wine")
        .arg(exe)
        .args(args)
        .env("WINEPREFIX", prefix)
        .env("WINEDEBUG", "-all")
        // No Mono or Gecko install prompts (they would download).
        .env("WINEDLLOVERRIDES", "mscoree,mshtml=")
        .env("EMBER_DATA_DIR", data)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .output()
        .expect("wine runs")
}

#[test]
#[ignore = "needs Wine and a Windows player"]
fn a_branded_windows_export_starts_and_plays_under_wine() {
    let Some(player) = windows_player() else {
        eprintln!("skipping: no Windows player built (see the module docs)");
        return;
    };
    if !Command::new("wine")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipping: Wine is not installed");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("starter");
    copy_dir(&workspace().join("projects/starter"), &project);
    // An icon, publisher details and a splash: everything the export writes
    // into the executable or the player reads at start.
    let mut png = Vec::new();
    image::RgbaImage::from_fn(256, 256, |x, y| {
        image::Rgba([(x % 256) as u8, (y % 256) as u8, 160, 255])
    })
    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    .unwrap();
    std::fs::write(project.join("icon.png"), &png).unwrap();
    let mut m = ProjectManifest::load(&project).unwrap();
    m.version = "1.2.3".into();
    m.player.icon = "icon.png".into();
    m.player.company = "Slime Studio".into();
    m.player.copyright = "© 2026 Slime Studio".into();
    m.player.splash.made_with_ember = true;
    m.save(&project).unwrap();

    let out = root.path().join("out");
    let report = export_game(
        &ExportOptions {
            project_dir: project,
            out_dir: out.clone(),
            player_binary: player,
            target: ExportTarget::Windows,
            native_scripts: false,
        },
        |_| Vec::new(),
    )
    .expect("the export succeeds");
    assert_eq!(report.executable, out.join("starter-game.exe"));

    let exe = std::fs::read(&report.executable).unwrap();
    let res = read_resources(&exe).unwrap();
    assert!(
        res.iter()
            .filter(|r| r.kind == ResName::Id(RT_ICON))
            .count()
            >= 7
    );
    assert!(res.iter().any(|r| r.kind == ResName::Id(RT_GROUP_ICON)));
    let version = res
        .iter()
        .find(|r| r.kind == ResName::Id(RT_VERSION))
        .unwrap();
    let (strings, numbers) = read_version_strings(&version.data).unwrap();
    assert_eq!(numbers, [1, 2, 3, 0]);
    assert_eq!(strings["CompanyName"], "Slime Studio");
    assert_eq!(strings["ProductName"], "Starter Game");

    let prefix_dir = tempfile::tempdir().unwrap();
    let prefix = std::env::var_os("EMBER_WINE_PREFIX")
        .map_or_else(|| prefix_dir.path().to_path_buf(), PathBuf::from);
    let data = root.path().join("data");
    let v = wine(&report.executable, &["--version"], &prefix, &data);
    let stdout = String::from_utf8_lossy(&v.stdout);
    assert!(v.status.success(), "{v:?}");
    assert!(
        stdout.starts_with("ember-player: ") && stdout.contains("windows"),
        "{stdout}"
    );

    // The game itself, found next to the executable (no `--project`).
    let frames = root.path().join("frames");
    let movie = wine(
        &report.executable,
        &[
            "--write-movie",
            frames.to_str().unwrap(),
            "--movie-frames",
            "3",
            "--movie-size",
            "160x90",
        ],
        &prefix,
        &data,
    );
    let log = String::from_utf8_lossy(&movie.stderr);
    if !movie.status.success() && log.contains("adapter") {
        eprintln!("skipping the movie: no GPU adapter under Wine ({log})");
        return;
    }
    assert!(movie.status.success(), "the movie records: {log}");
    for frame in ["000001.png", "000002.png", "000003.png"] {
        let png = frames.join(frame);
        let img = image::open(&png)
            .unwrap_or_else(|e| panic!("{}: {e}", png.display()))
            .to_rgba8();
        assert_eq!(img.dimensions(), (160, 90));
        // The starter game's sky and island, not an empty frame.
        let lit = img
            .pixels()
            .filter(|p| p.0[..3].iter().any(|&c| c > 40))
            .count();
        assert!(lit > 160 * 90 / 2, "{} is mostly black", png.display());
    }
}
