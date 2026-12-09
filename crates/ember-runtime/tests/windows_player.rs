//! The Windows release player prints `--version` in a terminal.
//!
//! Release players use the GUI subsystem (no console window behind the
//! game), which starts without standard output; `ember_runtime::console`
//! attaches to the terminal's console for `--version`. This runs a
//! Windows player under Wine and checks the line arrives and names a
//! release build for Windows. Ignored by default: it needs Wine and a
//! player built for `x86_64-pc-windows-gnu`, found at
//! `EMBER_WINDOWS_PLAYER` or in the usual cargo output folders
//! (`cargo build --release --target x86_64-pc-windows-gnu -p ember-runtime
//! --bin ember-player`, or `tools/build_dist.py`). Without either it skips.
//!
//! `cargo test -p ember-runtime --test windows_player -- --ignored`

use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn windows_player() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EMBER_WINDOWS_PLAYER") {
        return Some(PathBuf::from(p));
    }
    let triple = "x86_64-pc-windows-gnu";
    [
        format!("target/dist-build/{triple}/dist"),
        format!("target/{triple}/dist"),
        format!("target/{triple}/release"),
    ]
    .iter()
    .map(|d| workspace().join(d).join("ember-player.exe"))
    .find(|p| p.is_file())
}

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
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}\n{}",
        stdout,
        String::from_utf8_lossy(&out.stderr)
    );
    let line = stdout
        .lines()
        .find(|l| l.starts_with("ember-player: "))
        .unwrap_or_else(|| panic!("no version line in {stdout:?}"));
    assert!(line.contains("windows"), "{line}");
    assert!(line.contains("release"), "{line}");
}
