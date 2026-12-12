//! Records how this crate is compiled (cargo profile, target, optimisation,
//! debug info, debug assertions) in `EMBER_BUILD_INFO`, which
//! `src/build_info.rs` embeds in every binary as a marker the export code
//! can read back from a player file — including a Windows player inspected
//! on Linux, which cannot be run to ask it. The editor uses it to warn
//! before shipping a debug player (ten times larger and much slower).
//!
//! It records whether the player was built with Steam (the `steam`
//! feature), so the export knows to ship Valve's library with it, and gives
//! such a player an rpath to find that library next to itself.
//!
//! It also records a *source id*: a hash of every source file that ends up
//! in a player (the engine crates below the editor, their manifests and
//! `Cargo.lock`). An editor and a player built from the same checkout carry
//! the same id whatever their profile, so the editor can tell a fresh
//! player from a stale one left in another cargo folder.

// Build scripts talk to cargo through stdout.
#![allow(clippy::print_stdout)]

use std::path::{Path, PathBuf};

/// The cargo profile name. Build scripts only get `PROFILE` (`debug` or
/// `release`, also for custom profiles), but `OUT_DIR` lies below
/// `<build dir>[/<triple>]/<profile dir>/build/` (then `<pkg>-<hash>/out`
/// or, in newer layouts, `<pkg>/<hash>/out`), and the profile folder is
/// named after the profile (`debug` for `dev`). Profiles that build into
/// another profile's folder report that one: `bench` → `release`,
/// `test` → `dev`.
fn profile_name() -> String {
    let from_out_dir = std::env::var_os("OUT_DIR").and_then(|out| {
        let out = Path::new(&out);
        let build = out
            .ancestors()
            .skip(1)
            .find(|dir| dir.file_name().is_some_and(|n| n == "build"))?;
        build
            .parent()
            .and_then(|dir| dir.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_string)
    });
    let name = from_out_dir
        .or_else(|| std::env::var("PROFILE").ok())
        .unwrap_or_else(|| "unknown".into());
    if name == "debug" { "dev".into() } else { name }
}

/// Keeps a value inside the marker's `key=value;` syntax.
fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect()
}

/// The workspace crates a player is built from (everything but the editor),
/// relative to the workspace root.
const PLAYER_CRATES: [&str; 8] = [
    "crates/ember-core",
    "crates/spark",
    "crates/ember-physics",
    "crates/ember-audio",
    "crates/ember-renderer",
    "crates/ember-animation",
    "crates/ember-navigation",
    "crates/ember-runtime",
];

/// FNV-1a, 64 bit: tiny, stable across Rust versions and platforms (the
/// standard library's hashers promise neither).
#[derive(Debug)]
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// Every file below `dir` (recursively), appended to `out`.
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// The source id (see the module docs) of the workspace at `root`, and the
/// paths cargo must watch to keep it current. Files are hashed in sorted
/// order by their path relative to `root` (with `/`), and CRLF line ends
/// count as LF, so a Windows checkout gets the same id as a Linux one.
fn source_id(root: &Path) -> (String, Vec<PathBuf>) {
    let mut watched = vec![root.join("Cargo.toml"), root.join("Cargo.lock")];
    let mut files = watched.clone();
    for krate in PLAYER_CRATES {
        let dir = root.join(krate);
        for item in ["Cargo.toml", "build.rs"] {
            files.push(dir.join(item));
            watched.push(dir.join(item));
        }
        collect_files(&dir.join("src"), &mut files);
        watched.push(dir.join("src"));
    }
    let mut keyed: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter(|p| p.is_file())
        .map(|p| {
            let rel = p.strip_prefix(root).unwrap_or(&p);
            let key = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            (key, p)
        })
        .collect();
    keyed.sort();
    keyed.dedup_by(|a, b| a.0 == b.0);
    let mut hash = Fnv::new();
    for (key, path) in &keyed {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        hash.write(key.as_bytes());
        hash.write(&[0]);
        let mut rest = bytes.as_slice();
        while let Some(at) = rest.windows(2).position(|w| w == b"\r\n") {
            hash.write(&rest[..at]);
            rest = &rest[at + 1..];
        }
        hash.write(rest);
        hash.write(&[0]);
    }
    watched.retain(|p| p.exists());
    (format!("{:016x}", hash.0), watched)
}

fn main() {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let manifest = PathBuf::from(env("CARGO_MANIFEST_DIR"));
    let root = manifest.join("..").join("..");
    let (source, watched) = source_id(&root);
    let steam = std::env::var_os("CARGO_FEATURE_STEAM").is_some();
    let info = format!(
        "version={};profile={};target={};opt={};debuginfo={};assertions={};source={source};steam={steam}",
        clean(&env("CARGO_PKG_VERSION")),
        clean(&profile_name()),
        clean(&env("TARGET")),
        clean(&env("OPT_LEVEL")),
        env("DEBUG") == "true",
        std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some(),
    );
    println!("cargo:rustc-env=EMBER_BUILD_INFO={info}");
    // A Steam player loads Valve's `steam_api` library, which the export
    // puts next to the executable: tell the loader to look there (Windows
    // always does; Linux and macOS only through the binary's rpath).
    if steam {
        match env("CARGO_CFG_TARGET_OS").as_str() {
            "linux" => println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN"),
            "macos" => {
                println!("cargo:rustc-link-arg-bins=-Wl,-rpath,@executable_path");
                println!("cargo:rustc-link-arg-bins=-Wl,-rpath,@executable_path/../Frameworks");
            }
            _ => {}
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
    for path in watched {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}
