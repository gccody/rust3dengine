//! Ahead-of-time compilation of Spark modules to native code, for release
//! builds (see `docs/spark/aot.md`).
//!
//! An export translates every script module into C with [`Generator`],
//! builds one shared library for the target platform with [`compile`], and
//! ships it next to the game. The player calls [`load`] at start-up;
//! modules compiled afterwards run the library's code wherever it has code
//! for them (matched by a fingerprint of their bytecode, types and host
//! imports), and fall back to the interpreter and the JIT otherwise.
//!
//! The generated code follows the JIT's contract exactly: results, errors,
//! stack traces and instruction counts are the same in all three tiers, and
//! `SPARK_JIT=0` turns ahead-of-time code off along with the JIT.
//!
//! In builds without the native-code tier (the `jit` feature off, or a CPU
//! architecture it does not support) generation and loading report
//! [`AotError::Unsupported`].

mod cc;

use crate::bytecode::Module;
use std::path::{Path, PathBuf};

pub use cc::{Compiler, CompilerKind, find_compiler};

/// Why an ahead-of-time step failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AotError {
    /// This build has no native-code tier, or the platform cannot load
    /// native libraries.
    Unsupported,
    /// No C compiler for the target was found (the message says what was
    /// looked for).
    NoCompiler(String),
    /// The C compiler failed.
    Compile {
        /// The command that ran.
        command: String,
        /// What it printed (truncated).
        output: String,
    },
    /// Reading or writing a file failed.
    Io(String),
    /// The library could not be loaded.
    Load(String),
}

impl std::fmt::Display for AotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => write!(
                f,
                "ahead-of-time compilation is not supported by this build"
            ),
            Self::NoCompiler(e) => write!(f, "no C compiler found: {e}"),
            Self::Compile { command, output } => {
                write!(f, "the C compiler failed ({command}): {output}")
            }
            Self::Io(e) => write!(f, "{e}"),
            Self::Load(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for AotError {}

/// What the generator made of one module.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModuleSummary {
    /// Functions in the module (its own and those of its imports).
    pub functions: usize,
    /// Functions translated to C.
    pub compiled: usize,
    /// Functions left to the interpreter by the analysis or the generator,
    /// with the reason (a refusal by the analysis also keeps the JIT from
    /// compiling them). Functions not worth compiling are not listed.
    pub refused: Vec<(String, String)>,
}

/// Builds the C source of one library from any number of modules.
#[derive(Debug, Default)]
pub struct Generator {
    #[cfg(spark_jit)]
    inner: crate::jit::aot::Generator,
    all: bool,
    modules: usize,
}

impl Generator {
    /// An empty library.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Translates every function the JIT could compile, not only those
    /// expected to beat the interpreter (and their callees). For tests and
    /// measurements.
    #[must_use]
    pub fn all_functions(mut self) -> Self {
        self.all = true;
        self
    }

    /// Adds the code of `module`. The module must be compiled exactly as
    /// the player will compile it (same source, same host registry), or
    /// its fingerprint will not match and the player ignores the code.
    pub fn add<C>(&mut self, module: &Module<C>) -> Result<ModuleSummary, AotError> {
        #[cfg(spark_jit)]
        {
            let select = if self.all {
                crate::jit::aot::Select::All
            } else {
                crate::jit::aot::Select::Profitable
            };
            let r = self.inner.add(module, select);
            self.modules += 1;
            Ok(ModuleSummary {
                functions: r.functions,
                compiled: r.compiled,
                refused: r.refused,
            })
        }
        #[cfg(not(spark_jit))]
        {
            let _ = module;
            Err(AotError::Unsupported)
        }
    }

    /// Modules added so far.
    #[must_use]
    pub fn modules(&self) -> usize {
        self.modules
    }

    /// The library's complete C source.
    pub fn finish(self) -> Result<String, AotError> {
        #[cfg(spark_jit)]
        {
            Ok(self.inner.finish())
        }
        #[cfg(not(spark_jit))]
        {
            Err(AotError::Unsupported)
        }
    }
}

