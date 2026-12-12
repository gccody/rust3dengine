//! The distribution build and the export code agree.
//!
//! `tools/build_dist.py` lays out a self-contained editor folder with a
//! player per target in `players/<target>/`; the editor finds them with
//! `export_targets::find_player_near`. If either side moves a file, people
//! who downloaded the editor could no longer export, so this test asks the
//! script for its layout (`--layout`, no build) and checks the export code
//! finds every player in it (and the Steam players in their `steam/`
//! folders). It also pins the `dist` profile: shipped
//! players were 240 MB when they carried debug info, and keep their symbol
//! table so crash reports name functions.

use std::path::{Path, PathBuf};
use std::process::Command;

use ember_runtime::export_targets::{ExportTarget, check_player, find_player_near, sample_header};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A Python 3.7+ interpreter, or `None` (the test then skips): none
/// installed, too old, or the Windows Store `python3` alias (which only
/// exits with an error).
fn python() -> Option<&'static str> {
    ["python3", "python"].into_iter().find(|candidate| {
        Command::new(candidate)
            .args([
                "-c",
                "import sys; sys.exit(0 if sys.version_info >= (3, 7) else 1)",
            ])
            .output()
            .is_ok_and(|o| o.status.success())
    })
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
        "strip=\"debuginfo\"",
        "debug=false",
        "lto=\"fat\"",
        "codegen-units=1",
    ] {
        assert!(dist.contains(&line.to_string()), "{line} missing: {dist:?}");
    }
    // The script builds with that profile, in its own target folder, and
    // runs on Python 3.7+ (no 3.10-only annotations evaluated).
    let script = std::fs::read_to_string(workspace().join("tools/build_dist.py")).unwrap();
    assert!(script.contains("PROFILE = \"dist\""));
    assert!(script.contains("TARGET_DIR = (\"target\", \"dist-build\")"));
    assert!(script.contains("from __future__ import annotations"));
}

#[test]
fn the_export_code_finds_every_player_of_a_dist_folder() {
    let out = tempfile::tempdir().unwrap();
    let dist = out.path().join("ember-dist");
    let Some(python) = python() else {
        eprintln!("skipping: no Python 3.7+ interpreter");
        return;
    };
    let output = Command::new(python)
        .arg("-B")
        .arg(workspace().join("tools/build_dist.py"))
        .args(["--layout", "--out"])
        .arg(&dist)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "build_dist.py --layout failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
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
    // Compared canonically: Python spells the temp folder in full, where
    // Windows' temp path may carry short (8.3) names such as `RUNNER~1`.
    std::fs::create_dir_all(&dist).unwrap();
    assert_eq!(
        std::fs::canonicalize(&editor_dir).unwrap(),
        std::fs::canonicalize(&dist).unwrap()
    );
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
        // The Steam player sits where the export looks for it.
        let steam = PathBuf::from(plan["steam_players"][name].as_str().unwrap());
        assert_eq!(
            ember_runtime::export_steam::steam_variant(&path),
            None,
            "not there yet"
        );
        std::fs::create_dir_all(steam.parent().unwrap()).unwrap();
        std::fs::write(&steam, sample_header(target.binary_format())).unwrap();
        assert_eq!(
            ember_runtime::export_steam::steam_variant(&path),
            Some(steam),
            "{name}"
        );
    }
}

/// Exercises `tools/build_dist.py`'s assembly with fake build output: a
/// failed player check leaves the previous dist folder untouched, a good
/// one replaces it, foreign folders are refused before building, and the
/// remap flags extend the user's own rustflags.
const ASSEMBLE_CHECK: &str = r#"
import sys, tempfile, json
from pathlib import Path
sys.path.insert(0, sys.argv[1] + "/tools")
import build_dist as bd

