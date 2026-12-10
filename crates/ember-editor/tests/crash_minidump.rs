//! Native crashes of the editor leave a minidump and a report in its
//! configuration directory (`ember_runtime::crash::monitor`; the player's
//! cases are covered by `ember-runtime/tests/crash_minidump.rs`). Linux
//! and Windows (macOS shares the player's handler, tested there).
#![cfg(any(target_os = "linux", target_os = "windows"))]

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};

/// The configuration directory the editor uses under `root` (set through
/// the environment variable that names it on this system).
const CONFIG_VAR: &str = if cfg!(windows) {
    "APPDATA"
} else {
    "XDG_CONFIG_HOME"
};
/// `<CONFIG_VAR>/...` holding the editor's crash files.
const CRASHES: &str = if cfg!(windows) {
    "config/Ember/crashes"
} else {
    "config/ember/crashes"
};

/// Whether the editor died of an invalid memory access: SIGSEGV, or
/// `EXCEPTION_ACCESS_VIOLATION` as the exit code on Windows.
fn died_of_segfault(status: ExitStatus) -> bool {
    #[cfg(unix)]
    {
        status.signal() == Some(11)
    }
    #[cfg(windows)]
    {
        status.code() == Some(0xC000_0005_u32 as i32)
    }
}

fn editor(root: &Path, crash: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ember-editor"))
        .arg("--project")
        .arg(root.join("game"))
        .args(["--new", "--template", "empty", "--headless"])
        .args(["--ember-crash-test", crash])
        .env(CONFIG_VAR, root.join("config"))
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn editor_segfault_leaves_a_minidump_and_report() {
    let root = tempfile::tempdir().unwrap();
    // `output` returns once the monitor, which shares stderr, exited too.
    let out = editor(root.path(), "segv");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(died_of_segfault(out.status), "{:?}\n{stderr}", out.status);
    let crashes = root.path().join(CRASHES);
    let mut names: Vec<String> = std::fs::read_dir(&crashes)
        .unwrap_or_else(|e| panic!("no {crashes:?}: {e}\n{stderr}"))
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 2, "a dump and a report: {names:?}");
    let (dump, report) = (&names[0], &names[1]);
    assert!(
        dump.ends_with(".dmp") && report.ends_with(".txt"),
        "{names:?}"
    );
    let bytes = std::fs::read(crashes.join(dump)).unwrap();
    assert_eq!(&bytes[..4], b"MDMP", "a minidump");
    let text = std::fs::read_to_string(crashes.join(report)).unwrap();
    for needle in [
        "Ember Editor crashed",
        if cfg!(windows) {
            "Native crash: EXCEPTION_ACCESS_VIOLATION (invalid memory access) at address 0x10"
        } else {
            "Native crash: SIGSEGV (invalid memory access) at address 0x10"
        },
        &format!("Minidump:       {dump}"),
    ] {
        assert!(text.contains(needle), "missing {needle:?} in\n{text}");
    }
}

#[test]
fn unknown_crash_test_kind_is_an_error() {
    let root = tempfile::tempdir().unwrap();
    let out = editor(root.path(), "nope");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("segv, abort or panic-abort"), "{stderr}");
    assert!(!root.path().join(CRASHES).exists(), "nothing written");
}
