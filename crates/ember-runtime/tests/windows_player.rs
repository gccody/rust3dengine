//! The Windows release player prints `--version` and `--help` in a
//! terminal and into redirected output.
//!
//! Release players use the GUI subsystem (no console window behind the
//! game), which starts without a console; `ember_runtime::console`
//! attaches to the terminal's console for `--version`, and keeps output
//! that was redirected to a file or pipe where it was sent (Windows'
//! `AttachConsole` replaces the standard handles otherwise; see the
//! module docs).
//!
//! * On Windows the tests run the release player itself, its output
//!   redirected to a pipe and to a file. They need a release build
//!   (`cargo build --release -p ember-runtime --bin ember-player`, or
//!   `tools/build_dist.py`), found at `EMBER_WINDOWS_PLAYER` or in the
//!   usual cargo output folders; without one they skip with a message.
//! * Elsewhere one test runs a Windows player under Wine. Ignored by
//!   default: it needs Wine and a player built for `x86_64-pc-windows-gnu`
//!   (`cargo build --release --target x86_64-pc-windows-gnu -p
//!   ember-runtime --bin ember-player`, or `tools/build_dist.py`).
//!   `cargo test -p ember-runtime --test windows_player -- --ignored`
//!
//! An interactive console (where the player has no standard handles and
//! attaches) cannot be scripted from a test: it was checked by hand in
//! `cmd.exe` and PowerShell on Windows 11, through an SSH terminal
//! (ConPTY).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A Windows release player: `EMBER_WINDOWS_PLAYER`, else the first one
/// found in the cargo output folders.
fn windows_player() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EMBER_WINDOWS_PLAYER") {
        return Some(PathBuf::from(p));
    }
    let mut dirs = Vec::new();
    if cfg!(windows) {
        // Native builds for the host.
        dirs.extend(["target/release".to_string(), "target/dist".to_string()]);
    }
    for triple in ["x86_64-pc-windows-msvc", "x86_64-pc-windows-gnu"] {
        dirs.extend([
            format!("target/dist-build/{triple}/dist"),
            format!("target/{triple}/dist"),
            format!("target/{triple}/release"),
        ]);
    }
    dirs.iter()
        .map(|d| workspace().join(d).join("ember-player.exe"))
        .find(|p| p.is_file())
}

/// The PE header's subsystem field (2 = Windows GUI, 3 = console).
fn pe_subsystem(exe: &Path) -> u16 {
    let bytes = std::fs::read(exe).unwrap();
    let pe = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
    assert_eq!(&bytes[pe..pe + 4], b"PE\0\0", "a PE executable");
    // Signature (4) + file header (20); the optional header's subsystem is
    // at 68 in both PE32 and PE32+.
    let at = pe + 24 + 68;
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

/// Checks the version line of a release player built for Windows.
fn check_version(out: &Output, stdout: &str) {
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let line = stdout
        .lines()
        .find(|l| l.starts_with("ember-player: "))
        .unwrap_or_else(|| panic!("no version line in {stdout:?}"));
    assert!(line.contains("windows"), "{line}");
    assert!(line.contains("release"), "{line}");
}

#[cfg(windows)]
#[test]
fn the_release_player_prints_into_pipes_and_files() {
    use std::process::Stdio;
    let Some(player) = windows_player() else {
        eprintln!("skipping: no Windows release player built (see the module docs)");
        return;
    };
    assert_eq!(
        pe_subsystem(&player),
        2,
        "{player:?} uses the GUI subsystem"
    );
    // Pipes, as a program reading the player's output (or `| more`) has.
    let out = Command::new(&player).arg("--version").output().unwrap();
    check_version(&out, &String::from_utf8_lossy(&out.stdout));
    let out = Command::new(&player).arg("--help").output().unwrap();
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{help}");
    assert!(help.starts_with("usage: ember-player"), "{help:?}");
    assert!(help.contains("--write-movie"), "{help:?}");
    // A file, as `ember-player --version > v.txt` has, with errors still
    // going to a pipe.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.txt");
    let file = std::fs::File::create(&path).unwrap();
    let out = Command::new(&player)
        .arg("--version")
        .stdout(Stdio::from(file))
        .output()
        .unwrap();
    check_version(&out, &std::fs::read_to_string(&path).unwrap());
}

#[cfg(not(windows))]
#[test]
#[ignore = "needs Wine and a Windows release player"]
fn the_windows_release_player_prints_its_version_in_a_terminal() {
    let Some(player) = windows_player() else {
        eprintln!("skipping: no Windows player built (see the module docs)");
        return;
    };
    let wine = Command::new("wine").arg("--version").output();
    if !wine.is_ok_and(|o| o.status.success()) {
        eprintln!("skipping: Wine is not installed");
        return;
    }
    assert_eq!(
        pe_subsystem(&player),
        2,
        "{player:?} uses the GUI subsystem"
    );
    // A private Wine prefix: the user's own is never touched.
    let prefix = tempfile::tempdir().unwrap();
    let out = Command::new("wine")
        .arg(&player)
        .arg("--version")
        .env("WINEPREFIX", prefix.path())
        .env("WINEDEBUG", "-all")
        .env("WINEDLLOVERRIDES", "mscoree,mshtml=")
        .output()
        .unwrap();
    check_version(&out, &String::from_utf8_lossy(&out.stdout));
}
