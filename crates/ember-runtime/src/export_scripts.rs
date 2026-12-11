//! Native code for an exported game's scripts (`docs/spark/aot.md`).
//!
//! # Why
//!
//! In the editor, scripts run in Spark's interpreter and its JIT, which
//! compiles hot functions while the game runs. A shipped game should start
//! fast from its first frame and run on platforms where generating code at
//! run time is not allowed, so an export translates every script into C
//! (`spark::aot`), builds one shared library for the player's platform
//! with the C compiler it finds, and ships it next to the executable. The
//! player loads it at start-up ([`scripts_library_for_executable`]); every
//! module it then compiles from the bundle runs the library's code.
//!
//! The library is an optimization, never a requirement: a module whose
//! fingerprint does not match (another engine build, an edited script)
//! runs in the interpreter and the JIT as before, and an export without a
//! C compiler ships without the library and says so in its notes.
//!
//! The library is built for the CPU of the player being shipped (read from
//! its executable header). A universal macOS player gets a universal
//! library (one build per CPU, joined with `lipo`).

use std::path::{Path, PathBuf};

use ember_core::assets::{AssetSource, FsAssetSource};

use crate::export_targets::ExportTarget;

/// What [`build`] shipped.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NativeScripts {
    /// Path of the shipped library.
    pub library: PathBuf,
    /// Script modules with native code.
    pub modules: usize,
    /// Functions with native code, over all modules.
    pub functions: usize,
    /// Size of the library in bytes.
    pub bytes: u64,
}

/// File name of the scripts library shipped with executable stem `stem`.
pub fn library_file_name(stem: &str, target: ExportTarget) -> String {
    let ext = match target {
        ExportTarget::Linux => "so",
        ExportTarget::Windows => "dll",
        ExportTarget::MacOs => "dylib",
    };
    format!("{stem}_scripts.{ext}")
}

/// Where an export puts the scripts library: next to the executable, or in
/// `Contents/Frameworks` of a macOS app (where code signing expects
/// libraries). `exe_dir` is the executable's folder.
pub fn library_path(exe_dir: &Path, stem: &str, target: ExportTarget) -> PathBuf {
    let name = library_file_name(stem, target);
    match target {
        ExportTarget::MacOs => exe_dir.with_file_name("Frameworks").join(name),
        ExportTarget::Linux | ExportTarget::Windows => exe_dir.join(name),
    }
}

/// Locates the scripts library of a player executable, where an export
/// put it ([`library_path`], or `game_scripts.*` as the bundle's
/// `game.pak` fallback).
pub fn scripts_library_for_executable(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let stem = exe.file_stem()?.to_str()?;
    let target = ExportTarget::host()?;
    let mut candidates = Vec::new();
    for s in [stem, "game"] {
        candidates.push(library_path(dir, s, target));
        candidates.push(dir.join(library_file_name(s, target)));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Rust target triples of the CPUs the executable at `path` runs on (two
/// for a universal macOS binary); empty if it is not a player executable.
pub fn player_triples(path: &Path) -> std::io::Result<Vec<&'static str>> {
    use std::io::Read;
    let mut head = Vec::with_capacity(4096);
    std::fs::File::open(path)?
        .take(4096)
        .read_to_end(&mut head)?;
    Ok(triples_of(&head))
}

fn u16_le(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|x| u16::from_le_bytes([x[0], x[1]]))
}

fn u32_le(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

fn u32_be(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]))
}

