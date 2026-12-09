//! Native crashes of the editor leave a minidump and a report in its
//! configuration directory (`ember_runtime::crash::monitor`; the player's
//! cases are covered by `ember-runtime/tests/crash_minidump.rs`). Linux
//! only: the crash handler is untested on Windows and macOS.
#![cfg(target_os = "linux")]

use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};

#[test]
fn editor_segfault_leaves_a_minidump_and_report() {
    let root = tempfile::tempdir().unwrap();
    // `output` returns once the monitor, which shares stderr, exited too.
    let out = Command::new(env!("CARGO_BIN_EXE_ember-editor"))
        .arg("--project")
        .arg(root.path().join("game"))
        .args(["--new", "--template", "empty", "--headless"])
        .args(["--ember-crash-test", "segv"])
        .env("XDG_CONFIG_HOME", root.path().join("config"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.signal(), Some(11), "{:?}\n{stderr}", out.status);
    let crashes = root.path().join("config/ember/crashes");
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
        "Native crash: SIGSEGV (invalid memory access) at address 0x10",
        &format!("Minidump:       {dump}"),
    ] {
        assert!(text.contains(needle), "missing {needle:?} in\n{text}");
    }
}

#[test]
fn unknown_crash_test_kind_is_an_error() {
    let root = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ember-editor"))
        .arg("--project")
        .arg(root.path().join("game"))
        .args(["--new", "--template", "empty", "--headless"])
        .args(["--ember-crash-test", "nope"])
        .env("XDG_CONFIG_HOME", root.path().join("config"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("segv, abort or panic-abort"), "{stderr}");
    assert!(
        !root.path().join("config/ember/crashes").exists(),
        "nothing written"
    );
}
