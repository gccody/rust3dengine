//! Sets the `spark_jit` cfg when the native-code JIT tier is compiled in:
//! the `jit` feature is on and the target is one Cranelift generates code
//! for here (x86_64 or aarch64). Everywhere else Spark is interpreter-only.
//!
//! Also fingerprints the crate's sources as `SPARK_AOT_ABI`: ahead-of-time
//! compiled libraries record the fingerprint of the build that generated
//! them, and a build with different sources (bytecode, analysis, helpers or
//! context layout may have changed) refuses to load them
//! (`jit/aot/load.rs`).

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rustc-check-cfg=cfg(spark_jit)");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src");
    let feature = std::env::var_os("CARGO_FEATURE_JIT").is_some();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if feature && (arch == "x86_64" || arch == "aarch64") {
        println!("cargo::rustc-cfg=spark_jit");
    }
    // The target this crate is built for: the platform `spark::aot`
    // compiles libraries for unless told otherwise.
    println!(
        "cargo::rustc-env=SPARK_TARGET={}",
        std::env::var("TARGET").unwrap_or_default()
    );
    let (a, b) = fingerprint(Path::new("src"));
    println!("cargo::rustc-env=SPARK_AOT_ABI={a:016x},{b:016x}");
}

/// FNV-1a (128 bits) over every source file's relative path and bytes, in
/// path order, and the crate version. Not the target: an editor on one
/// platform generates the code a player on another loads (the layout the
/// code reads is checked separately, at load).
fn fingerprint(root: &Path) -> (u64, u64) {
    let mut files = Vec::new();
    collect(root, &mut files);
    files.sort();
    let mut h: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    let prime: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut feed = |bytes: &[u8]| {
        for &x in bytes {
            h ^= u128::from(x);
            h = h.wrapping_mul(prime);
        }
    };
    feed(
        std::env::var("CARGO_PKG_VERSION")
            .unwrap_or_default()
            .as_bytes(),
    );
    for f in &files {
        let rel = f.strip_prefix(root).unwrap_or(f);
        feed(rel.to_string_lossy().replace('\\', "/").as_bytes());
        // Line endings normalized: a checkout with CRLF is the same source.
        let bytes = std::fs::read(f).unwrap_or_default();
        let text: Vec<u8> = bytes.into_iter().filter(|&c| c != b'\r').collect();
        feed(&text);
    }
    #[allow(clippy::cast_possible_truncation)]
    let out = (h as u64, (h >> 64) as u64);
    out
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(&p, out);
        } else if p
            .extension()
            .is_some_and(|x| x == "rs" || x == "h" || x == "c")
        {
            out.push(p);
        }
    }
}
