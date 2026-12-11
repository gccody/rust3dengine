//! Finding and running a C compiler for ahead-of-time libraries.
//!
//! The generated C needs nothing but a C11 compiler: no headers beyond the
//! standard ones, no libraries beyond the C runtime. GCC, Clang (including
//! the MinGW cross compilers that build Windows libraries on Linux) and
//! MSVC are supported. The flags keep floating point exact (no FMA
//! contraction, no fast-math) and integer overflow defined where the
//! generated code relies on it, so the library computes what the
//! interpreter computes.

use super::AotError;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The target triple this crate was built for.
pub(super) const HOST: &str = env!("SPARK_TARGET");

/// Longest compiler output kept in an error.
const MAX_OUTPUT: usize = 4000;

/// The command-line conventions of a compiler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompilerKind {
    /// GCC or Clang (`-O2 -shared ...`).
    Gnu,
    /// Microsoft's `cl.exe` (`/O2 /LD ...`).
    Msvc,
}

/// A C compiler and the arguments it needs for the target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compiler {
    /// The executable.
    pub program: PathBuf,
    /// Its conventions.
    pub kind: CompilerKind,
    /// Extra arguments before the standard ones (e.g. `-arch arm64`).
    pub args: Vec<String>,
}

impl Compiler {
    /// A compiler at `program`, its kind guessed from the name (`cl` is
    /// MSVC, anything else GCC-like).
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        let program = program.into();
        let kind = match program.file_stem().and_then(|s| s.to_str()) {
            Some(s) if s.eq_ignore_ascii_case("cl") => CompilerKind::Msvc,
            _ => CompilerKind::Gnu,
        };
        Self {
            program,
            kind,
            args: Vec::new(),
        }
    }

    /// Compiles `src` into the shared library `out` for `target` (`None`:
    /// this machine), running in `dir`.
    pub(super) fn build(
        &self,
        src: &Path,
        out: &Path,
        target: Option<&str>,
        dir: &Path,
    ) -> Result<(), AotError> {
        let t = target.unwrap_or(HOST);
        let mut cmd = Command::new(&self.program);
        cmd.current_dir(dir).args(&self.args);
        match self.kind {
            CompilerKind::Gnu => {
                cmd.args([
                    "-std=c11",
                    "-O2",
                    "-shared",
                    "-fno-strict-aliasing",
                    "-ffp-contract=off",
                    "-fno-math-errno",
                    "-fvisibility=hidden",
                    // The generated code has no stack buffers to guard (every
                    // access is checked); distributions enable the guard by
                    // default, a canary in every function taking an address.
                    "-fno-stack-protector",
                    "-w",
                ]);
                if t.contains("windows") {
                    // No dependency on MinGW's runtime DLLs.
                    cmd.arg("-static-libgcc");
                } else {
                    cmd.arg("-fPIC");
                }
                cmd.arg("-o").arg(out).arg(src);
                if t.contains("linux") {
                    cmd.arg("-lm");
                }
            }
            CompilerKind::Msvc => {
                let mut fe = std::ffi::OsString::from("/Fe");
                fe.push(out);
                let mut fo = std::ffi::OsString::from("/Fo");
                fo.push(dir);
                fo.push(std::path::MAIN_SEPARATOR_STR);
                cmd.args([
                    "/nologo",
                    "/O2",
                    "/GS-",
                    "/LD",
                    "/fp:precise",
                    "/std:c11",
                    "/w",
                ])
                .arg(fo)
                .arg(fe)
                .arg(src)
                .args(["/link", "/NOIMPLIB", "/NOEXP"]);
            }
        }
        let command = format!("{cmd:?}");
        let o = cmd.output().map_err(|e| AotError::Compile {
            command: command.clone(),
            output: e.to_string(),
        })?;
        if o.status.success() && out.exists() {
            return Ok(());
        }
        let mut output = String::from_utf8_lossy(&o.stderr).into_owned();
        output.push_str(&String::from_utf8_lossy(&o.stdout));
        if output.len() > MAX_OUTPUT {
            let mut cut = MAX_OUTPUT;
            while !output.is_char_boundary(cut) {
                cut -= 1;
            }
            output.truncate(cut);
            output.push_str("...");
        }
        Err(AotError::Compile { command, output })
    }
}