/// [`player_triples`] of a file's first bytes.
fn triples_of(b: &[u8]) -> Vec<&'static str> {
    let macho = |cpu: u32| match cpu {
        0x0100_0007 => Some("x86_64-apple-darwin"),
        0x0100_000c => Some("aarch64-apple-darwin"),
        _ => None,
    };
    match b {
        [0x7f, b'E', b'L', b'F', ..] => match u16_le(b, 18) {
            Some(62) => vec!["x86_64-unknown-linux-gnu"],
            Some(183) => vec!["aarch64-unknown-linux-gnu"],
            _ => Vec::new(),
        },
        [b'M', b'Z', ..] => {
            let machine = u32_le(b, 0x3c)
                .and_then(|o| usize::try_from(o).ok())
                .and_then(|o| o.checked_add(4))
                .and_then(|o| u16_le(b, o));
            match machine {
                Some(0x8664) => vec!["x86_64-pc-windows-gnu"],
                Some(0xaa64) => vec!["aarch64-pc-windows-msvc"],
                _ => Vec::new(),
            }
        }
        [0xcf, 0xfa, 0xed, 0xfe, ..] => u32_le(b, 4).and_then(macho).into_iter().collect(),
        [0xca, 0xfe, 0xba, 0xbe, ..] | [0xca, 0xfe, 0xba, 0xbf, ..] => {
            let entry = if b[3] == 0xbe { 20 } else { 32 };
            let count = u32_be(b, 4).unwrap_or(0).min(16) as usize;
            let mut out: Vec<&'static str> = (0..count)
                .filter_map(|i| u32_be(b, 8 + i * entry).and_then(macho))
                .collect();
            out.dedup();
            out
        }
        _ => Vec::new(),
    }
}

/// Compiles every script of the project the way the player will, and
/// translates them into C. `None` when no function is worth native code.
fn generate(source: &FsAssetSource) -> Result<Option<(String, usize, usize)>, String> {
    let runtime = crate::scripts::ScriptRuntime::new(u64::MAX)?;
    let mut generator = spark::aot::Generator::new();
    let (mut modules, mut functions) = (0, 0);
    for path in source.list() {
        if !path.ends_with(".spk") || !crate::export::is_packable(&path) {
            continue;
        }
        let Ok(text) = source.read_string(&path) else {
            continue;
        };
        // Scripts that do not compile were reported by validation; the
        // player reports them again.
        let Ok(module) = runtime.compile_in(source, &path, &text) else {
            continue;
        };
        let summary = generator.add(&module).map_err(|e| e.to_string())?;
        if summary.compiled > 0 {
            modules += 1;
            functions += summary.compiled;
        }
    }
    if functions == 0 {
        return Ok(None);
    }
    let c = generator.finish().map_err(|e| e.to_string())?;
    Ok(Some((c, modules, functions)))
}

/// Builds the scripts library of the project in `source` for the player
/// executable `player` into `out` (see [`library_path`]). `Ok(None)` when
/// no script has code worth compiling; `Err` explains why there is no
/// library (no C compiler for the target, ...). An older library at `out`
/// is removed first, so a failed build never leaves a stale one behind.
pub fn build(
    source: &FsAssetSource,
    player: &Path,
    out: &Path,
) -> Result<Option<NativeScripts>, String> {
    if out.exists() {
        std::fs::remove_file(out).map_err(|e| format!("{}: {e}", out.display()))?;
    }
    if !spark::aot::supported() {
        return Err("this editor build cannot generate native code".to_string());
    }
    let triples = player_triples(player).map_err(|e| format!("{}: {e}", player.display()))?;
    if triples.is_empty() {
        return Err(format!("{}: unknown CPU", player.display()));
    }
    let Some((c, modules, functions)) = generate(source)? else {
        return Ok(None);
    };
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let compile = |triple: &str, to: &Path| {
        let opts = spark::aot::CompileOptions {
            target: Some(triple.to_string()),
            ..Default::default()
        };
        spark::aot::compile(&c, to, &opts).map_err(|e| e.to_string())
    };
    if let [triple] = triples.as_slice() {
        compile(triple, out)?;
    } else {
        universal(&triples, out, compile)?;
    }
    let bytes = std::fs::metadata(out)
        .map_err(|e| format!("{}: {e}", out.display()))?
        .len();
    Ok(Some(NativeScripts {
        library: out.to_path_buf(),
        modules,
        functions,
        bytes,
    }))
}

