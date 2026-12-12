//! Script interfaces: what other scripts see of a script.
//!
//! A *script* (a file that declares variables, signals or `pub fn`s, see
//! [`Program::is_script`](crate::ast::Program::is_script)) is attached to
//! entities and has per-instance state, so other scripts cannot link its
//! code the way they link a module's. They reach a running instance
//! through a typed **handle** instead (`e.script(health)`), and the
//! compiler checks every use of a handle against the script's
//! *interface*: its public variables (`export var`, `pub var`, `pub let`),
//! its `pub fn`s and its signals.
//!
//! An interface is extracted from the script's declarations alone —
//! types, constants, variable types and function signatures — without
//! checking function bodies. That is what lets two scripts refer to each
//! other (a player calling `enemy.take_hit` while the enemy calls
//! `player.add_score`): extracting one interface never needs the other's,
//! because a script type named in a signature is nominal (its path).

use crate::check;
use crate::diagnostic::Diagnostic;
use crate::host::HostRegistry;
use crate::modules::{self, Dependency, Graph, ImportResolver};
use crate::types::{ScriptType, Type};
use std::collections::HashMap;
use std::rc::Rc;

/// A public variable of a script: `export var`, `pub var` or `pub let`.
#[derive(Clone, Debug, PartialEq)]
pub struct PublicVar {
    /// Variable name.
    pub name: String,
    /// Declared or inferred type.
    pub ty: Type,
    /// Other scripts may assign it (`var`, not `let`).
    pub writable: bool,
    /// Shown and edited in the editor (`export var`).
    pub exported: bool,
}

/// A `pub fn` of a script.
#[derive(Clone, Debug, PartialEq)]
pub struct PublicFn {
    /// Function name.
    pub name: String,
    /// Parameter names and types.
    pub params: Vec<(String, Type)>,
    /// Return type (`unit` for procedures).
    pub ret: Type,
}

impl PublicFn {
    /// `(by: entity, amount: float) -> bool`-style signature text.
    #[must_use]
    pub fn signature(&self) -> String {
        let params: Vec<String> = self
            .params
            .iter()
            .map(|(n, t)| format!("{n}: {t}"))
            .collect();
        if self.ret == Type::Unit {
            format!("({})", params.join(", "))
        } else {
            format!("({}) -> {}", params.join(", "), self.ret)
        }
    }

    /// The parameter types.
    #[must_use]
    pub fn param_types(&self) -> Vec<Type> {
        self.params.iter().map(|(_, t)| t.clone()).collect()
    }
}

/// A `signal` a script declares.
#[derive(Clone, Debug, PartialEq)]
pub struct SignalInfo {
    /// Signal name.
    pub name: String,
    /// Parameter names and types (the values `emit` passes).
    pub params: Vec<(String, Type)>,
}

impl SignalInfo {
    /// The parameter types.
    #[must_use]
    pub fn param_types(&self) -> Vec<Type> {
        self.params.iter().map(|(_, t)| t.clone()).collect()
    }

    /// `(by: entity)`-style signature text.
    #[must_use]
    pub fn signature(&self) -> String {
        let params: Vec<String> = self
            .params
            .iter()
            .map(|(n, t)| format!("{n}: {t}"))
            .collect();
        format!("({})", params.join(", "))
    }
}

/// Can a function taking `params` be connected to a signal passing
/// `signal` values followed by `bound` constant arguments? It must take
/// exactly the signal's values and then the bound ones, or only the bound
/// ones (the signal's values are then dropped).
#[must_use]
pub fn connectable(signal: &[Type], bound: &[Type], params: &[Type]) -> bool {
    let full: Vec<&Type> = signal.iter().chain(bound).collect();
    let matches = |want: &[&Type]| {
        want.len() == params.len()
            && want
                .iter()
                .zip(params)
                .all(|(w, p)| *w == p || (**w == Type::Int && *p == Type::Float))
    };
    matches(&full) || matches(&bound.iter().collect::<Vec<_>>())
}

/// What other scripts see of a script (see the module docs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScriptInterface {
    /// The script's path.
    pub path: String,
    /// Public variables in declaration order.
    pub variables: Vec<PublicVar>,
    /// `pub fn`s in declaration order.
    pub functions: Vec<PublicFn>,
    /// Signals in declaration order.
    pub signals: Vec<SignalInfo>,
    /// Paths of the interfaces the script implements (`module.spk#Name`).
    pub implements: Vec<String>,
}

impl ScriptInterface {
    /// The public variable `name`.
    #[must_use]
    pub fn variable(&self, name: &str) -> Option<&PublicVar> {
        self.variables.iter().find(|v| v.name == name)
    }

    /// The `pub fn` `name`.
    #[must_use]
    pub fn function(&self, name: &str) -> Option<&PublicFn> {
        self.functions.iter().find(|f| f.name == name)
    }

    /// The signal `name`.
    #[must_use]
    pub fn signal(&self, name: &str) -> Option<&SignalInfo> {
        self.signals.iter().find(|s| s.name == name)
    }

    /// The script type of handles to this script.
    #[must_use]
    pub fn script_type(&self) -> Rc<ScriptType> {
        Rc::new(ScriptType::new(&self.path))
    }
}