/// What [`load`] found in a library.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadSummary {
    /// Modules with code in the library.
    pub modules: usize,
    /// Functions with code, over all modules.
    pub functions: usize,
}

/// Whether this build can generate and run ahead-of-time code.
#[must_use]
pub fn supported() -> bool {
    cfg!(spark_jit)
}

/// Loads the library at `path` for the rest of the process: modules
/// compiled from now on run its code where it has code for them. A library
/// generated by another engine build is refused (the scripts then run in
/// the interpreter and the JIT as usual).
pub fn load(path: &Path) -> Result<LoadSummary, AotError> {
    #[cfg(spark_jit)]
    {
        crate::jit::aot::load_library(path)
            .map(|l| LoadSummary {
                modules: l.modules,
                functions: l.functions,
            })
            .map_err(|e| match e {
                crate::jit::aot::LoadError::Unsupported => AotError::Unsupported,
                e => AotError::Load(e.to_string()),
            })
    }
    #[cfg(not(spark_jit))]
    {
        let _ = path;
        Err(AotError::Unsupported)
    }
}

/// How [`compile`] builds a library.
#[derive(Clone, Debug, Default)]
pub struct CompileOptions {
    /// The compiler to use; found with [`find_compiler`] when `None`.
    pub compiler: Option<Compiler>,
    /// Rust target triple of the player that loads the library (`None`:
    /// this machine's).
    pub target: Option<String>,
    /// Also keep the C source next to the library (`<library>.c`).
    pub keep_source: bool,
}

/// The file extension of a shared library for a Rust target triple
/// (`None`: this machine).
#[must_use]
pub fn library_extension(target: Option<&str>) -> &'static str {
    let t = target.unwrap_or(cc::HOST);
    if t.contains("windows") {
        "dll"
    } else if t.contains("apple") {
        "dylib"
    } else {
        "so"
    }
}

/// Builds the C source `source` (from [`Generator::finish`]) into the
/// shared library `out`, replacing it only once the build succeeded.
/// Returns the compiler used.
pub fn compile(source: &str, out: &Path, opts: &CompileOptions) -> Result<Compiler, AotError> {
    let target = opts.target.as_deref();
    let compiler = match &opts.compiler {
        Some(c) => c.clone(),
        None => find_compiler(target)?,
    };
    let dir = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    std::fs::create_dir_all(&dir).map_err(|e| AotError::Io(format!("{}: {e}", dir.display())))?;
    // The compiler runs in `dir`: the paths it gets must not be relative
    // to the current directory (`absolute`, not `canonicalize`, keeps
    // Windows paths free of the `\\?\` prefix some compilers reject).
    let dir =
        std::path::absolute(&dir).map_err(|e| AotError::Io(format!("{}: {e}", dir.display())))?;
    let stem = out
        .file_name()
        .map_or_else(|| "spark_aot".into(), |n| n.to_string_lossy().into_owned());
    let tag = format!(".{stem}.{}", std::process::id());
    let c_path = dir.join(format!("{tag}.c"));
    let tmp_out = dir.join(format!("{tag}.tmp"));
    std::fs::write(&c_path, source)
        .map_err(|e| AotError::Io(format!("{}: {e}", c_path.display())))?;
    let r = compiler.build(&c_path, &tmp_out, target, &dir);
    let r = r.and_then(|()| {
        std::fs::rename(&tmp_out, out).map_err(|e| AotError::Io(format!("{}: {e}", out.display())))
    });
    if opts.keep_source && r.is_ok() {
        let keep = out.with_extension(format!(
            "{}.c",
            out.extension()
                .map_or_else(String::new, |e| e.to_string_lossy().into_owned())
        ));
        let _ = std::fs::rename(&c_path, keep);
    }
    let _ = std::fs::remove_file(&c_path);
    let _ = std::fs::remove_file(&tmp_out);
    r.map(|()| compiler)
}