/// Builds one library per CPU and joins them into the universal library
/// `out` with `lipo`.
fn universal(
    triples: &[&str],
    out: &Path,
    compile: impl Fn(&str, &Path) -> Result<spark::aot::Compiler, String>,
) -> Result<(), String> {
    let mut parts = Vec::new();
    let result = (|| {
        for t in triples {
            let part = out.with_extension(format!("{t}.dylib"));
            compile(t, &part)?;
            parts.push(part);
        }
        let tmp = out.with_extension("lipo.tmp");
        let o = std::process::Command::new("lipo")
            .arg("-create")
            .args(&parts)
            .arg("-output")
            .arg(&tmp)
            .output()
            .map_err(|e| format!("lipo (joins the per-CPU libraries): {e}"))?;
        if !o.status.success() {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "lipo: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ));
        }
        std::fs::rename(&tmp, out).map_err(|e| format!("{}: {e}", out.display()))
    })();
    for p in &parts {
        let _ = std::fs::remove_file(p);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export_targets::{BinaryFormat, sample_header};

    #[test]
    fn library_names_and_places_follow_the_target() {
        let exe_dir = Path::new("out/game.app/Contents/MacOS");
        assert_eq!(
            library_path(exe_dir, "game", ExportTarget::MacOs),
            Path::new("out/game.app/Contents/Frameworks/game_scripts.dylib")
        );
        assert_eq!(
            library_path(Path::new("out"), "my-game", ExportTarget::Windows),
            Path::new("out/my-game_scripts.dll")
        );
        assert_eq!(library_file_name("g", ExportTarget::Linux), "g_scripts.so");
    }

    #[test]
    fn player_cpus_are_read_from_the_executable_header() {
        assert_eq!(
            triples_of(&sample_header(BinaryFormat::Elf)),
            ["x86_64-unknown-linux-gnu"]
        );
        assert_eq!(
            triples_of(&sample_header(BinaryFormat::Pe)),
            ["x86_64-pc-windows-gnu"]
        );
        assert_eq!(
            triples_of(&sample_header(BinaryFormat::MachO)),
            ["x86_64-apple-darwin"]
        );
        let mut arm = sample_header(BinaryFormat::Elf);
        arm[18..20].copy_from_slice(&183u16.to_le_bytes());
        assert_eq!(triples_of(&arm), ["aarch64-unknown-linux-gnu"]);
        // A universal binary: both CPUs, in the order of its records.
        let mut fat = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2];
        for cpu in [0x0100_000c_u32, 0x0100_0007] {
            let mut rec = [0u8; 20];
            rec[..4].copy_from_slice(&cpu.to_be_bytes());
            fat.extend_from_slice(&rec);
        }
        assert_eq!(
            triples_of(&fat),
            ["aarch64-apple-darwin", "x86_64-apple-darwin"]
        );
        assert!(triples_of(b"#!/bin/sh\n").is_empty());
        let mut odd = sample_header(BinaryFormat::Elf);
        odd[18..20].copy_from_slice(&3u16.to_le_bytes());
        assert!(triples_of(&odd).is_empty());
    }

    #[test]
    fn the_library_is_found_next_to_the_executable() {
        let dir = tempfile::tempdir().unwrap();
        let Some(target) = ExportTarget::host() else {
            return;
        };
        let exe_dir = if target == ExportTarget::MacOs {
            dir.path().join("g.app/Contents/MacOS")
        } else {
            dir.path().to_path_buf()
        };
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join(format!("g{}", target.exe_suffix()));
        assert_eq!(scripts_library_for_executable(&exe), None);
        let lib = library_path(&exe_dir, "g", target);
        std::fs::create_dir_all(lib.parent().unwrap()).unwrap();
        std::fs::write(&lib, b"x").unwrap();
        assert_eq!(scripts_library_for_executable(&exe), Some(lib));
    }
}
