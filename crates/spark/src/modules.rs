//! Loading the module graph of `import` declarations.
//!
//! Imports are resolved at compile time and **statically linked**: every
//! imported function is compiled into the importing [`Module`](crate::Module)
//! and called by index, exactly like a function of the script itself, so an
//! import costs nothing at run time. The price is that a module must be
//! recompiled when one of its dependencies changes; [`Module::dependencies`]
//! lists them so hosts can do that on hot reload.
//!
//! Spark never touches the file system: the host supplies source text
//! through an [`ImportResolver`], which is also where host path rules (for
//! the Ember engine: project-relative asset paths validated by
//! `normalize_path`) are enforced. The loader detects import cycles, bounds
//! the size of the graph, and parses each file once even when it is reached
//! through several paths.
//!
//! [`Module::dependencies`]: crate::Module::dependencies

use crate::ast::{Ident, Program};
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::rc::Rc;

/// Maximum number of modules (including the root script) in one
/// compilation.
pub const MAX_MODULES: usize = 256;
/// Maximum length of an import chain (`a` imports `b` imports `c` ...).
pub const MAX_IMPORT_DEPTH: usize = 32;
/// Maximum total source size of all modules of one compilation (64 MiB).
pub const MAX_TOTAL_SOURCE: usize = 64 << 20;
/// Maximum length of an import path in bytes.
pub const MAX_IMPORT_PATH_LEN: usize = 1024;
/// Errors of an imported module listed in the diagnostic at the `import`.
const MAX_LISTED_ERRORS: usize = 10;

/// The source of an imported module, as returned by an [`ImportResolver`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedImport {
    /// Canonical path of the module. Two imports that resolve to the same
    /// canonical path are the same module (it is loaded once), and the path
    /// is what [`Module::dependencies`](crate::Module::dependencies) reports.
    pub path: String,
    /// The module's source text.
    pub source: String,
}

/// Supplies the source text of imported modules.
///
/// `from` is the canonical path of the importing module and `path` the
/// string written after `import`. Return `Err(message)` for paths the host
/// rejects or files that do not exist; the message is shown at the import.
pub trait ImportResolver {
    /// Resolves one import.
    ///
    /// # Errors
    /// A human-readable reason why the module cannot be imported.
    fn resolve(&mut self, from: &str, path: &str) -> Result<ResolvedImport, String>;
}

/// An [`ImportResolver`] over an in-memory map of path → source (paths are
/// used verbatim). Useful for tests and tools.
#[derive(Clone, Debug, Default)]
pub struct SourceMap {
    files: HashMap<String, String>,
}

impl SourceMap {
    /// An empty map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds (or replaces) a file.
    pub fn insert(&mut self, path: impl Into<String>, source: impl Into<String>) -> &mut Self {
        self.files.insert(path.into(), source.into());
        self
    }

    /// Builder-style [`SourceMap::insert`].
    #[must_use]
    pub fn with(mut self, path: impl Into<String>, source: impl Into<String>) -> Self {
        self.insert(path, source);
        self
    }
}

impl ImportResolver for SourceMap {
    fn resolve(&mut self, _from: &str, path: &str) -> Result<ResolvedImport, String> {
        match self.files.get(path) {
            Some(source) => Ok(ResolvedImport {
                path: path.to_string(),
                source: source.clone(),
            }),
            None => Err("file not found".to_string()),
        }
    }
}

/// The resolver used by [`compile`](crate::compile): imports are not
/// available.
#[derive(Debug)]
pub(crate) struct NoImports;

impl ImportResolver for NoImports {
    fn resolve(&mut self, _from: &str, _path: &str) -> Result<ResolvedImport, String> {
        Err("this host does not support imports".to_string())
    }
}

/// A dependency of a compiled module (see
/// [`Module::dependencies`](crate::Module::dependencies)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    /// Canonical path as returned by the resolver.
    pub path: String,
    /// 64-bit FNV-1a hash of the source text that was compiled.
    pub hash: u64,
}

/// An import edge of a unit.
#[derive(Clone, Debug)]
pub(crate) struct UnitImport {
    /// The name the module is visible under (`util`).
    pub(crate) alias: Ident,
    /// Index of the imported unit.
    pub(crate) target: usize,
    /// Span of the `import` declaration.
    pub(crate) span: Span,
}

