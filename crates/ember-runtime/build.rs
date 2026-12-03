//! Records how this crate is compiled (cargo profile, target, optimisation,
//! debug info, debug assertions) in `EMBER_BUILD_INFO`, which
//! `src/build_info.rs` embeds in every binary as a marker the export code
//! can read back from a player file — including a Windows player inspected
//! on Linux, which cannot be run to ask it. The editor uses it to warn
//! before shipping a debug player (ten times larger and much slower).

// Build scripts talk to cargo through stdout.
#![allow(clippy::print_stdout)]

use std::path::Path;

/// The cargo profile name. Build scripts only get `PROFILE` (`debug` or
/// `release`, also for custom profiles), but `OUT_DIR` lies below
/// `<build dir>[/<triple>]/<profile dir>/build/` (then `<pkg>-<hash>/out`
/// or, in newer layouts, `<pkg>/<hash>/out`), and the profile folder is
/// named after the profile (`debug` for `dev`).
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

fn main() {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let info = format!(
        "version={};profile={};target={};opt={};debuginfo={};assertions={}",
        clean(&env("CARGO_PKG_VERSION")),
        clean(&profile_name()),
        clean(&env("TARGET")),
        clean(&env("OPT_LEVEL")),
        env("DEBUG") == "true",
        std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some(),
    );
    println!("cargo:rustc-env=EMBER_BUILD_INFO={info}");
    println!("cargo:rerun-if-changed=build.rs");
}