ws = Path(sys.argv[1])
with tempfile.TemporaryDirectory(dir=sys.argv[2]) as tmp:
    tmp = Path(tmp)
    td = tmp / "target"
    (td / "dist").mkdir(parents=True)
    good = b"\x7fELF" + b"\0" * 64 + b"EMBER-BUILD-INFO{version=0.1.0;profile=dist;target=x;opt=3;debuginfo=false;assertions=false;source=ab}"
    for n in ("ember-editor", "ember-ctl"):
        (td / "dist" / n).write_bytes(b"\x7fELF editor")
    (td / "dist" / "ember-player").write_bytes(good)
    out = tmp / "dist" / "ember-0.1.0-linux"
    info = bd.assemble(ws, td, out, "linux", ["linux"], {}, "0.1.0")
    assert (out / "dist-info.json").is_file()
    assert info["players"]["linux"]["build"]["source"] == "ab"
    # The VS Code extension ships next to the docs.
    vsix = [p.name for p in (out / "editors").iterdir()]
    assert len(vsix) == 1 and vsix[0].startswith("ember-spark-") and vsix[0].endswith(".vsix"), vsix
    assert info["editors"] == ["editors/" + vsix[0]], info["editors"]
    import zipfile
    with zipfile.ZipFile(out / "editors" / vsix[0]) as z:
        assert "extension/package.json" in z.namelist()
    # A debug player now: the check fails, the previous folder survives.
    (td / "dist" / "ember-player").write_bytes(good.replace(b"assertions=false", b"assertions=true"))
    try:
        bd.assemble(ws, td, out, "linux", ["linux"], {}, "0.1.0")
        raise SystemExit("expected failure")
    except bd.DistError as e:
        print("refused:", e)
    assert (out / "dist-info.json").is_file(), "old dist kept"
    assert (out / "players/linux/ember-player").read_bytes() == good
    assert not (out.parent / ".ember-0.1.0-linux.partial").exists()
    # Fixed again: replaced in place.
    (td / "dist" / "ember-player").write_bytes(good.replace(b"source=ab", b"source=cd"))
    info = bd.assemble(ws, td, out, "linux", ["linux"], {}, "0.1.0")
    assert info["players"]["linux"]["build"]["source"] == "cd"
    assert sorted(p.name for p in out.parent.iterdir()) == ["ember-0.1.0-linux"], list(out.parent.iterdir())
    # A foreign folder is refused.
    other = tmp / "mine"
    other.mkdir(); (other / "notes.txt").write_text("x")
    try:
        bd.check_out(other)
        raise SystemExit("expected refusal")
    except bd.DistError as e:
        print("refused:", e)
    # A half-written folder from the old script is accepted.
    half = tmp / "half"
    (half / "players").mkdir(parents=True); (half / "ember-editor").write_bytes(b"x")
    bd.check_out(half)
    # Rustflags merging.
    env = {"RUSTFLAGS": "-C target-cpu=native"}
    assert bd.rustflags_setup(env, ["--remap-path-prefix=/a b=x"]) == []
    assert env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f") == ["-C", "target-cpu=native", "--remap-path-prefix=/a b=x"]
    assert "RUSTFLAGS" not in env
    env = {"CARGO_ENCODED_RUSTFLAGS": "-Cfoo\x1f-Cbar"}
    bd.rustflags_setup(env, ["x"])
    assert env["CARGO_ENCODED_RUSTFLAGS"] == "-Cfoo\x1f-Cbar\x1fx"
    env = {}
    cfg = bd.rustflags_setup(env, ["a", "b c"])
    assert cfg == ["--config", 'build.rustflags=["a", "b c"]'], cfg
    # A Windows editor package cross-built on Linux: the editor and the
    # Windows player come from the cross target's folder, the Linux player
    # from the native one.
    win = td / bd.WINDOWS_TRIPLE / "dist"
    win.mkdir(parents=True)
    mz = b"MZ" + b"\0" * 64
    for n in ("ember-editor.exe", "ember-ctl.exe"):
        (win / n).write_bytes(mz)
    (win / "ember-player.exe").write_bytes(mz + good[4:])
    wout = tmp / "dist" / "ember-0.1.0-windows"
    info = bd.assemble(ws, td, wout, "windows", ["linux", "windows"], {}, "0.1.0", "linux")
    assert info["host"] == "windows" and info["built_on"] == "linux", info
    assert (wout / "ember-editor.exe").read_bytes() == mz
    assert (wout / "players/windows/ember-player.exe").is_file()
    assert (wout / "players/linux/ember-player").read_bytes()[:4] == b"\x7fELF"
    assert "ember-editor.exe" in (wout / "README.txt").read_text()
    # A Linux editor where the Windows one belongs is refused.
    (win / "ember-editor.exe").write_bytes(b"\x7fELF editor")
    try:
        bd.assemble(ws, td, wout, "windows", ["linux", "windows"], {}, "0.1.0", "linux")
        raise SystemExit("expected failure")
    except bd.DistError as e:
        assert "not a windows one" in str(e), e
    # Steam players (set aside before the plain build) and players built
    # elsewhere (--extra-players, --mac-host) land in their places.
    steam_good = good.replace(b"source=ab}", b"source=ab;steam=true}")
    stash = td / bd.STEAM_STASH / "linux"
    stash.mkdir(parents=True)
    (stash / "ember-player").write_bytes(steam_good)
    (stash / "libsteam_api.so").write_bytes(b"valve")
    mac = tmp / "extra" / "macos"
    (mac / "steam").mkdir(parents=True)
    macho = b"\xcf\xfa\xed\xfe" + good[4:]
    (mac / "ember-player").write_bytes(macho)
    (mac / "steam" / "ember-player").write_bytes(b"\xcf\xfa\xed\xfe" + steam_good[4:])
    (mac / "steam" / "libsteam_api.dylib").write_bytes(b"valve")
    assert bd.extra_players(tmp / "extra") == {"macos": mac}
    (td / "dist" / "ember-player").write_bytes(good)
    for n in ("ember-editor", "ember-ctl"):
        (td / "dist" / n).write_bytes(b"\x7fELF editor")
    sout = tmp / "dist" / "ember-steam-linux"
    info = bd.assemble(ws, td, sout, "linux", ["linux", "macos"], {}, "0.1.0", "linux", ["linux"],
                       {"macos": mac})
    assert (sout / "players/linux/steam/ember-player").read_bytes() == steam_good
    assert (sout / "players/linux/steam/libsteam_api.so").read_bytes() == b"valve"
    assert (sout / "players/macos/ember-player").read_bytes() == macho
    assert (sout / "players/macos/steam/libsteam_api.dylib").is_file()
    assert info["players"]["linux"]["steam"]["build"]["steam"] == "true", info
    assert "Steam player" in (sout / "README.txt").read_text()
    # A plain player in the Steam player's place is refused.
    (stash / "ember-player").write_bytes(good)
    try:
        bd.assemble(ws, td, sout, "linux", ["linux"], {}, "0.1.0", "linux", ["linux"])
        raise SystemExit("expected failure")
    except bd.DistError as e:
        assert "without Steam" in str(e), e
    # The Mac build: plain player set aside before the Steam build, lipo
    # for two triples, Valve's library fetched.
    cmds = bd.mac_commands("ember-build", "/Users/me", list(bd.APPLE_TRIPLES), True, "3", [])
    text = "\n".join(cmds)
    assert text.index("lipo -create -output /Users/me/ember-build/out/ember-player") < text.index("--features steam"), text
    assert "-j 3" in text and "--remap-path-prefix=/Users/me/ember-build/src=<ember>" in text, text
    assert "libsteam_api.dylib" in cmds[-1], cmds[-1]
    one = bd.mac_commands("b", "/Users/me", ["aarch64-apple-darwin"], False, None, [])
    assert not any("lipo" in c or "steam" in c for c in one), one
    for bad in ("/etc", "../x", "a b"):
        try:
            bd.build_on_mac(ws, "nohost", bad, None, False, tmp, [], True)
            raise SystemExit(f"expected refusal of {bad}")
        except bd.DistError as e:
            print("refused:", e)
    # Which packages a machine builds.
    assert bd.package_os("linux", None) == "linux"
    assert bd.package_os("linux", "Windows") == "windows"
    assert bd.package_os("macos", "windows") == "windows"
    for machine, wanted in (("linux", "macos"), ("windows", "linux"), ("linux", "beos")):
        try:
            bd.package_os(machine, wanted)
            raise SystemExit(f"expected refusal of {wanted} on {machine}")
        except bd.DistError as e:
            print("refused:", e)
    print("all ok")
"#;

#[test]
fn a_windows_editor_package_has_the_same_layout() {
    let out = tempfile::tempdir().unwrap();
    let dist = out.path().join("ember-dist");
    let Some(python) = python() else {
        eprintln!("skipping: no Python 3.7+ interpreter");
        return;
    };
    if ExportTarget::host() == Some(ExportTarget::Windows) {
        return;
    }
    let output = Command::new(python)
        .arg("-B")
        .arg(workspace().join("tools/build_dist.py"))
        .args(["--layout", "--os", "windows", "--out"])
        .arg(&dist)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plan["host"], "windows");
    assert!(
        plan["editor"]
            .as_str()
            .unwrap()
            .ends_with("ember-editor.exe")
    );
    let players = plan["players"].as_object().unwrap();
    assert!(
        players.contains_key("windows")
            && players.contains_key(ExportTarget::host().unwrap().name())
    );
}

#[test]
fn the_dist_folder_is_swapped_in_only_when_complete() {
    let Some(python) = python() else {
        eprintln!("skipping: no Python 3.7+ interpreter");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let output = Command::new(python)
        .args(["-B", "-c", ASSEMBLE_CHECK])
        .arg(workspace())
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("all ok"));
}