/// An import of a *script* (a file with per-instance state, see
/// [`Program::is_script`]): the importer sees its handle type, not its
/// code, so the edge needs no ordering and may form cycles.
#[derive(Clone, Debug)]
pub(crate) struct ScriptImport {
    /// The name the script type is visible under (`health`).
    pub(crate) alias: Ident,
    /// Canonical path of the script.
    pub(crate) path: Rc<str>,
    /// Span of the `import` declaration.
    pub(crate) span: Span,
}

/// A script reached through a [`ScriptImport`]: parsed (to tell it from a
/// module) but not checked as part of the compilation; its interface is
/// extracted separately.
pub(crate) struct ScriptSource {
    pub(crate) path: Rc<str>,
    pub(crate) program: Program,
    pub(crate) diags: Vec<Diagnostic>,
    pub(crate) hash: u64,
    pub(crate) len: usize,
}

impl fmt::Debug for ScriptSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptSource")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// One source file of the compilation.
pub(crate) struct Unit {
    pub(crate) path: Rc<str>,
    pub(crate) program: Program,
    pub(crate) imports: Vec<UnitImport>,
    /// Scripts imported for their handle type.
    pub(crate) script_imports: Vec<ScriptImport>,
    /// Diagnostics located in this file.
    pub(crate) diags: Vec<Diagnostic>,
    pub(crate) hash: u64,
}

impl fmt::Debug for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Unit")
            .field("path", &self.path)
            .field("imports", &self.imports.len())
            .finish_non_exhaustive()
    }
}

/// All files of a compilation. `order` lists unit indices with every
/// dependency before its dependents; the root (index 0) is last.
#[derive(Debug)]
pub(crate) struct Graph {
    pub(crate) units: Vec<Unit>,
    pub(crate) order: Vec<usize>,
    /// Scripts imported for their handle type (any unit), by path.
    pub(crate) scripts: Vec<ScriptSource>,
}

impl Graph {
    /// Returns `true` if any unit has an error.
    pub(crate) fn has_errors(&self) -> bool {
        self.units
            .iter()
            .any(|u| u.diags.iter().any(Diagnostic::is_error))
    }

    /// Dependencies of the root module, sorted by path: the imported
    /// modules and scripts (a script importing itself is not listed).
    pub(crate) fn dependencies(&self) -> Vec<Dependency> {
        let root = &self.units[0].path;
        let mut deps: Vec<Dependency> = self.units[1..]
            .iter()
            .map(|u| Dependency {
                path: u.path.to_string(),
                hash: u.hash,
            })
            .chain(
                self.scripts
                    .iter()
                    .filter(|s| s.path != *root)
                    .map(|s| Dependency {
                        path: s.path.to_string(),
                        hash: s.hash,
                    }),
            )
            .collect();
        deps.sort_by(|a, b| a.path.cmp(&b.path));
        deps.dedup_by(|a, b| a.path == b.path);
        deps
    }

    /// Moves the errors of imported modules to the `import` declarations
    /// that (transitively) brought them in, and returns the root's
    /// diagnostics. Warnings of imported modules are dropped (they are
    /// reported when the module itself is compiled).
    pub(crate) fn into_root_diagnostics(mut self) -> Vec<Diagnostic> {
        // Per unit: the units with errors of their own that it reaches
        // (itself included), so that a broken module imported along two
        // paths is listed once.
        let mut origins: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); self.units.len()];
        let mut listed: BTreeSet<usize> = BTreeSet::new();
        for &u in &self.order {
            if self.units[u].diags.iter().any(Diagnostic::is_error) {
                origins[u].insert(u);
            }
            let imports = self.units[u].imports.clone();
            for imp in imports {
                let target = &self.units[imp.target];
                let errors: Vec<&Diagnostic> =
                    target.diags.iter().filter(|d| d.is_error()).collect();
                if errors.is_empty() {
                    continue;
                }
                let reached = origins[imp.target].clone();
                origins[u].extend(reached.iter().copied());
                if u == 0 && !reached.is_empty() && reached.is_subset(&listed) {
                    let first = reached.iter().next().copied().unwrap_or(imp.target);
                    let d = Diagnostic::error(
                        format!("imported module `{}` has an error", target.path),
                        imp.span,
                    )
                    .with_note(format!(
                        "it imports `{}`, whose errors are listed above",
                        self.units[first].path
                    ));
                    self.units[u].diags.push(d);
                    continue;
                }
                if u == 0 {
                    listed.extend(reached);
                }
                let target = &self.units[imp.target];
                let mut d = Diagnostic::error(
                    format!(
                        "imported module `{}` has {}",
                        target.path,
                        if errors.len() == 1 {
                            "an error".to_string()
                        } else {
                            format!("{} errors", errors.len())
                        }
                    ),
                    imp.span,
                );
                for e in errors.iter().take(MAX_LISTED_ERRORS) {
                    // Errors folded from deeper imports already name their
                    // own location in their notes.
                    d = d.with_note(format!(
                        "{}:{}:{}: {}",
                        target.path, e.span.line, e.span.col, e.message
                    ));
                    for n in e.notes.iter().filter(|n| !n.starts_with("help:")) {
                        d = d.with_note(format!("  {n}"));
                    }
                }
                if errors.len() > MAX_LISTED_ERRORS {
                    d = d.with_note(format!("... and {} more", errors.len() - MAX_LISTED_ERRORS));
                }
                self.units[u].diags.push(d);
            }
        }
        std::mem::take(&mut self.units[0].diags)
    }
}

