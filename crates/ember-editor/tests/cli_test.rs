//! `ember-editor test`: runs a project's Spark tests from a terminal (CI),
//! prints each result and fails when a test fails.

use std::process::Command;

use ember_runtime::core::project::create_project;

fn editor(dir: &std::path::Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ember-editor"))
        .arg("test")
        .arg("--project")
        .arg(dir)
        .args(args)
        .env("RUST_LOG", "off")
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join(".config"))
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn the_test_command_runs_all_one_file_or_one_test_and_fails_on_failures() {
    let dir = tempfile::tempdir().unwrap();
    create_project(dir.path(), "Tested").unwrap();
    std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/coins.spk"),
        "\
export var coins: int = 0
fn pick() { coins += 1 }
test \"picking counts\" {
    pick()
    assert_eq(coins, 1)
}
test \"wrong on purpose\" {
    assert_eq(coins, 3)
}
",
    )
    .unwrap();
    let (ok, out) = editor(dir.path(), &[]);
    assert!(!ok, "{out}");
    assert!(
        out.contains("ok   scripts/coins.spk:3  picking counts"),
        "{out}"
    );
    assert!(
        out.contains("FAIL scripts/coins.spk:7  wrong on purpose"),
        "{out}"
    );
    assert!(out.contains("left:  0"), "{out}");
    assert!(out.trim_end().ends_with("1 passed, 1 failed"), "{out}");
    let (ok, out) = editor(dir.path(), &["scripts/coins.spk", "picking counts"]);
    assert!(ok, "{out}");
    assert!(out.trim_end().ends_with("1 passed, 0 failed"), "{out}");
    let (ok, out) = editor(dir.path(), &["--filter", "picking"]);
    assert!(ok, "{out}");
    assert!(!out.contains("wrong on purpose"), "{out}");
}