/// The interfaces of the scripts a compilation imports, by path, plus
/// the files they were extracted from (dependencies of the compiled
/// module).
#[derive(Debug, Default)]
pub(crate) struct Interfaces {
    pub(crate) map: HashMap<Rc<str>, Rc<ScriptInterface>>,
    /// Scripts whose interface could not be extracted (errors reported at
    /// their imports); uses of their members are not reported again.
    pub(crate) failed: Vec<Rc<str>>,
    pub(crate) deps: Vec<Dependency>,
}

impl Interfaces {
    pub(crate) fn get(&self, path: &str) -> Option<&Rc<ScriptInterface>> {
        self.map.get(path)
    }

    pub(crate) fn has_failed(&self, path: &str) -> bool {
        self.failed.iter().any(|p| &**p == path)
    }
}

/// Errors of a script listed in the diagnostic at its import.
const MAX_LISTED_ERRORS: usize = 10;

/// Extracts the interface of every script `graph` imports (see the module
/// docs). A script whose declarations have errors gets an error at every
/// `import` of it, listing them.
pub(crate) fn extract_all<C>(
    graph: &mut Graph,
    registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver,
) -> Interfaces {
    let mut out = Interfaces::default();
    let scripts: Vec<(Rc<str>, crate::ast::Program, Vec<Diagnostic>, usize)> = graph
        .scripts
        .iter()
        .map(|s| {
            (
                Rc::clone(&s.path),
                s.program.clone(),
                s.diags.clone(),
                s.len,
            )
        })
        .collect();
    for (path, program, diags, len) in scripts {
        let (result, deps) = extract(&path, program, diags, len, registry, resolver);
        out.deps.extend(deps);
        match result {
            Ok(iface) => {
                out.map.insert(path, Rc::new(iface));
            }
            Err(errors) => {
                for unit in &mut graph.units {
                    let spans: Vec<crate::span::Span> = unit
                        .script_imports
                        .iter()
                        .filter(|i| i.path == path)
                        .map(|i| i.span)
                        .collect();
                    for span in spans {
                        unit.diags.push(script_errors(&path, &errors, span));
                    }
                }
                out.failed.push(path);
            }
        }
    }
    out.deps.sort_by(|a, b| a.path.cmp(&b.path));
    out.deps.dedup_by(|a, b| a.path == b.path);
    out
}

/// The diagnostic at an `import` of a script whose interface has errors.
fn script_errors(path: &str, errors: &[Diagnostic], span: crate::span::Span) -> Diagnostic {
    let mut d = Diagnostic::error(
        format!(
            "imported script `{path}` has {}",
            if errors.len() == 1 {
                "an error".to_string()
            } else {
                format!("{} errors", errors.len())
            }
        ),
        span,
    );
    for e in errors.iter().take(MAX_LISTED_ERRORS) {
        d = d.with_note(format!(
            "{path}:{}:{}: {}",
            e.span.line, e.span.col, e.message
        ));
    }
    if errors.len() > MAX_LISTED_ERRORS {
        d = d.with_note(format!("... and {} more", errors.len() - MAX_LISTED_ERRORS));
    }
    d
}

/// Extracts one script's interface from its parsed program. Returns the
/// interface or the errors of its declarations, and the files read.
fn extract<C>(
    path: &str,
    program: crate::ast::Program,
    diags: Vec<Diagnostic>,
    len: usize,
    registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver,
) -> (Result<ScriptInterface, Vec<Diagnostic>>, Vec<Dependency>) {
    let mut graph = modules::load_sized(path, len, program, diags, resolver);
    let mut deps = graph.dependencies();
    if graph.has_errors() {
        let errors = graph
            .into_root_diagnostics()
            .into_iter()
            .filter(Diagnostic::is_error)
            .collect();
        return (Err(errors), deps);
    }
    let (iface, unit_diags) = check::interface(&graph, registry);
    for (unit, d) in graph.units.iter_mut().zip(unit_diags) {
        unit.diags.extend(d);
    }
    if graph.has_errors() {
        let errors = graph
            .into_root_diagnostics()
            .into_iter()
            .filter(Diagnostic::is_error)
            .collect();
        return (Err(errors), deps);
    }
    deps.sort_by(|a, b| a.path.cmp(&b.path));
    (Ok(iface), deps)
}

/// Extracts the interface of the script `source` (at `path`): its public
/// variables, `pub fn`s and signals, from its declarations alone (function
/// bodies are not checked, so a script whose code has errors still has an
/// interface). Editors list connectable functions and signals with it.
///
/// # Errors
/// The errors of the script's declarations (or of the modules it
/// imports).
pub fn script_interface<C>(
    source: &str,
    path: &str,
    registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver,
) -> Result<ScriptInterface, Vec<Diagnostic>> {
    if source.len() > crate::MAX_SOURCE_LEN {
        return Err(vec![Diagnostic::error(
            "source file is too large",
            crate::span::Span::new(0, 0, 1, 1),
        )]);
    }
    let (program, diags) = crate::parser::parse(source);
    extract(path, program, diags, source.len(), registry, resolver).0
}