/// 64-bit FNV-1a hash of a source text, as recorded in
/// [`Dependency::hash`] (compare it with the current text of a dependency to
/// detect changes).
pub fn source_hash(source: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in source.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The module name an import is visible under: the alias, or the file stem
/// (`scripts/enemy_ai.spk` → `enemy_ai`).
fn import_alias(path: &str) -> Option<String> {
    let file = path.rsplit(['/', '\\']).next()?;
    let stem = file.split('.').next()?;
    let mut chars = stem.bytes();
    let first = chars.next()?;
    let valid = (first.is_ascii_alphabetic() || first == b'_')
        && chars.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && crate::lexer::TokenKind::keyword(stem).is_none();
    valid.then(|| stem.to_string())
}

/// Where an import leads.
enum Edge {
    /// A module: checked and linked into the importer.
    Module(usize),
    /// A script: only its handle type is visible.
    Script(Rc<str>),
}

struct Loader<'r> {
    resolver: &'r mut dyn ImportResolver,
    units: Vec<Unit>,
    scripts: Vec<ScriptSource>,
    script_paths: HashMap<Rc<str>, usize>,
    by_path: HashMap<Rc<str>, usize>,
    stack: Vec<usize>,
    order: Vec<usize>,
    total_source: usize,
    limit_reported: bool,
}

/// Loads (resolves and parses) every module reachable from the root.
pub(crate) fn load(
    root_path: &str,
    root_source: &str,
    root_program: Program,
    root_diags: Vec<Diagnostic>,
    resolver: &mut dyn ImportResolver,
) -> Graph {
    load_sized(
        root_path,
        root_source.len(),
        root_program,
        root_diags,
        resolver,
    )
}

/// [`load`] for a root whose source is `root_len` bytes long.
pub(crate) fn load_sized(
    root_path: &str,
    root_len: usize,
    root_program: Program,
    root_diags: Vec<Diagnostic>,
    resolver: &mut dyn ImportResolver,
) -> Graph {
    let path: Rc<str> = Rc::from(root_path);
    let mut loader = Loader {
        resolver,
        units: vec![Unit {
            path: Rc::clone(&path),
            program: root_program,
            imports: Vec::new(),
            script_imports: Vec::new(),
            diags: root_diags,
            // Only the hashes of imported modules are reported; hashing the
            // root would cost a pass over the whole source.
            hash: 0,
        }],
        by_path: HashMap::from([(path, 0)]),
        scripts: Vec::new(),
        script_paths: HashMap::new(),
        stack: vec![0],
        order: Vec::new(),
        total_source: root_len,
        limit_reported: false,
    };
    loader.visit(0);
    Graph {
        units: loader.units,
        order: loader.order,
        scripts: loader.scripts,
    }
}