/// Finds a C compiler that builds libraries for the Rust target triple
/// `target` (`None`: this machine): `SPARK_AOT_CC` if set, else the usual
/// names on `PATH` (cross compilers for other platforms: MinGW for
/// Windows, `aarch64-linux-gnu-gcc`, osxcross for macOS).
pub fn find_compiler(target: Option<&str>) -> Result<Compiler, AotError> {
    if let Some(cc) = std::env::var_os("SPARK_AOT_CC").filter(|v| !v.is_empty()) {
        return Ok(Compiler::new(PathBuf::from(cc)));
    }
    let t = target.unwrap_or(HOST);
    let candidates = candidates(t);
    for (name, args) in &candidates {
        if let Some(p) = on_path(name) {
            let mut c = Compiler::new(p);
            c.args = args.iter().map(|a| (*a).to_string()).collect();
            return Ok(c);
        }
    }
    let names: Vec<&str> = candidates.iter().map(|(n, _)| *n).collect();
    Err(AotError::NoCompiler(format!(
        "none of {} on PATH for {t} (set SPARK_AOT_CC to choose one)",
        names.join(", ")
    )))
}

/// Compiler names (and extra arguments) to try for target `t`.
fn candidates(t: &str) -> Vec<(&'static str, Vec<&'static str>)> {
    let arch = t.split('-').next().unwrap_or("");
    let host_arch = HOST.split('-').next().unwrap_or("");
    let same_os = os_of(t) == os_of(HOST);
    match (os_of(t), same_os) {
        ("windows", true) => vec![("clang", vec![]), ("gcc", vec![]), ("cl", vec![])],
        ("windows", false) => match arch {
            "aarch64" => vec![("aarch64-w64-mingw32-clang", vec![])],
            _ => vec![
                ("x86_64-w64-mingw32-gcc", vec![]),
                ("x86_64-w64-mingw32-clang", vec![]),
            ],
        },
        ("macos", true) => {
            let a = if arch == "aarch64" { "arm64" } else { "x86_64" };
            vec![("cc", vec!["-arch", a]), ("clang", vec!["-arch", a])]
        }
        ("macos", false) => match arch {
            "aarch64" => vec![("oa64-clang", vec![])],
            _ => vec![("o64-clang", vec![])],
        },
        (_, true) if arch == host_arch => vec![("cc", vec![]), ("clang", vec![]), ("gcc", vec![])],
        ("linux", _) => match arch {
            "aarch64" => vec![("aarch64-linux-gnu-gcc", vec![])],
            _ => vec![("x86_64-linux-gnu-gcc", vec![])],
        },
        _ => vec![("cc", vec![])],
    }
}

fn os_of(t: &str) -> &'static str {
    if t.contains("windows") {
        "windows"
    } else if t.contains("apple") {
        "macos"
    } else if t.contains("linux") {
        "linux"
    } else {
        "other"
    }
}

/// The path of executable `name` on `PATH`.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: &[&str] = if cfg!(windows) { &["exe", ""] } else { &[""] };
    for dir in std::env::split_paths(&path) {
        for ext in exts {
            let mut p = dir.join(name);
            if !ext.is_empty() {
                p.set_extension(ext);
            }
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_follow_the_target() {
        let win = candidates("x86_64-pc-windows-msvc");
        if os_of(HOST) == "windows" {
            assert_eq!(win[0].0, "clang");
        } else {
            assert_eq!(win[0].0, "x86_64-w64-mingw32-gcc");
        }
        assert!(!candidates(HOST).is_empty());
        assert_eq!(os_of("aarch64-apple-darwin"), "macos");
        assert_eq!(Compiler::new("C:/VS/bin/cl.exe").kind, CompilerKind::Msvc);
        assert_eq!(Compiler::new("/usr/bin/gcc").kind, CompilerKind::Gnu);
    }
}
