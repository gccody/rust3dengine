//! The distribution build and the export code agree.
//!
//! `tools/build_dist.py` lays out a self-contained editor folder with a
//! player per target in `players/<target>/`; the editor finds them with
//! `export_targets::find_player_near`. If either side moves a file, people
//! who downloaded the editor could no longer export, so this test asks the
//! script for its layout (`--layout`, no build) and checks the export code
//! finds every player in it. It also pins the `dist` profile: shipped
//! players were 240 MB when they carried debug info.

use std::path::{Path, PathBuf};

use ember_runtime::export_targets::{ExportTarget, check_player, find_player_near, sample_header};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The lines of one `[section]` of a TOML file (no nested tables needed).
fn section(text: &str, name: &str) -> Vec<String> {
    let header = format!("[{name}]");
    text.lines()
        .skip_while(|l| l.trim() != header)
        .skip(1)
        .take_while(|l| !l.trim_start().starts_with('['))
        .map(|l| l.split('#').next().unwrap_or("").replace(' ', ""))
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
fn the_dist_profile_strips_and_optimises_shipped_binaries() {
    let toml = std::fs::read_to_string(workspace().join("Cargo.toml")).unwrap();
    let dist = section(&toml, "profile.dist");
    for line in [
        "inherits=\"release\"",
        "strip=true",
        "debug=false",
        "lto=\"fat\"",
        "codegen-units=1",
    ] {
        assert!(dist.contains(&line.to_string()), "{line} missing: {dist:?}");
    }
    // The script builds with that profile.
    let script = std::fs::read_to_string(workspace().join("tools/build_dist.py")).unwrap();
    assert!(script.contains("PROFILE = \"dist\""));
}

#[test]
fn the_export_code_finds_every_player_of_a_dist_folder() {
    let out = tempfile::tempdir().unwrap();
    let dist = out.path().join("ember-dist");
    let result = std::process::Command::new("python3")
        .arg(workspace().join("tools/build_dist.py"))
        .args(["--layout", "--out"])
        .arg(&dist)
        .output();
    let output = match result {
        Ok(o) if o.status.success() => o,
        Ok(o) => panic!(
            "build_dist.py --layout failed: {}",
            String::from_utf8_lossy(&o.stderr)
        ),
        Err(e) => {
            eprintln!("skipping: python3 is not available ({e})");
            return;
        }
    };
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let players = plan["players"].as_object().unwrap();
    assert!(!players.is_empty());
    let host = ExportTarget::host().unwrap();
    assert!(players.contains_key(host.name()), "{plan}");
    if host != ExportTarget::Windows {
        assert!(players.contains_key("windows"), "{plan}");
    }
    let editor_dir = PathBuf::from(plan["editor"].as_str().unwrap())
        .parent()
        .unwrap()
        .to_path_buf();
    assert_eq!(editor_dir, dist);
    for (name, path) in players {
        let target = ExportTarget::from_name(name).unwrap();
        let path = PathBuf::from(path.as_str().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, sample_header(target.binary_format())).unwrap();
        assert_eq!(
            find_player_near(target, &editor_dir),
            Some(path.clone()),
            "{name}"
        );
        check_player(target, &path).unwrap();
    }
}