impl Loader<'_> {
    fn visit(&mut self, u: usize) {
        let decls = self.units[u].program.imports.clone();
        for decl in decls {
            if let Some(edge) = self.import(u, &decl.path, decl.path_span) {
                let alias = match &decl.alias {
                    Some(a) => a.clone(),
                    None => match import_alias(&decl.path) {
                        Some(name) => Ident {
                            name,
                            span: decl.path_span,
                        },
                        None => {
                            self.units[u].diags.push(
                                Diagnostic::error(
                                    format!("cannot derive a module name from `{}`", decl.path),
                                    decl.path_span,
                                )
                                .with_note(
                                    "help: name the module explicitly: `import \"...\" as name`",
                                ),
                            );
                            continue;
                        }
                    },
                };
                match edge {
                    Edge::Module(target) => self.units[u].imports.push(UnitImport {
                        alias,
                        target,
                        span: decl.span,
                    }),
                    Edge::Script(path) => self.units[u].script_imports.push(ScriptImport {
                        alias,
                        path,
                        span: decl.span,
                    }),
                }
            }
        }
        self.order.push(u);
    }

    fn error(&mut self, u: usize, d: Diagnostic) {
        self.units[u].diags.push(d);
    }

    /// Resolves one import of unit `u`, loading the target if needed.
    /// The edge of a script importing itself (for its own handle type).
    fn self_import(&mut self, target: usize) -> Edge {
        let path = Rc::clone(&self.units[target].path);
        if let Some(&s) = self.script_paths.get(&path) {
            return Edge::Script(Rc::clone(&self.scripts[s].path));
        }
        self.script_paths
            .insert(Rc::clone(&path), self.scripts.len());
        self.scripts.push(ScriptSource {
            path: Rc::clone(&path),
            program: self.units[target].program.clone(),
            diags: Vec::new(),
            hash: 0,
            len: 0,
        });
        Edge::Script(path)
    }

    fn import(&mut self, u: usize, path: &str, span: Span) -> Option<Edge> {
        if path.is_empty() {
            self.error(u, Diagnostic::error("import path is empty", span));
            return None;
        }
        if path.len() > MAX_IMPORT_PATH_LEN || path.chars().any(char::is_control) {
            self.error(
                u,
                Diagnostic::error(
                    format!("invalid import path (at most {MAX_IMPORT_PATH_LEN} printable bytes)"),
                    span,
                ),
            );
            return None;
        }
        let from = Rc::clone(&self.units[u].path);
        if u == 0 && *from == *path && self.units[0].program.is_script() {
            // A script naming its own handle type needs no resolver: its
            // source is the root's.
            return Some(self.self_import(0));
        }
        let resolved = match self.resolver.resolve(&from, path) {
            Ok(r) => r,
            Err(msg) => {
                self.error(
                    u,
                    Diagnostic::error(format!("cannot import `{path}`: {msg}"), span),
                );
                return None;
            }
        };
        if let Some(&s) = self.script_paths.get(resolved.path.as_str()) {
            return Some(Edge::Script(Rc::clone(&self.scripts[s].path)));
        }
        if let Some(&target) = self.by_path.get(resolved.path.as_str()) {
            if self.units[target].program.is_script() {
                return Some(self.self_import(target));
            }
            if let Some(pos) = self.stack.iter().position(|&s| s == target) {
                let mut chain: Vec<&str> = self.stack[pos..]
                    .iter()
                    .map(|&s| &*self.units[s].path)
                    .collect();
                chain.push(&self.units[target].path);
                let msg = format!("import cycle: {}", chain.join(" -> "));
                self.error(
                    u,
                    Diagnostic::error(msg, span)
                        .with_note("modules cannot import each other; move the shared code into a third module"),
                );
                return None;
            }
            return Some(Edge::Module(target));
        }
        if self.units.len() >= MAX_MODULES || self.stack.len() >= MAX_IMPORT_DEPTH {
            if !self.limit_reported {
                self.limit_reported = true;
                self.error(
                    u,
                    Diagnostic::error(
                        format!(
                            "too many imported modules (at most {MAX_MODULES} modules and import chains of {MAX_IMPORT_DEPTH})"
                        ),
                        span,
                    ),
                );
            }
            return None;
        }
        if resolved.source.len() > crate::MAX_SOURCE_LEN
            || self.total_source + resolved.source.len() > MAX_TOTAL_SOURCE
        {
            self.error(
                u,
                Diagnostic::error(
                    format!(
                        "cannot import `{path}`: the source is too large (at most {} bytes per file and {MAX_TOTAL_SOURCE} bytes in total)",
                        crate::MAX_SOURCE_LEN
                    ),
                    span,
                ),
            );
            return None;
        }
        self.total_source += resolved.source.len();
        let (mut program, diags) = crate::parser::parse(&resolved.source);
        // Only the file being tested runs its tests.
        program.strip_tests();
        let canonical: Rc<str> = Rc::from(resolved.path.as_str());
        if program.is_script() {
            self.script_paths
                .insert(Rc::clone(&canonical), self.scripts.len());
            self.scripts.push(ScriptSource {
                path: Rc::clone(&canonical),
                hash: source_hash(&resolved.source),
                len: resolved.source.len(),
                program,
                diags,
            });
            return Some(Edge::Script(canonical));
        }
        let index = self.units.len();
        self.by_path.insert(Rc::clone(&canonical), index);
        self.units.push(Unit {
            path: canonical,
            hash: source_hash(&resolved.source),
            program,
            imports: Vec::new(),
            script_imports: Vec::new(),
            diags,
        });
        self.stack.push(index);
        self.visit(index);
        self.stack.pop();
        Some(Edge::Module(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(files: &[(&str, &str)], root: &str) -> Graph {
        let mut map = SourceMap::new();
        for (p, s) in files {
            map.insert(*p, *s);
        }
        let (program, diags) = crate::parser::parse(root);
        load("main.spk", root, program, diags, &mut map)
    }

    #[test]
    fn aliases_from_file_stems() {
        assert_eq!(
            import_alias("scripts/enemy_ai.spk").as_deref(),
            Some("enemy_ai")
        );
        assert_eq!(import_alias("util.spk").as_deref(), Some("util"));
        assert_eq!(import_alias("scripts/9lives.spk"), None);
        assert_eq!(import_alias("scripts/my-lib.spk"), None);
        assert_eq!(import_alias("scripts/match.spk"), None);
    }

    #[test]
    fn diamond_imports_load_each_file_once() {
        let g = graph(
            &[
                ("a.spk", "import \"c.spk\"\nfn fa() { }"),
                ("b.spk", "import \"c.spk\"\nfn fb() { }"),
                ("c.spk", "fn fc() { }"),
            ],
            "import \"a.spk\"\nimport \"b.spk\"",
        );
        assert!(!g.has_errors());
        assert_eq!(g.units.len(), 4);
        // Dependencies come before dependents; the root is last.
        let pos = |p: &str| {
            g.order
                .iter()
                .position(|&u| &*g.units[u].path == p)
                .unwrap()
        };
        assert!(pos("c.spk") < pos("a.spk") && pos("c.spk") < pos("b.spk"));
        assert_eq!(*g.order.last().unwrap(), 0);
        let deps: Vec<String> = g.dependencies().into_iter().map(|d| d.path).collect();
        assert_eq!(deps, vec!["a.spk", "b.spk", "c.spk"]);
    }

    #[test]
    fn cycles_and_missing_files_are_reported() {
        let g = graph(
            &[("a.spk", "import \"b.spk\""), ("b.spk", "import \"a.spk\"")],
            "import \"a.spk\"\nimport \"nope.spk\"\nimport \"\"",
        );
        let d = g.into_root_diagnostics();
        let msgs: Vec<&str> = d.iter().map(|d| d.message.as_str()).collect();
        assert!(
            msgs.iter()
                .any(|m| m.contains("cannot import `nope.spk`: file not found")),
            "{msgs:?}"
        );
        assert!(msgs.iter().any(|m| m.contains("import path is empty")));
        let folded = d
            .iter()
            .find(|d| d.message.contains("imported module `a.spk` has"))
            .expect("errors of a.spk are reported at its import");
        assert!(
            folded
                .notes
                .iter()
                .any(|n| n.contains("import cycle: a.spk -> b.spk -> a.spk")),
            "{folded:#?}"
        );
    }

    #[test]
    fn self_import_is_a_cycle() {
        let mut map = SourceMap::new().with("main.spk", "");
        let src = "import \"main.spk\"";
        let (program, diags) = crate::parser::parse(src);
        let g = load("main.spk", src, program, diags, &mut map);
        let d = g.into_root_diagnostics();
        assert!(d[0].message.contains("import cycle: main.spk -> main.spk"));
    }

    #[test]
    fn import_chains_are_bounded() {
        let mut files = Vec::new();
        for i in 0..40 {
            files.push((format!("m{i}.spk"), format!("import \"m{}.spk\"", i + 1)));
        }
        files.push(("m40.spk".to_string(), String::new()));
        let mut map = SourceMap::new();
        for (p, s) in &files {
            map.insert(p.clone(), s.clone());
        }
        let src = "import \"m0.spk\"";
        let (program, diags) = crate::parser::parse(src);
        let g = load("main.spk", src, program, diags, &mut map);
        assert!(g.has_errors());
        let d = g.into_root_diagnostics();
        let text = format!("{d:?}");
        assert!(text.contains("too many imported modules"), "{text}");
    }

    #[test]
    fn no_imports_resolver_rejects() {
        assert!(
            NoImports
                .resolve("a", "b")
                .unwrap_err()
                .contains("does not support")
        );
        assert_ne!(source_hash("a"), source_hash("b"));
    }
}
