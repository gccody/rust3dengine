//! Static type checking and name resolution: AST → typed IR.
//!
//! The checker reports every error it can find. Expressions that fail to
//! check become [`TExprKind::Error`] nodes and variables with unknown types
//! are "poisoned", which suppresses cascades of follow-up errors.
//!
//! A compilation may span several files (`import`): every file is a *unit*
//! with its own namespace of functions, constants, types and import aliases.
//! Units are checked in dependency order (imports first), all into one
//! [`TProgram`], so imported functions become ordinary functions of the
//! compiled module. Only the root unit has per-instance globals, hooks and
//! the message handler; imported units may only declare functions,
//! constants and types.
//!
//! The implementation is split by topic: this file holds the program,
//! statement and core expression logic, [`decl`] the declarations (imports,
//! types, constants, signatures), [`data`] structs, enums, maps, format
//! strings and messages, and [`pattern`] the `match` statement.

mod coroutine;
mod data;
mod decl;
mod generic;
mod iface;
mod lambda;
mod pattern;
pub(crate) mod prelude;
mod probe;
mod script;
mod symbols;

pub(crate) use probe::probe_members;
pub(crate) use symbols::index_symbols;

use crate::ast::{
    AssignOp, BinaryOp, Block, Expr, ExprKind, FnDecl, ForIter, GlobalDecl, Ident, Item, Stmt,
    StmtKind, TypeExpr, UnaryOp,
};
use crate::builtins::{self, Builtin, Sig};
use crate::diagnostic::Diagnostic;
use crate::host::{GenericEntry, HostEntry, HostRegistry, ScriptOp};
use crate::interface::{Interfaces, ScriptInterface};
use crate::modules::Graph;
use crate::span::Span;
use crate::suggest::did_you_mean;
use crate::symbols::SymbolKind;
use crate::tir::{
    BinOp, LocalId, TExpr, TExprKind, TFunction, TGlobal, TGlobalInit, TMessageHandler, TPlace,
    TProgram, TStmt, UnOp,
};
use crate::types::{EnumType, ScriptType, StructType, Type};
use crate::value::Value;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Type checks every unit of `graph` against a host registry, with the
/// interfaces of the scripts it imports. Returns the typed program and
/// the diagnostics of each unit (indexed like `graph.units`).
pub(crate) fn check<C>(
    graph: &Graph,
    registry: &HostRegistry<C>,
    interfaces: Interfaces,
) -> (TProgram, Vec<Vec<Diagnostic>>) {
    let mut checker = Checker::new(registry, graph, interfaces);
    let tprogram = checker.run(graph);
    (tprogram, checker.take_diags(graph.units.len()))
}

/// Extracts the interface of the root script of `graph` from its
/// declarations (function bodies and the initializers of non-public
/// variables are not checked; see [`crate::interface`]). Returns the
/// interface and the diagnostics of each unit.
pub(crate) fn interface<C>(
    graph: &Graph,
    registry: &HostRegistry<C>,
) -> (ScriptInterface, Vec<Vec<Diagnostic>>) {
    let mut checker = Checker::new(registry, graph, Interfaces::default());
    checker.interface_only = true;
    let tprogram = checker.run(graph);
    (tprogram.interface, checker.take_diags(graph.units.len()))
}

/// An entry of a module's import table: a registry function (instantiated
/// at a type for generic functions) or a script-handle operation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ImportKey {
    Host(u32, Option<Type>),
    Script(ScriptImportKey),
}

/// A script-handle operation (see [`crate::host::ScriptOp`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ScriptImportKey {
    pub(crate) script: Rc<str>,
    pub(crate) op: ScriptOp,
    pub(crate) params: Vec<Type>,
    pub(crate) ret: Type,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindingKind {
    Var,
    Let,
    Param,
    LoopVar,
    /// A lambda's copy of a variable of the enclosing function.
    Capture,
}

#[derive(Clone, Debug)]
struct Binding {
    id: LocalId,
    ty: Option<Type>,
    kind: BindingKind,
    depth: u32,
}

#[derive(Clone, Debug)]
struct GlobalSym {
    ty: Option<Type>,
    mutable: bool,
    span: Span,
    /// For an immutable (`let`) global whose initializer folded to a
    /// constant: that constant. Uses of the global are replaced by it, so
    /// `let` constants cost nothing in hot loops and fold further
    /// (`let W = 10` makes `W * W` a constant and `i + W` an immediate).
    constant: Option<Value>,
}

#[derive(Clone, Debug)]
struct FuncSig {
    /// Parameter types (for methods, `this` comes first).
    params: Vec<Option<Type>>,
    ret: Type,
    /// Qualified display name (`util.lerp`, `Point.length`).
    name: String,
}

/// A user-declared type visible in a unit.
#[derive(Clone, Debug)]
enum NamedType {
    Struct(Rc<StructType>),
    Enum(Rc<EnumType>),
}

impl NamedType {
    fn ty(&self) -> Type {
        match self {
            NamedType::Struct(s) => Type::Struct(Rc::clone(s)),
            NamedType::Enum(e) => Type::Enum(Rc::clone(e)),
        }
    }
}

/// A compile-time constant (`const`, or `let` in an imported module).
#[derive(Clone, Debug)]
struct ConstSym {
    value: Value,
    ty: Type,
}

/// A method of a struct or enum.
#[derive(Clone, Copy, Debug)]
struct MethodSym {
    func: u32,
    mutating: bool,
}

/// The namespace of one source file.
#[derive(Debug, Default)]
struct UnitScope {
    path: Rc<str>,
    /// Prefix of qualified names in traces (`util.`; empty for the root).
    prefix: String,
    /// Import alias → unit index.
    imports: HashMap<String, usize>,
    /// Script import alias → script type.
    scripts: HashMap<String, Rc<ScriptType>>,
    types: HashMap<String, NamedType>,
    funcs: HashMap<String, u32>,
    consts: HashMap<String, ConstSym>,
    /// Constants whose declaration failed (uses are not reported again).
    failed_consts: HashSet<String>,
    /// Generic functions by name (index into `Generics`).
    generic_fns: HashMap<String, usize>,
    /// Generic structs by name (index into `Generics`).
    generic_types: HashMap<String, usize>,
    /// The script functions of a module or the array methods taking a
    /// function (see `prelude.rs`), not a file.
    prelude: bool,
}

/// A function whose body is checked after all declarations of its unit.
struct PendingFn<'a> {
    unit: usize,
    decl: &'a FnDecl,
    /// The function's index, or `None` if its declaration had an error.
    idx: Option<u32>,
    /// Its signature (declared even when `idx` is `None`, so that the
    /// body is checked against the written parameter and return types).
    sig: u32,
    /// `Some((receiver type, mutating))` for methods.
    method: Option<(Type, bool)>,
}

struct LoopInfo {
    has_break: bool,
}

/// How a place is used (for error wording).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaceUse<'a> {
    Assign,
    /// Receiver of the named `mut fn` method.
    MutCall(&'a str),
}

struct Checker<'r, C> {
    reg: &'r HostRegistry<C>,
    /// Diagnostics of the unit being checked.
    diags: Vec<Diagnostic>,
    /// Diagnostics of every unit (the current unit's are in `diags`).
    unit_diags: Vec<Vec<Diagnostic>>,
    host_modules: HashSet<String>,

    units: Vec<UnitScope>,
    cur: usize,
    /// Units that had errors: missing members of these modules are not
    /// reported again (they are a consequence of the module's own errors).
    failed_units: Vec<bool>,

    globals: Vec<GlobalSym>,
    global_map: HashMap<String, u32>,
    /// Number of globals visible to the code being checked (global
    /// initializers only see earlier globals).
    visible_globals: u32,

    funcs: Vec<FuncSig>,
    /// The root script's message handlers (`on_message` may be declared
    /// once per message type), by signature index in declaration order.
    message_fns: Vec<u32>,

    imports: Vec<ImportKey>,
    /// Import index by registry entry and (for generic functions) the type
    /// the call was instantiated at, or by script operation.
    import_map: HashMap<ImportKey, u32>,

    /// Interfaces of the imported scripts.
    interfaces: Interfaces,
    /// Extracting an interface: function bodies are not checked.
    interface_only: bool,
    /// The root script's signals and their indices by name.
    signals: Vec<script::SignalSym>,
    signal_map: HashMap<String, u32>,
    /// The receiver being checked may be a signal (`h.opened` in
    /// `h.opened.connect(f)`), or a function reference (`h.turn_on`).
    allow_signal_ref: bool,
    allow_fn_ref: bool,
    /// Signal and function references handed from `check_field` to the
    /// method call that consumes them.
    pending_signals: Vec<Option<script::SignalRef>>,
    pending_fn_refs: Vec<Option<(Option<TExpr>, Rc<str>, String, Vec<Type>)>>,
    /// Signals awaited by `wait_signal` (see [`TProgram::wait_signals`]).
    wait_signals: Vec<(Rc<str>, Rc<str>)>,

    struct_types: Vec<Rc<StructType>>,
    struct_index: HashMap<usize, u32>,
    variant_ctors: Vec<(Rc<EnumType>, u32)>,
    ctor_index: HashMap<(usize, u32), u32>,
    /// Methods by type descriptor address.
    methods: HashMap<usize, HashMap<String, MethodSym>>,
    /// Types of the current unit that are declared but not built yet.
    pending_types: HashMap<String, decl::PendingType>,
    /// Types currently being built (recursion detection).
    building: Vec<String>,
    /// Names of the current unit's functions while its constants and types
    /// are declared (before the functions themselves are).
    fn_names_ahead: HashSet<String>,
    /// Same for the root's global variables.
    vars_ahead: HashSet<String>,
    /// Same for the current unit's constants.
    consts_ahead: HashSet<String>,
    /// The function being checked had an error that makes control-flow
    /// analysis meaningless (e.g. a broken `match`).
    fn_poisoned: bool,
    /// The lambda (function index) whose return type its first `return`
    /// with a value decides: a block lambda passed where the result type
    /// is still being inferred (`items.map(fn(x) { ... return y })`).
    infer_ret: Option<u32>,

    // Per-function state.
    bindings: HashMap<String, Vec<Binding>>,
    scopes: Vec<Vec<String>>,
    next_local: u32,
    /// Name and type of every local declared so far, indexed by
    /// [`LocalId`] (debug information for the debugger's locals view).
    local_info: Vec<(String, Option<Type>)>,
    loops: Vec<LoopInfo>,
    ret: Type,
    fn_name: String,
    /// Checking a `const` initializer or a field default.
    const_context: bool,
    /// Inside a method that is not `mut fn` (for the `this` hint).
    in_method: Option<bool>,
    /// Member probe for tooling ([`crate::probe`]); `None` when compiling.
    probe: Option<probe::Probe>,
    /// Symbol recorder for tooling ([`crate::symbols`]); `None` when
    /// compiling.
    symbols: Option<Box<symbols::Recorder>>,
    /// Declaration span and kind of every local of the function being
    /// checked, indexed by [`LocalId`].
    local_decls: Vec<(Span, BindingKind)>,
    /// Was the local read or written after its declaration?
    local_used: Vec<bool>,
    /// The `let`/`var` statement of each local when deleting it would
    /// change nothing but the variable (its initializer only computes a
    /// value): the "remove" fix of an unused variable.
    local_removal: Vec<Option<Span>>,
    /// "unused variable" warnings of the function being checked, reported
    /// when the file has no errors so far (an error can hide a use).
    unused: Vec<Diagnostic>,

    /// Function types used as values and their dispatchers (see
    /// [`lambda`]).
    fn_dispatch: Vec<lambda::FnDispatch>,
    /// Functions synthesized while checking (lambdas, their constructors,
    /// dispatchers) by function index, moved into the program by `run`.
    extra_fns: Vec<(u32, TFunction)>,
    /// Functions that must not wait found while checking expressions
    /// (functions used as values).
    extra_no_wait: Vec<coroutine::NoWaitFn>,
    /// Dispatchers the host calls by name (signals connected to function
    /// values).
    named_dispatchers: Vec<u32>,
    /// The interfaces the root script implements (interface paths).
    root_implements: Vec<Rc<str>>,
    /// Type parameters in scope while checking a generic instantiation
    /// (name → type argument).
    subst: HashMap<String, Type>,
    /// Generic functions and structs and their instantiations.
    generics: generic::Generics,
    /// Units of the script functions of modules, by module, once used
    /// (`None`: the module has none).
    preludes: HashMap<String, Option<usize>>,
}

/// Whether evaluating `t` as a statement does something besides computing
/// its value: a call, a coroutine operation, a message, `print`. `a and f()`
/// counts when its right operand does (Lua's `ok and run()` idiom).
fn has_effect(t: &TExpr) -> bool {
    match &t.kind {
        TExprKind::Call(..)
        | TExprKind::CallHost(..)
        | TExprKind::CallBuiltin(..)
        | TExprKind::CallMut { .. }
        | TExprKind::Send(..)
        | TExprKind::Broadcast(..)
        | TExprKind::Print(..)
        | TExprKind::Wait(..)
        | TExprKind::WaitUntil(..)
        | TExprKind::WaitSignal(..)
        | TExprKind::StartCo(..)
        | TExprKind::CoOp(..)
        | TExprKind::Error => true,
        TExprKind::And(_, b) | TExprKind::Or(_, b) => has_effect(b),
        _ => false,
    }
}

/// Does evaluating `t` only compute a value (no calls of script or host
/// functions, no messages, no output, no mutation)? Deleting a `let` whose
/// initializer is pure changes nothing but the variable. Conservative: an
/// expression kind not listed counts as having effects.
fn is_pure_expr(t: &TExpr) -> bool {
    let all = |xs: &[TExpr]| xs.iter().all(is_pure_expr);
    match &t.kind {
        TExprKind::Const(_)
        | TExprKind::Local(_)
        | TExprKind::Global(_)
        | TExprKind::SelfEntity => true,
        TExprKind::IntToFloat(x)
        | TExprKind::Unary(_, x)
        | TExprKind::Comp(x, _)
        | TExprKind::Field(x, _) => is_pure_expr(x),
        TExprKind::Binary(_, a, b)
        | TExprKind::And(a, b)
        | TExprKind::Or(a, b)
        | TExprKind::Index(a, b)
        | TExprKind::MapGet(a, b) => is_pure_expr(a) && is_pure_expr(b),
        TExprKind::Array(xs)
        | TExprKind::NewStruct(_, xs)
        | TExprKind::NewVariant(_, _, xs)
        | TExprKind::Format(xs) => all(xs),
        TExprKind::NewMap(kv) => kv.iter().all(|(k, v)| is_pure_expr(k) && is_pure_expr(v)),
        TExprKind::CallBuiltin(b, xs) => b.is_pure() && all(xs),
        _ => false,
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("{n} {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// `[]` or `{}`: literals whose type comes only from an annotation.
fn is_empty_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Array(items) => items.is_empty(),
        ExprKind::Map(entries) => entries.is_empty(),
        _ => false,
    }
}

/// Adds a "did you mean" note and the matching quick-fix replacement when a
/// suggestion exists. Every caller reports the misspelt name's own span, so
/// the suggestion replaces exactly that name.
fn with_suggestion(d: Diagnostic, suggestion: Option<String>) -> Diagnostic {
    match suggestion {
        Some(s) => d
            .with_note(format!("help: did you mean `{s}`?"))
            .with_replacement(s),
        None => d,
    }
}

/// Address of a type descriptor (key of per-type tables).
fn type_key(ty: &Type) -> Option<usize> {
    match ty {
        Type::Struct(s) => Some(Rc::as_ptr(s).addr()),
        Type::Enum(e) => Some(Rc::as_ptr(e).addr()),
        _ => None,
    }
}

impl<'r, C> Checker<'r, C> {
    fn new(reg: &'r HostRegistry<C>, graph: &Graph, interfaces: Interfaces) -> Self {
        let units = graph
            .units
            .iter()
            .enumerate()
            .map(|(i, u)| UnitScope {
                path: Rc::clone(&u.path),
                prefix: if i == 0 {
                    String::new()
                } else {
                    format!("{}.", decl::unit_display_name(&u.path))
                },
                ..UnitScope::default()
            })
            .collect();
        Self {
            reg,
            diags: Vec::new(),
            unit_diags: vec![Vec::new(); graph.units.len()],
            host_modules: reg.module_names().map(str::to_string).collect(),
            failed_units: vec![false; graph.units.len()],
            units,
            cur: 0,
            globals: Vec::new(),
            global_map: HashMap::new(),
            visible_globals: 0,
            funcs: Vec::new(),
            message_fns: Vec::new(),
            imports: Vec::new(),
            import_map: HashMap::new(),
            interfaces,
            interface_only: false,
            signals: Vec::new(),
            signal_map: HashMap::new(),
            allow_signal_ref: false,
            allow_fn_ref: false,
            pending_signals: Vec::new(),
            pending_fn_refs: Vec::new(),
            wait_signals: Vec::new(),
            struct_types: Vec::new(),
            struct_index: HashMap::new(),
            variant_ctors: Vec::new(),
            ctor_index: HashMap::new(),
            methods: HashMap::new(),
            pending_types: HashMap::new(),
            building: Vec::new(),
            fn_names_ahead: HashSet::new(),
            vars_ahead: HashSet::new(),
            consts_ahead: HashSet::new(),
            fn_poisoned: false,
            infer_ret: None,
            bindings: HashMap::new(),
            scopes: Vec::new(),
            next_local: 0,
            local_info: Vec::new(),
            loops: Vec::new(),
            ret: Type::Unit,
            fn_name: String::new(),
            const_context: false,
            in_method: None,
            probe: None,
            symbols: None,
            local_decls: Vec::new(),
            local_used: Vec::new(),
            local_removal: Vec::new(),
            unused: Vec::new(),
            fn_dispatch: Vec::new(),
            extra_fns: Vec::new(),
            extra_no_wait: Vec::new(),
            named_dispatchers: Vec::new(),
            root_implements: Vec::new(),
            subst: HashMap::new(),
            generics: generic::Generics::default(),
            preludes: HashMap::new(),
        }
    }

    /// The diagnostics of the first `files` units (the files of the
    /// graph). Errors left in the units of script functions (which their
    /// instantiations report at the user's call) go to the root.
    fn take_diags(&mut self, files: usize) -> Vec<Vec<Diagnostic>> {
        let mut diags = std::mem::take(&mut self.unit_diags);
        if let Some(slot) = diags.get_mut(self.cur) {
            slot.append(&mut self.diags);
        }
        let extra: Vec<Diagnostic> = diags
            .drain(files.min(diags.len())..)
            .flatten()
            .filter(Diagnostic::is_error)
            .map(|d| {
                Diagnostic::error(
                    format!("internal error in {}: {}", prelude::BUILTIN_PATH, d.message),
                    Span::default(),
                )
            })
            .collect();
        if let Some(root) = diags.first_mut() {
            root.extend(extra);
        }
        diags
    }

    fn error(&mut self, msg: impl Into<String>, span: Span) {
        self.push_diag(Diagnostic::error(msg, span));
    }

    /// Records a diagnostic, ignoring it once more than
    /// [`MAX_DIAGNOSTICS`](crate::MAX_DIAGNOSTICS) have been collected.
    fn push_diag(&mut self, d: Diagnostic) {
        if self.diags.len() <= crate::MAX_DIAGNOSTICS {
            self.diags.push(d);
        }
    }

    /// Makes `unit` the current unit (its namespace and diagnostic list).
    fn enter_unit(&mut self, unit: usize) {
        if let Some(f) = self.failed_units.get_mut(self.cur) {
            *f |= self.diags.iter().any(Diagnostic::is_error);
        }
        let mut current = std::mem::take(&mut self.diags);
        if let Some(slot) = self.unit_diags.get_mut(self.cur) {
            slot.append(&mut current);
        }
        self.cur = unit;
        self.diags = self
            .unit_diags
            .get_mut(unit)
            .map(std::mem::take)
            .unwrap_or_default();
    }

    fn unit(&self) -> &UnitScope {
        &self.units[self.cur]
    }

    fn is_root(&self) -> bool {
        self.cur == 0
    }

    /// Is `name` the message handler of the root script, which may be
    /// declared once per message type?
    fn is_message_overload(&self, name: &str) -> bool {
        self.is_root() && self.reg.message_hook() == Some(name)
    }

    fn is_module(&self, name: &str) -> bool {
        builtins::BUILTIN_MODULES.contains(&name)
            || self.host_modules.contains(name)
            || (!self.unit().imports.is_empty() && self.unit().imports.contains_key(name))
    }

    /// Reports an error if `name` may not be used as a variable name.
    fn check_var_name(&mut self, ident: &Ident) -> bool {
        if self.script_named(&ident.name).is_some() {
            self.error(
                format!(
                    "`{}` is an imported script and cannot be used as a variable name",
                    ident.name
                ),
                ident.span,
            );
            return false;
        }
        if self.is_module(&ident.name) {
            self.error(
                format!(
                    "`{}` is a module name and cannot be used as a variable name",
                    ident.name
                ),
                ident.span,
            );
            return false;
        }
        true
    }

    fn import(&mut self, entry: u32, instance: Option<Type>) -> u32 {
        self.import_key(ImportKey::Host(entry, instance))
    }

    fn import_key(&mut self, key: ImportKey) -> u32 {
        if let Some(&i) = self.import_map.get(&key) {
            return i;
        }
        let i = u32::try_from(self.imports.len()).unwrap_or(u32::MAX);
        self.imports.push(key.clone());
        self.import_map.insert(key, i);
        i
    }

    fn coerce(&mut self, e: TExpr, target: &Type) -> TExpr {
        if e.is_error() || e.ty == *target {
            return e;
        }
        if e.ty == Type::Int && *target == Type::Float {
            return int_to_float(e);
        }
        if let (Type::Script(from), Type::Script(to)) = (&e.ty, target)
            && self.implements(from, to)
        {
            // A handle of a script that implements the interface: the
            // same entity, seen through the interface.
            return TExpr {
                ty: target.clone(),
                ..e
            };
        }
        let (want, found) = Type::distinct_names(target, &e.ty);
        let mut d = Diagnostic::error(
            format!("mismatched types: expected `{want}`, found `{found}`"),
            e.span,
        );
        d = match (&e.ty, target) {
            (Type::Float, Type::Int) => {
                d.with_note("help: convert with `int(x)` (truncates toward zero)")
            }
            (_, Type::Str) if e.ty.is_exportable() => {
                d.with_note("help: convert with `str(x)` or use a format string `f\"{x}\"`")
            }
            (Type::Str, Type::Int | Type::Float) => {
                d.with_note(format!("help: parse the text with `{target}(s)`"))
            }
            _ => d,
        };
        self.push_diag(d);
        TExpr::error(e.span)
    }

    // ------------------------------------------------------------------
    // Program
    // ------------------------------------------------------------------

    fn run(&mut self, graph: &Graph) -> TProgram {
        let mut functions: Vec<Option<TFunction>> = Vec::new();
        let mut root_functions = Vec::new();
        let mut tglobals = Vec::new();
        let mut hooks = Vec::new();
        let mut message_handlers: Vec<TMessageHandler> = Vec::new();
        let mut handler_lines: Vec<u32> = Vec::new();
        let mut no_wait: Vec<coroutine::NoWaitFn> = Vec::new();

        for &u in &graph.order {
            self.enter_unit(u);
            let unit = &graph.units[u];
            self.declare_imports(&unit.imports);
            self.declare_script_imports(&unit.script_imports);
            self.declare_items(&unit.program);
            self.declare_interfaces(&unit.program);

            let root_globals: Vec<&GlobalDecl> = if self.is_root() {
                unit.program
                    .items
                    .iter()
                    .filter_map(|i| match i {
                        Item::Global(g) if !g.constant => Some(g),
                        _ => None,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            // Root globals are declared before functions so that functions
            // may not reuse their names.
            for g in &root_globals {
                self.declare_global(g);
            }
            let pending = self.declare_functions(&unit.program);
            let implemented = self.check_implements(&unit.program);
            if self.is_root() {
                self.root_implements = implemented;
            }
            if self.is_root() {
                self.declare_signals(&unit.program);
                root_functions = pending
                    .iter()
                    .filter(|p| p.method.is_none())
                    .filter_map(|p| p.idx)
                    .collect();
            }

            // Root global initializers, in declaration order. An interface
            // needs only the types of public variables declared without one.
            for (i, g) in root_globals.iter().enumerate() {
                if self.interface_only && (g.ty.is_some() || !(g.export || g.public)) {
                    continue;
                }
                self.visible_globals = u32::try_from(i).unwrap_or(u32::MAX);
                tglobals.push(self.check_global(i, g));
            }
            self.visible_globals = u32::try_from(self.globals.len()).unwrap_or(u32::MAX);
            for (i, g) in root_globals.iter().enumerate() {
                if (g.public || g.export)
                    && let Some(ty) = self.globals.get(i).and_then(|s| s.ty.clone())
                {
                    let what = if g.export {
                        "exported variables"
                    } else {
                        "`pub` variables"
                    };
                    self.deny_fn_type(&ty, what, g.name.span);
                    if g.export
                        && let Type::Script(st) = &ty
                        && st.is_interface()
                    {
                        self.push_diag(
                            Diagnostic::error(
                                format!("an interface (`{}`) cannot be the type of an exported variable", st.name),
                                g.name.span,
                            )
                            .with_note(format!("export an `entity` and get the handle in code: `target.script({})`", st.name)),
                        );
                    }
                }
            }
            if self.interface_only {
                continue;
            }

            for p in &pending {
                let tf = self.check_fn(p);
                if let Some(idx) = p.idx {
                    let why = if p.method.is_some() {
                        Some(coroutine::NoWait::Method)
                    } else if p.decl.test {
                        Some(coroutine::NoWait::Test)
                    } else if !self.is_root() {
                        None
                    } else if self.reg.hook_decl(&p.decl.name.name).is_some()
                        && !self.reg.hook_may_wait(&p.decl.name.name)
                    {
                        Some(coroutine::NoWait::Hook(p.decl.name.name.clone()))
                    } else if p.decl.public && tf.ret != Type::Unit {
                        Some(coroutine::NoWait::PubFnWithResult)
                    } else {
                        None
                    };
                    if let Some(why) = why {
                        no_wait.push(coroutine::NoWaitFn {
                            func: idx,
                            unit: u,
                            span: p.decl.name.span,
                            why,
                        });
                    }
                    if self.is_root() && p.method.is_none() {
                        if let Some(hook) = self.check_hook(p.decl, idx) {
                            hooks.push((hook, idx));
                        }
                        if let Some(h) = self.check_message_handler(p.decl, idx) {
                            if let Some(pos) = message_handlers.iter().position(|m| m.ty == h.ty) {
                                let line = handler_lines[pos];
                                self.push_diag(
                                    Diagnostic::error(
                                        format!(
                                            "duplicate message handler for `{}`",
                                            h.ty
                                        ),
                                        p.decl.name.span,
                                    )
                                    .with_note(format!(
                                        "the handler for `{}` is declared on line {line}; a script has at most one handler per message type",
                                        h.ty
                                    )),
                                );
                            } else {
                                message_handlers.push(h);
                                handler_lines.push(p.decl.name.span.line);
                            }
                        }
                        self.check_hook_typo(p.decl);
                    }
                    let slot = idx as usize;
                    if functions.len() <= slot {
                        functions.resize_with(slot + 1, || None);
                    }
                    functions[slot] = Some(tf);
                }
            }
            self.drain_instantiations(&mut functions, &mut no_wait);
            self.take_extra_fns(&mut functions, &mut no_wait);
        }
        self.enter_unit(0);
        if !self.interface_only {
            self.drain_instantiations(&mut functions, &mut no_wait);
            self.take_extra_fns(&mut functions, &mut no_wait);
            self.build_dispatchers();
            self.take_extra_fns(&mut functions, &mut no_wait);
            root_functions.extend(self.named_dispatchers.iter().copied());
        }
        if !self.interface_only {
            self.suspension_pass(&mut functions, &no_wait, &tglobals);
        }
        let mut consts: Vec<(String, Value)> = self
            .unit()
            .consts
            .iter()
            .map(|(name, c)| (name.clone(), c.value.clone()))
            .collect();
        consts.sort_by(|a, b| a.0.cmp(&b.0));
        let mut enums: Vec<Rc<EnumType>> = self
            .unit()
            .types
            .values()
            .filter_map(|t| match t {
                NamedType::Enum(e) => Some(Rc::clone(e)),
                NamedType::Struct(_) => None,
            })
            .collect();
        enums.sort_by(|a, b| a.name.cmp(&b.name));
        let root_path = &graph.units[0].path;
        let mut structs: Vec<Rc<StructType>> = self
            .unit()
            .types
            .values()
            .filter_map(|t| match t {
                NamedType::Struct(s) if *s.module == **root_path && !s.name.contains('<') => {
                    Some(Rc::clone(s))
                }
                _ => None,
            })
            .collect();
        structs.sort_by(|a, b| a.name.cmp(&b.name));

        let global_types: Vec<Option<Type>> = self.globals.iter().map(|g| g.ty.clone()).collect();
        let interface = self.root_interface(&graph.units[0].program, &global_types);
        let functions: Vec<TFunction> = functions.into_iter().flatten().collect();
        let named_literals = self.named_literals(&functions, &graph.units[0].path);

        let program = TProgram {
            interface,
            globals: tglobals,
            functions,
            root_functions,
            imports: std::mem::take(&mut self.imports),
            hooks,
            struct_types: std::mem::take(&mut self.struct_types),
            variant_ctors: std::mem::take(&mut self.variant_ctors),
            message_handlers,
            consts,
            enums,
            structs,
            wait_signals: std::mem::take(&mut self.wait_signals),
            named_literals,
        };
        // Generic bodies with opaque type parameters, for the errors that do
        // not depend on them and for symbols (after the program is built:
        // what this pass compiles is not part of it).
        if !self.interface_only {
            self.check_generic_templates();
        }
        program
    }

    /// Moves the functions synthesized while checking into `functions`.
    fn take_extra_fns(
        &mut self,
        functions: &mut Vec<Option<TFunction>>,
        no_wait: &mut Vec<coroutine::NoWaitFn>,
    ) {
        for (idx, tf) in std::mem::take(&mut self.extra_fns) {
            let slot = idx as usize;
            if functions.len() <= slot {
                functions.resize_with(slot + 1, || None);
            }
            functions[slot] = Some(tf);
        }
        no_wait.append(&mut self.extra_no_wait);
    }

    /// The string constants functions of the file `root` pass where a host
    /// function expects a name, in source order.
    fn named_literals(
        &self,
        functions: &[TFunction],
        root: &str,
    ) -> Vec<crate::host::NamedLiteral> {
        let mut out = Vec::new();
        for f in functions.iter().filter(|f| &*f.path == root) {
            coroutine::visit_stmts(&f.body, &mut |e| {
                let TExprKind::CallHost(import, args) = &e.kind else {
                    return;
                };
                let Some(ImportKey::Host(id, _)) = self.imports.get(*import as usize) else {
                    return;
                };
                for (param, kind) in self.reg.name_args(*id) {
                    if let Some(TExpr {
                        kind: TExprKind::Const(Value::Str(text)),
                        span,
                        ..
                    }) = args.get(*param)
                    {
                        out.push(crate::host::NamedLiteral {
                            kind: kind.clone(),
                            text: text.to_string(),
                            span: *span,
                            function: self.reg.entries[*id as usize].name.clone(),
                        });
                    }
                }
            });
        }
        out.sort_by_key(|l| l.span.start);
        out
    }

    fn declare_global(&mut self, g: &GlobalDecl) {
        let ty = match &g.ty {
            Some(t) => self.resolve_value_type(t),
            None => None,
        };
        let valid_name =
            self.check_var_name(&g.name) && self.check_unique_name(&g.name, "global variable");
        if let Some(&prev) = self.global_map.get(&g.name.name) {
            let prev_line = self.globals[prev as usize].span.line;
            self.push_diag(
                Diagnostic::error(
                    format!("duplicate global variable `{}`", g.name.name),
                    g.name.span,
                )
                .with_note(format!("first declared on line {prev_line}")),
            );
        } else if valid_name {
            let idx = u32::try_from(self.globals.len()).unwrap_or(u32::MAX);
            self.global_map.insert(g.name.name.clone(), idx);
        }
        self.sym_global_decl(g, ty.as_ref());
        self.globals.push(GlobalSym {
            ty,
            mutable: g.mutable,
            span: g.name.span,
            constant: None,
        });
    }

    /// Declares a function (or method) signature. Returns the signature's
    /// index and whether the name is valid (the body is checked either way,
    /// against the signature as written).
    fn declare_fn(&mut self, f: &FnDecl, method: Option<&(Type, bool)>) -> (u32, bool) {
        let name = &f.name.name;
        let mut ok = true;
        if method.is_none() && coroutine::COROUTINE_FUNCTIONS.contains(&name.as_str()) {
            // Allowed (scripts written before coroutines keep working), but
            // calls in this file reach this function instead.
            self.push_diag(
                Diagnostic::warning(
                    format!("the function `{name}` hides the coroutine builtin `{name}(...)` in this file"),
                    f.name.span,
                )
                .with_note(format!("calls to `{name}` here call this function; rename it to use the builtin (see \"Coroutines\" in docs/spark/spec.md)")),
            );
        }
        if f.test {
            if self.unit().funcs.contains_key(name) {
                self.error(
                    format!("two tests are named `{}`", crate::ast::test_name(name)),
                    f.name.span,
                );
                ok = false;
            }
        } else if method.is_none() {
            if builtins::BUILTIN_FUNCTIONS.contains(&name.as_str()) {
                self.error(
                    format!("`{name}` is a builtin function and cannot be redefined"),
                    f.name.span,
                );
                ok = false;
            } else if self.reg.lookup_global(name).is_some() {
                self.error(
                    format!("function `{name}` conflicts with a host function of the same name"),
                    f.name.span,
                );
                ok = false;
            } else if (self.unit().funcs.contains_key(name) && !self.is_message_overload(name))
                || self.unit().generic_fns.contains_key(name)
            {
                self.error(format!("duplicate function `{name}`"), f.name.span);
                ok = false;
            } else if self.is_root() && self.global_map.contains_key(name) {
                self.error(
                    format!("function `{name}` conflicts with a global variable of the same name"),
                    f.name.span,
                );
                ok = false;
            } else if !self.check_unique_name(&f.name, "function") {
                ok = false;
            }
        }
        let mut params = Vec::with_capacity(f.params.len() + 1);
        if let Some((recv, _)) = method {
            params.push(Some(recv.clone()));
        }
        let mut seen = HashSet::new();
        for p in &f.params {
            if !seen.insert(p.name.name.as_str()) {
                self.error(
                    format!("duplicate parameter `{}`", p.name.name),
                    p.name.span,
                );
            }
            if method.is_some() && p.name.name == "this" {
                self.error(
                    "`this` is the implicit receiver of methods and cannot be a parameter name",
                    p.name.span,
                );
            }
            params.push(self.resolve_value_type(&p.ty));
        }
        let ret = match &f.ret {
            Some(t) => self.resolve_type(t).unwrap_or(Type::Unit),
            None => Type::Unit,
        };
        if f.public && method.is_none() {
            for (p, ty) in f.params.iter().zip(params.iter()) {
                if let Some(ty) = ty {
                    self.deny_fn_type(ty, "the parameters of a `pub fn`", p.ty.span);
                }
            }
            if let Some(t) = &f.ret {
                self.deny_fn_type(&ret, "the result of a `pub fn`", t.span);
            }
        }
        let qualified = match method {
            Some((recv, _)) => format!("{}{recv}.{name}", self.unit().prefix),
            None => format!("{}{name}", self.unit().prefix),
        };
        let idx = u32::try_from(self.funcs.len()).unwrap_or(u32::MAX);
        if self.symbols.is_some() && !f.test {
            self.sym_fn_decl(f, idx, method.map(|(t, _)| t), &params, &ret);
        }
        self.funcs.push(FuncSig {
            params,
            ret,
            name: qualified,
        });
        if method.is_none() && ok {
            if self.is_root() && self.reg.message_hook() == Some(name.as_str()) {
                self.message_fns.push(idx);
            }
            let cur = self.cur;
            self.units[cur].funcs.entry(name.clone()).or_insert(idx);
        }
        (idx, ok)
    }

    fn check_hook(&mut self, f: &FnDecl, idx: u32) -> Option<u32> {
        let (hook_id, decl) = self.reg.hook_decl(&f.name.name)?;
        let sig = &self.funcs[idx as usize];
        let params_ok = sig.params.len() == decl.params.len()
            && sig
                .params
                .iter()
                .zip(&decl.params)
                .all(|(a, b)| a.as_ref().is_none_or(|a| a == b));
        if params_ok && sig.ret == Type::Unit {
            return Some(hook_id);
        }
        let fmt_params = |ps: &mut dyn Iterator<Item = String>| ps.collect::<Vec<_>>().join(", ");
        let expected = format!(
            "fn {}({})",
            decl.name,
            fmt_params(&mut decl.params.iter().map(ToString::to_string))
        );
        let mut found = format!(
            "fn {}({})",
            decl.name,
            fmt_params(&mut sig.params.iter().map(|p| {
                p.as_ref()
                    .map_or_else(|| "?".to_string(), ToString::to_string)
            }))
        );
        if sig.ret != Type::Unit {
            found.push_str(&format!(" -> {}", sig.ret));
        }
        self.push_diag(
            Diagnostic::error(
                format!(
                    "invalid signature for hook `{}`: expected `{expected}`, found `{found}`",
                    decl.name
                ),
                f.name.span,
            )
            .with_note("lifecycle hook signatures are defined by the engine"),
        );
        None
    }

    /// Checks the message handler's signature: `(msg: T)` or
    /// `(msg: T, from: entity)`, returning `unit`.
    fn check_message_handler(&mut self, f: &FnDecl, idx: u32) -> Option<TMessageHandler> {
        let hook = self.reg.message_hook()?;
        if f.name.name != hook {
            return None;
        }
        let sig = self.funcs[idx as usize].clone();
        let shape_ok = matches!(sig.params.len(), 1 | 2)
            && sig
                .params
                .get(1)
                .is_none_or(|p| p.as_ref().is_none_or(|t| *t == Type::Entity))
            && sig.ret == Type::Unit;
        if !shape_ok {
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "invalid signature for message handler `{hook}`: expected `fn {hook}(msg: T)` or `fn {hook}(msg: T, from: entity)`"
                    ),
                    f.name.span,
                )
                .with_note("`T` is the message type, usually an enum shared through an imported module"),
            );
            return None;
        }
        let ty = sig.params[0].clone()?;
        if !self.deny_fn_type(&ty, "messages", f.name.span) {
            return None;
        }
        Some(TMessageHandler {
            func: idx,
            ty,
            with_sender: sig.params.len() == 2,
        })
    }

    /// Warns about functions whose name is a near miss of a hook
    /// (`on_udpate`), which would otherwise silently never run.
    fn check_hook_typo(&mut self, f: &FnDecl) {
        let name = f.name.name.as_str();
        if !name.starts_with("on_") || self.reg.hook_decl(name).is_some() {
            return;
        }
        if self.reg.message_hook() == Some(name) || self.reg.callback_functions().any(|c| c == name)
        {
            return;
        }
        let mut hooks: Vec<&str> = self.reg.hook_names().collect();
        hooks.extend(self.reg.message_hook());
        hooks.extend(self.reg.callback_functions());
        if let Some(s) = did_you_mean(name, hooks) {
            self.push_diag(
                Diagnostic::warning(
                    format!("`{name}` is not a lifecycle hook, so the engine never calls it; did you mean `{s}`?"),
                    f.name.span,
                )
                .with_replacement(s),
            );
        }
    }

    fn check_global(&mut self, index: usize, g: &GlobalDecl) -> TGlobal {
        self.reset_fn_state(Type::Unit, "<global initializer>");
        let annotated = self.globals[index].ty.clone();
        let name = g.name.name.clone();
        let mut init_expr = None;
        let mut ty = annotated.clone();
        match &g.init {
            // A failed annotation was reported; `[]`/`{}` cannot be inferred
            // without it, so say nothing more.
            Some(e) if annotated.is_none() && g.ty.is_some() && is_empty_literal(e) => {}
            Some(e) => {
                let t = self.check_expr(e, annotated.as_ref());
                let t = match &annotated {
                    Some(a) => self.coerce(t, a),
                    None => t,
                };
                if !t.is_error() {
                    if annotated.is_none() {
                        if t.ty == Type::Unit {
                            self.error(
                                format!("cannot initialize `{name}` with a value of type `unit`"),
                                e.span,
                            );
                        } else {
                            ty = Some(t.ty.clone());
                        }
                    }
                    init_expr = Some(t);
                }
            }
            None => {
                if !g.mutable {
                    self.error(
                        format!("`let` binding `{name}` must be initialized"),
                        g.name.span,
                    );
                } else if annotated.is_none() && g.ty.is_none() {
                    // (A failed annotation was already reported.)
                    self.error(
                        format!(
                            "cannot infer the type of `{name}`; add a type annotation or an initializer"
                        ),
                        g.name.span,
                    );
                }
            }
        }
        self.globals[index].ty.clone_from(&ty);
        self.sym_global_decl(g, ty.as_ref());

        let mut init = TGlobalInit::Default;
        if let Some(e) = init_expr {
            match const_eval(&e) {
                Some(v) => {
                    if !g.mutable && !matches!(v, Value::Array(_)) {
                        self.globals[index].constant = Some(v.clone());
                    }
                    init = TGlobalInit::Const(v);
                }
                None => {
                    if g.export {
                        self.push_diag(
                            Diagnostic::error(
                                format!(
                                    "the initializer of exported variable `{name}` must be a constant expression"
                                ),
                                e.span,
                            )
                            .with_note(
                                "exported defaults are shown in the editor before the script runs",
                            ),
                        );
                    }
                    init = TGlobalInit::Expr(e);
                }
            }
        }
        if g.export
            && let Some(t) = &ty
        {
            self.check_exportable(t, g.name.span);
        }
        let asset = if g.export {
            g.ty.as_ref().and_then(|t| self.asset_type_of(t))
        } else {
            None
        };
        if let (Some(kind), TGlobalInit::Const(Value::Str(path)), Some(e)) =
            (&asset, &init, &g.init)
        {
            self.check_asset_default(kind, path, e.span);
        }
        TGlobal {
            name,
            ty: ty.unwrap_or(Type::Unit),
            mutable: g.mutable,
            exported: g.export,
            asset,
            init,
        }
    }

    /// A constant default of an asset-typed export should name a file of
    /// that kind (`export var enemy: prefab = "x.png"` is a slip).
    fn check_asset_default(&mut self, kind: &str, path: &str, span: Span) {
        let Some(exts) = self.reg.asset_type_extensions(kind) else {
            return;
        };
        let lower = path.to_ascii_lowercase();
        if path.is_empty() || exts.is_empty() || exts.iter().any(|e| lower.ends_with(e.as_str())) {
            return;
        }
        self.push_diag(
            Diagnostic::warning(format!("`{path}` is not a {kind} file"), span).with_note(format!(
                "`{kind}` values name files ending in {}",
                exts.iter()
                    .map(|e| format!("`{e}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        );
    }

    /// Exported variables must be of an exportable type, or a struct whose
    /// fields are (recursively) exportable — those are exported field by
    /// field (`stats.hp`).
    fn check_exportable(&mut self, t: &Type, span: Span) {
        fn first_bad(t: &Type, path: &str) -> Option<(String, Type)> {
            match t {
                Type::Struct(s) => s
                    .fields
                    .iter()
                    .find_map(|f| first_bad(&f.ty, &format!("{path}.{}", f.name))),
                _ if t.is_exportable() => None,
                _ => Some((path.to_string(), t.clone())),
            }
        }
        if let Some((path, bad)) = first_bad(t, "") {
            let msg = if path.is_empty() {
                format!("values of type `{t}` cannot be exported")
            } else {
                format!(
                    "values of type `{t}` cannot be exported: field `{}` has type `{bad}`",
                    path.trim_start_matches('.')
                )
            };
            let note = if matches!(bad, Type::Enum(_)) {
                "an exported enum's variants must carry no values (`enum Mode { Idle, Patrol }`): the editor offers them in a dropdown"
            } else {
                "exported variables must be bool, int, float, str, vec2, vec3, quat, entity, a script type, an enum without payloads, or structs of these"
            };
            self.push_diag(Diagnostic::error(msg, span).with_note(note));
        }
    }

    fn reset_fn_state(&mut self, ret: Type, name: &str) {
        self.bindings.clear();
        self.scopes.clear();
        self.scopes.push(Vec::new());
        self.next_local = 0;
        self.local_info.clear();
        self.local_decls.clear();
        self.local_used.clear();
        self.local_removal.clear();
        self.unused.clear();
        self.loops.clear();
        self.ret = ret;
        self.fn_name = name.to_string();
        self.in_method = None;
        self.fn_poisoned = false;
    }

    fn check_fn(&mut self, p: &PendingFn<'_>) -> TFunction {
        let f = p.decl;
        let (params, ret) = match self.funcs.get(p.sig as usize) {
            Some(sig) => (sig.params.clone(), sig.ret.clone()),
            None => {
                let mut params = vec![None; f.params.len()];
                if let Some((recv, _)) = &p.method {
                    params.insert(0, Some(recv.clone()));
                }
                (params, Type::Unit)
            }
        };
        let name = p
            .idx
            .and_then(|i| self.funcs.get(i as usize))
            .map_or_else(|| f.name.name.clone(), |s| s.name.clone());
        self.reset_fn_state(ret.clone(), &f.name.name);
        let mut param_iter = params.iter();
        if let Some((_, mutating)) = &p.method {
            let this = Ident {
                name: "this".to_string(),
                span: f.name.span,
            };
            let kind = if *mutating {
                BindingKind::Var
            } else {
                BindingKind::Param
            };
            let ty = param_iter.next().cloned().flatten();
            self.declare(&this, ty, kind);
            self.in_method = Some(*mutating);
        }
        for (prm, ty) in f.params.iter().zip(param_iter) {
            self.check_var_name(&prm.name);
            self.declare(&prm.name, ty.clone(), BindingKind::Param);
        }
        let (body, diverges) = self.check_stmts(&f.body.stmts);
        while !self.scopes.is_empty() {
            self.pop_scope();
        }
        // While the file has errors, a use may be hidden by one (or the
        // code is half-typed): unused variables are reported once it
        // compiles.
        let unused = std::mem::take(&mut self.unused);
        if !self.diags.iter().any(Diagnostic::is_error) {
            for d in unused {
                self.push_diag(d);
            }
        }
        if p.idx.is_some() && ret != Type::Unit && !diverges && !self.fn_poisoned {
            self.error(
                format!(
                    "function `{}` must return a value of type `{ret}` on all paths",
                    f.name.name
                ),
                f.name.span,
            );
        }
        TFunction {
            name,
            path: Rc::clone(&self.units[p.unit].path),
            params: params
                .into_iter()
                .map(|p| p.unwrap_or(Type::Unit))
                .collect(),
            ret,
            body,
            span: f.span,
            keep_receiver: p.method.as_ref().is_some_and(|(_, m)| *m),
            locals: std::mem::take(&mut self.local_info),
            suspends: false,
        }
    }

    // ------------------------------------------------------------------
    // Scopes
    // ------------------------------------------------------------------

    fn depth(&self) -> u32 {
        u32::try_from(self.scopes.len()).unwrap_or(u32::MAX)
    }

    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn pop_scope(&mut self) {
        if let Some(names) = self.scopes.pop() {
            for name in names {
                let popped = self.bindings.get_mut(&name).and_then(Vec::pop);
                if let Some(b) = popped {
                    self.note_unused(&name, &b);
                }
            }
        }
    }

    /// Queues an "unused variable" warning for a local that goes out of
    /// scope without being used. Parameters (their names are part of the
    /// signature), `this` and names starting with `_` are exempt.
    fn note_unused(&mut self, name: &str, b: &Binding) {
        let id = b.id as usize;
        if b.kind == BindingKind::Param
            || name == "this"
            || name.starts_with('_')
            || self.local_used.get(id).copied().unwrap_or(true)
        {
            return;
        }
        let Some(&(span, _)) = self.local_decls.get(id) else {
            return;
        };
        let mut d = Diagnostic::warning(format!("unused variable `{name}`"), span)
            .with_note(format!(
                "help: if this is intentional, prefix it with an underscore: `_{name}`"
            ))
            .with_replacement(format!("_{name}"))
            .unnecessary();
        if let Some(r) = self.local_removal.get(id).copied().flatten() {
            d = d.with_removal(r);
        }
        self.unused.push(d);
    }

    /// Marks a local as used.
    fn use_local(&mut self, name: &str, id: LocalId, span: Span) {
        if let Some(u) = self.local_used.get_mut(id as usize) {
            *u = true;
        }
        self.sym_local_use(name, id, span);
    }

    fn declare(&mut self, name: &Ident, ty: Option<Type>, kind: BindingKind) -> LocalId {
        let depth = self.depth();
        let id = self.next_local;
        self.next_local += 1;
        let redeclared = self
            .lookup_local(&name.name)
            .is_some_and(|b| b.depth == depth);
        if redeclared {
            self.push_diag(Diagnostic::error(
                format!("`{}` is already declared in this scope", name.name),
                name.span,
            ));
        }
        self.warn_shadowed_global(name, kind);
        self.local_info.push((name.name.clone(), ty.clone()));
        self.local_decls.push((name.span, kind));
        self.local_used.push(false);
        self.local_removal.push(None);
        self.sym_local_decl(name, ty.as_ref(), kind);
        let stack = self.bindings.entry(name.name.clone()).or_default();
        stack.push(Binding {
            id,
            ty,
            kind,
            depth,
        });
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(name.name.clone());
        }
        id
    }

    /// Warns when a `var`/`let` (or loop variable) hides a script-level
    /// variable of the same name: `var dead = true` in a function where
    /// the script has `var dead` creates a second variable, and the
    /// assignment never reaches the script's (Godot's
    /// `SHADOWED_VARIABLE`). Parameters are exempt (`fn set_speed(speed)`
    /// is the usual way to name a setter's argument), as are names
    /// starting with `_` and names an outer local already hides.
    fn warn_shadowed_global(&mut self, name: &Ident, kind: BindingKind) {
        if kind == BindingKind::Param
            || name.name.starts_with('_')
            || self.lookup_local(&name.name).is_some()
        {
            return;
        }
        let Some((_, g)) = self.lookup_global(&name.name) else {
            return;
        };
        let (line, mutable) = (g.span.line, g.mutable);
        let n = &name.name;
        let what = if mutable { "var" } else { "let" };
        let help = if mutable {
            format!(
                "help: this declares a new local, so changes to it never reach the script's `{n}`; \
                 to assign the script variable, drop `{}`; otherwise rename the local (or start it with `_`)",
                if kind == BindingKind::LoopVar {
                    "the loop"
                } else {
                    "var"
                },
            )
        } else {
            "help: rename the local (or start it with `_`) to keep the two apart".to_string()
        };
        self.push_diag(
            Diagnostic::warning(
                format!("local variable `{n}` shadows the script's `{what} {n}` (line {line})"),
                name.span,
            )
            .with_note(help),
        );
    }

    fn lookup_local(&self, name: &str) -> Option<&Binding> {
        self.bindings.get(name)?.last()
    }

    fn lookup_global(&self, name: &str) -> Option<(u32, &GlobalSym)> {
        if !self.is_root() {
            return None;
        }
        let &idx = self.global_map.get(name)?;
        self.globals.get(idx as usize).map(|g| (idx, g))
    }

    /// Names of the variables visible at this point (for suggestions).
    fn visible_value_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .bindings
            .iter()
            .filter(|(_, stack)| !stack.is_empty())
            .map(|(n, _)| n.as_str())
            .collect();
        if self.is_root() {
            names.extend(
                self.global_map
                    .iter()
                    .filter(|&(_, &i)| i < self.visible_globals)
                    .map(|(n, _)| n.as_str()),
            );
        }
        names.extend(self.unit().consts.keys().map(String::as_str));
        names
    }

    // ------------------------------------------------------------------
    // Statements
    // ------------------------------------------------------------------

    fn check_block(&mut self, block: &Block) -> (Vec<TStmt>, bool) {
        self.push_scope();
        let r = self.check_stmts(&block.stmts);
        self.pop_scope();
        r
    }

    fn check_stmts(&mut self, stmts: &[Stmt]) -> (Vec<TStmt>, bool) {
        let mut out = Vec::with_capacity(stmts.len());
        let mut diverges = false;
        let mut warned = false;
        for s in stmts {
            if diverges && !warned {
                warned = true;
                self.diags
                    .push(Diagnostic::warning("unreachable code", s.span));
            }
            let (t, d) = self.check_stmt(s);
            diverges |= d;
            out.push(t);
        }
        (out, diverges)
    }

    fn check_cond(&mut self, e: &Expr) -> TExpr {
        let t = self.check_expr(e, Some(&Type::Bool));
        if !t.is_error() && t.ty != Type::Bool {
            let mut d = Diagnostic::error(
                format!("mismatched types: expected `bool`, found `{}`", t.ty),
                t.span,
            )
            .with_note("conditions must have type `bool`");
            d = match &t.ty {
                Type::Int | Type::Float => d.with_note("help: compare explicitly, e.g. `x != 0`"),
                Type::Entity => d.with_note("help: test an entity with `e.valid()`"),
                Type::Script(_) => {
                    d.with_note("help: test whether the entity has the script with `h.valid()`")
                }
                Type::Str => d.with_note("help: test a string with `s.len() > 0`"),
                _ => d,
            };
            self.push_diag(d);
            return TExpr::error(t.span);
        }
        t
    }

    #[allow(clippy::too_many_lines)]
    fn check_stmt(&mut self, s: &Stmt) -> (TStmt, bool) {
        match &s.kind {
            StmtKind::Let {
                mutable,
                name,
                ty,
                init,
            } => {
                let annotated = ty.as_ref().and_then(|t| self.resolve_value_type(t));
                let annotation_failed = ty.is_some() && annotated.is_none();
                let mut var_ty = annotated.clone();
                let init_expr = match init {
                    Some(e) if annotation_failed && is_empty_literal(e) => TExpr::error(e.span),
                    Some(e) => {
                        let t = self.check_expr(e, annotated.as_ref());
                        let t = match &annotated {
                            Some(a) => self.coerce(t, a),
                            None => t,
                        };
                        if annotated.is_none() && !t.is_error() {
                            if t.ty == Type::Unit {
                                self.error(
                                    format!(
                                        "cannot initialize `{}` with a value of type `unit`",
                                        name.name
                                    ),
                                    e.span,
                                );
                            } else {
                                var_ty = Some(t.ty.clone());
                            }
                        }
                        t
                    }
                    None => {
                        if !*mutable {
                            self.error(
                                format!("`let` binding `{}` must be initialized", name.name),
                                name.span,
                            );
                        } else if annotated.is_none() && !annotation_failed {
                            self.error(
                                format!(
                                    "cannot infer the type of `{}`; add a type annotation or an initializer",
                                    name.name
                                ),
                                name.span,
                            );
                        }
                        match &annotated {
                            Some(t) => self.default_expr(t, name.span),
                            None => TExpr::error(name.span),
                        }
                    }
                };
                self.check_var_name(name);
                let kind = if *mutable {
                    BindingKind::Var
                } else {
                    BindingKind::Let
                };
                let local = self.declare(name, var_ty, kind);
                if !init_expr.is_error()
                    && is_pure_expr(&init_expr)
                    && let Some(r) = self.local_removal.get_mut(local as usize)
                {
                    *r = Some(s.span);
                }
                (
                    TStmt::Let {
                        local,
                        init: init_expr,
                    },
                    false,
                )
            }
            StmtKind::Assign { target, op, value } => {
                (self.check_assign(target, *op, value, s.span), false)
            }
            StmtKind::Expr(e) => {
                let t = self.check_expr(e, None);
                // A pure builtin (`v.normalized()`, `s.trim()`, `math.abs(x)`)
                // only computes its result: dropping it is a mistake.
                let pure_call = match &t.kind {
                    TExprKind::CallBuiltin(b, _) if b.is_pure() && t.ty != Type::Unit => {
                        Some(b.name())
                    }
                    _ => None,
                };
                // Like C# and GDScript, any call is a valid statement even
                // when it returns something (a coroutine handle from
                // `start`, a `bool` from a "try" style API, a popped
                // element): only expressions that compute a value and do
                // nothing else are flagged.
                let has_effect = pure_call.is_none() && (t.ty == Type::Unit || has_effect(&t));
                if let Some(name) = pure_call {
                    self.push_diag(
                        Diagnostic::warning(
                            format!("unused result of `{name}()`: the call changes nothing"),
                            t.span,
                        )
                        .with_note(format!(
                            "help: use the result, e.g. `x = x.{name}()` or `let y = ...`"
                        )),
                    );
                } else if !has_effect {
                    let mut d = Diagnostic::warning("unused expression result", t.span);
                    if matches!(e.kind, ExprKind::Binary(BinaryOp::Eq, ..)) {
                        d = d.with_note("did you mean to assign with `=`?");
                    }
                    self.push_diag(d);
                }
                (TStmt::Expr(t), false)
            }
            StmtKind::If {
                branches,
                else_block,
            } => {
                let mut tbranches = Vec::with_capacity(branches.len());
                let mut all_diverge = true;
                for (cond, block) in branches {
                    let c = self.check_cond(cond);
                    let (body, d) = self.check_block(block);
                    all_diverge &= d;
                    tbranches.push((c, body));
                }
                let telse = match else_block {
                    Some(b) => {
                        let (body, d) = self.check_block(b);
                        all_diverge &= d;
                        Some(body)
                    }
                    None => {
                        all_diverge = false;
                        None
                    }
                };
                (
                    TStmt::If {
                        branches: tbranches,
                        else_block: telse,
                    },
                    all_diverge,
                )
            }
            StmtKind::While { cond, body } => {
                let c = self.check_cond(cond);
                let infinite = matches!(c.kind, TExprKind::Const(Value::Bool(true)));
                self.loops.push(LoopInfo { has_break: false });
                let (tbody, _) = self.check_block(body);
                let has_break = self.loops.pop().is_some_and(|l| l.has_break);
                (
                    TStmt::While {
                        cond: c,
                        body: tbody,
                    },
                    infinite && !has_break,
                )
            }
            StmtKind::For {
                var,
                second,
                iter,
                body,
            } => (
                self.check_for(var, second.as_deref(), iter, body, s.span),
                false,
            ),
            StmtKind::Match { value, arms } => self.check_match(value, arms, s.span),
            StmtKind::Return(value) => (self.check_return(value.as_ref(), s.span), true),
            StmtKind::Break => {
                match self.loops.last_mut() {
                    Some(l) => l.has_break = true,
                    None => self.error("`break` outside of a loop", s.span),
                }
                (TStmt::Break(s.span), true)
            }
            StmtKind::Continue => {
                if self.loops.is_empty() {
                    self.error("`continue` outside of a loop", s.span);
                }
                (TStmt::Continue(s.span), true)
            }
            StmtKind::Block(b) => {
                let (body, d) = self.check_block(b);
                (TStmt::Block(body), d)
            }
        }
    }

    fn int_bound(&mut self, e: &Expr, what: &str) -> TExpr {
        let t = self.check_expr(e, Some(&Type::Int));
        if !t.is_error() && t.ty != Type::Int {
            self.push_diag(
                Diagnostic::error(
                    format!("mismatched types: expected `int`, found `{}`", t.ty),
                    t.span,
                )
                .with_note(format!("{what} must have type `int`")),
            );
            return TExpr::error(t.span);
        }
        t
    }

    fn check_for(
        &mut self,
        var: &Ident,
        second: Option<&Ident>,
        iter: &ForIter,
        body: &Block,
        span: Span,
    ) -> TStmt {
        match iter {
            ForIter::Range(start, end) => self.check_range_for(var, second, start, end, None, body),
            ForIter::SteppedRange { start, end, step } => {
                self.check_range_for(var, second, start, end, Some(step), body)
            }
            ForIter::Each(e) => self.check_each_for(var, second, e, body, span),
        }
    }

    fn check_range_for(
        &mut self,
        var: &Ident,
        second: Option<&Ident>,
        start: &Expr,
        end: &Expr,
        step: Option<&Expr>,
        body: &Block,
    ) -> TStmt {
        let start = self.int_bound(start, "range bounds");
        let end = self.int_bound(end, "range bounds");
        let step = step.map(|s| self.int_bound(s, "the step"));
        if let Some(TExpr {
            kind: TExprKind::Const(Value::Int(0)),
            span,
            ..
        }) = &step
        {
            self.error("the step of a `for` loop must not be zero", *span);
        }
        if let Some(second) = second {
            self.error(
                "a range loop has one variable (`for i in a..b`)",
                second.span,
            );
        }
        // `step 1` is the plain loop.
        let step = step.filter(|s| !matches!(s.kind, TExprKind::Const(Value::Int(1))));
        self.push_scope();
        self.check_var_name(var);
        let local = self.declare(var, Some(Type::Int), BindingKind::LoopVar);
        self.loops.push(LoopInfo { has_break: false });
        let (tbody, _) = self.check_block(body);
        self.loops.pop();
        self.pop_scope();
        TStmt::ForRange {
            var: local,
            start,
            end,
            step: step.map(Box::new),
            body: tbody,
        }
    }

    fn check_each_for(
        &mut self,
        var: &Ident,
        second: Option<&Ident>,
        e: &Expr,
        body: &Block,
        span: Span,
    ) -> TStmt {
        let coll = self.check_expr(e, None);
        let (first_ty, second_ty, is_map) = match &coll.ty {
            _ if coll.is_error() => (None, None, false),
            Type::Array(elem) => {
                if second.is_some() {
                    (Some(Type::Int), Some((**elem).clone()), false)
                } else {
                    (Some((**elem).clone()), None, false)
                }
            }
            Type::Map(kv) => (Some(kv.0.clone()), Some(kv.1.clone()), true),
            other => {
                self.push_diag(
                    Diagnostic::error(
                        format!("cannot iterate over a value of type `{other}`"),
                        coll.span,
                    )
                    .with_note("use `for i in 0..n` to iterate over a range of integers"),
                );
                (None, None, false)
            }
        };
        self.push_scope();
        self.check_var_name(var);
        let first = self.declare(var, first_ty, BindingKind::LoopVar);
        let second_local = second.map(|s| {
            self.check_var_name(s);
            self.declare(s, second_ty.clone(), BindingKind::LoopVar)
        });
        self.loops.push(LoopInfo { has_break: false });
        let (tbody, _) = self.check_block(body);
        self.loops.pop();
        self.pop_scope();
        if is_map {
            TStmt::ForMap {
                key: first,
                value: second_local,
                map: coll,
                body: tbody,
                span,
            }
        } else {
            match second_local {
                Some(elem) => TStmt::ForEach {
                    var: elem,
                    index: Some(first),
                    array: coll,
                    body: tbody,
                    span,
                },
                None => TStmt::ForEach {
                    var: first,
                    index: None,
                    array: coll,
                    body: tbody,
                    span,
                },
            }
        }
    }

    fn check_return(&mut self, value: Option<&Expr>, span: Span) -> TStmt {
        if let Some(func) = self.infer_ret.take()
            && let Some(e) = value
        {
            let t = self.check_expr(e, None);
            if !t.is_error() && t.ty != Type::Unit {
                self.ret = t.ty.clone();
                if let Some(sig) = self.funcs.get_mut(func as usize) {
                    sig.ret = t.ty.clone();
                }
                return TStmt::Return(Some(t), span);
            }
            if t.is_error() {
                self.fn_poisoned = true;
                return TStmt::Return(None, span);
            }
            return TStmt::Block(vec![TStmt::Expr(t), TStmt::Return(None, span)]);
        }
        let ret = self.ret.clone();
        match value {
            Some(e) => {
                let t = self.check_expr(e, Some(&ret));
                if ret == Type::Unit && t.ty == Type::Unit && !t.is_error() {
                    // `return g()` where `g` returns unit: evaluate the call
                    // for its effects, then return.
                    return TStmt::Block(vec![TStmt::Expr(t), TStmt::Return(None, span)]);
                }
                if ret == Type::Unit {
                    if !t.is_error() {
                        self.push_diag(
                            Diagnostic::error(
                                format!("mismatched types: expected `unit`, found `{}`", t.ty),
                                t.span,
                            )
                            .with_note(format!(
                                "function `{}` has no return type; add `-> {}` to its signature",
                                self.fn_name, t.ty
                            )),
                        );
                    }
                    return TStmt::Return(None, span);
                }
                let t = self.coerce(t, &ret);
                TStmt::Return(Some(t), span)
            }
            None => {
                if ret != Type::Unit {
                    self.error(
                        format!(
                            "missing return value: function `{}` returns `{ret}`",
                            self.fn_name
                        ),
                        span,
                    );
                }
                TStmt::Return(None, span)
            }
        }
    }

    fn check_assign(&mut self, target: &Expr, op: AssignOp, value: &Expr, span: Span) -> TStmt {
        let place = self.check_place(target, PlaceUse::Assign);
        let Some((place, pty)) = place else {
            // Still check the right-hand side for errors.
            let _ = self.check_expr(value, None);
            return TStmt::Expr(TExpr::error(span));
        };
        match op.binary() {
            None => {
                let v = self.check_expr(value, Some(&pty));
                let v = self.coerce(v, &pty);
                TStmt::Assign {
                    place,
                    value: v,
                    span,
                }
            }
            Some(bop) => {
                let rhs = self.check_expr(value, None);
                if rhs.is_error() {
                    return TStmt::Expr(TExpr::error(span));
                }
                let Some((spec, result, lt, rt)) = binop_types(bop, &pty, &rhs.ty) else {
                    let d = Diagnostic::error(
                        format!(
                            "operator `{}` cannot be applied to types `{pty}` and `{}`",
                            op.symbol(),
                            rhs.ty
                        ),
                        span,
                    );
                    let d = binop_hint(d, bop, &pty, &rhs.ty);
                    self.push_diag(d);
                    return TStmt::Expr(TExpr::error(span));
                };
                if result != pty || lt != pty {
                    self.push_diag(
                        Diagnostic::error(
                            format!("mismatched types: expected `{pty}`, found `{result}`"),
                            span,
                        )
                        .with_note(format!(
                            "`{}` produces a value of type `{result}` which cannot be stored in `{pty}`",
                            op.symbol()
                        )),
                    );
                    return TStmt::Expr(TExpr::error(span));
                }
                let rhs = self.coerce(rhs, &rt);
                TStmt::Compound {
                    place,
                    op: spec,
                    rhs,
                    span,
                }
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn check_place(&mut self, e: &Expr, usage: PlaceUse<'_>) -> Option<(TPlace, Type)> {
        let deny = |this: &mut Self, what: &str, name: &str, span: Span| -> Diagnostic {
            match usage {
                PlaceUse::Assign => {
                    Diagnostic::error(format!("cannot assign to {what} `{name}`"), span)
                }
                PlaceUse::MutCall(m) => {
                    let _ = this;
                    Diagnostic::error(
                        format!("cannot call mutating method `{m}` on {what} `{name}`"),
                        span,
                    )
                }
            }
        };
        match &e.kind {
            ExprKind::Ident(name) => {
                if let Some(b) = self.lookup_local(name).cloned() {
                    self.use_local(name, b.id, e.span);
                    let ty = b.ty?;
                    let what = match b.kind {
                        BindingKind::Var => return Some((TPlace::Local(b.id), ty)),
                        BindingKind::Let => "immutable variable",
                        BindingKind::Param => "parameter",
                        BindingKind::LoopVar => "loop variable",
                        BindingKind::Capture => "captured variable",
                    };
                    let mut d = deny(self, what, name, e.span);
                    if b.kind == BindingKind::Capture {
                        d = d.with_note(format!(
                            "a lambda gets a copy of `{name}` when it is created, so changing it here would change nothing outside; keep shared state in a script variable (lambdas read and write those directly) or in an array"
                        ));
                    }
                    if b.kind == BindingKind::Let {
                        d = d.with_note(format!(
                            "declare `{name}` with `var` instead of `let` to make it mutable"
                        ));
                    }
                    if name == "this" && self.in_method == Some(false) {
                        d = d.with_note("declare the method with `mut fn` to modify `this`");
                    }
                    self.push_diag(d);
                    return None;
                }
                if let Some((idx, g)) = self.lookup_global(name)
                    && idx < self.visible_globals
                {
                    let (ty, mutable) = (g.ty.clone(), g.mutable);
                    self.sym_global_use(name, e.span);
                    let ty = ty?;
                    if !mutable {
                        let d = deny(self, "immutable variable", name, e.span).with_note(format!(
                            "declare `{name}` with `var` instead of `let` to make it mutable"
                        ));
                        self.push_diag(d);
                        return None;
                    }
                    return Some((TPlace::Global(idx), ty));
                }
                if self.unit().consts.contains_key(name) {
                    let d = deny(self, "constant", name, e.span);
                    self.push_diag(d);
                    return None;
                }
                let suggestion = did_you_mean(name, self.visible_value_names());
                self.push_diag(with_suggestion(
                    Diagnostic::error(format!("unknown variable `{name}`"), e.span),
                    suggestion,
                ));
                None
            }
            ExprKind::SelfRef => {
                self.error("cannot assign to `self`", e.span);
                None
            }
            ExprKind::Field { object, field } => {
                if self.static_path(object).is_some() {
                    let _ = self.check_expr(e, None);
                    self.error("invalid assignment target", e.span);
                    return None;
                }
                let obj = self.check_expr(object, None);
                if obj.is_error() {
                    return None;
                }
                if let Type::Script(st) = &obj.ty {
                    let st = Rc::clone(st);
                    return self.check_handle_place(obj, &st, field);
                }
                if let Some(comp) = builtins::component_index(&obj.ty, &field.name) {
                    let (inner, _) = self.check_place(object, usage)?;
                    return Some((
                        TPlace::Comp {
                            inner: Box::new(inner),
                            comp,
                        },
                        Type::Float,
                    ));
                }
                if let Type::Struct(st) = &obj.ty {
                    let Some(idx) = st.field_index(&field.name) else {
                        self.unknown_field(&obj.ty, field);
                        return None;
                    };
                    self.sym_member_use(SymbolKind::Field, &obj.ty, &field.name, field.span);
                    let fty = st.fields[idx].ty.clone();
                    if fty == Type::Unit {
                        return None;
                    }
                    let (inner, _) = self.check_place(object, usage)?;
                    return Some((
                        TPlace::Field {
                            inner: Box::new(inner),
                            field: u16::try_from(idx).unwrap_or(u16::MAX),
                        },
                        fty,
                    ));
                }
                if let Some(prop) = self.reg.lookup_property(&obj.ty, &field.name).cloned() {
                    self.sym_host(SymbolKind::HostProperty, prop.getter, field.span);
                    let Some(setter) = prop.setter else {
                        self.error(
                            format!("property `{}` of `{}` is read-only", field.name, obj.ty),
                            field.span,
                        );
                        return None;
                    };
                    let getter = self.import(prop.getter, None);
                    let setter = self.import(setter, None);
                    return Some((
                        TPlace::Prop {
                            object: obj,
                            getter,
                            setter,
                        },
                        prop.ty,
                    ));
                }
                self.unknown_property(&obj.ty, field);
                None
            }
            ExprKind::Index { object, index } => {
                let coll = self.check_expr(object, None);
                if let Type::Map(kv) = coll.ty.clone() {
                    let (k, v) = *kv;
                    let key = self.check_expr(index, Some(&k));
                    let key = self.coerce(key, &k);
                    if key.is_error() {
                        return None;
                    }
                    return Some((
                        TPlace::MapEntry {
                            map: Box::new(coll),
                            key: Box::new(key),
                        },
                        v,
                    ));
                }
                let idx = self.check_expr(index, Some(&Type::Int));
                let idx = self.coerce(idx, &Type::Int);
                if coll.is_error() || idx.is_error() {
                    return None;
                }
                let Type::Array(elem) = coll.ty.clone() else {
                    self.error(
                        format!("cannot index into a value of type `{}`", coll.ty),
                        coll.span,
                    );
                    return None;
                };
                Some((
                    TPlace::Index {
                        array: coll,
                        index: idx,
                    },
                    *elem,
                ))
            }
            _ => {
                match usage {
                    PlaceUse::Assign => self.error("invalid assignment target", e.span),
                    PlaceUse::MutCall(m) => self.push_diag(
                        Diagnostic::error(
                            format!("cannot call mutating method `{m}` on a temporary value"),
                            e.span,
                        )
                        .with_note("store the value in a `var` first"),
                    ),
                }
                None
            }
        }
    }

    fn unknown_property(&mut self, ty: &Type, field: &Ident) {
        let mut cands: Vec<&str> = self.reg.member_names(ty);
        cands.extend(
            ["x", "y", "z", "w"]
                .into_iter()
                .filter(|c| builtins::component_index(ty, c).is_some()),
        );
        let suggestion = did_you_mean(&field.name, cands);
        self.push_diag(with_suggestion(
            Diagnostic::error(
                format!("unknown property `{}` on type `{ty}`", field.name),
                field.span,
            ),
            suggestion,
        ));
    }

    // ------------------------------------------------------------------
    // Expressions
    // ------------------------------------------------------------------

    #[allow(clippy::too_many_lines)]
    fn check_expr(&mut self, e: &Expr, expected: Option<&Type>) -> TExpr {
        let span = e.span;
        let mk = |kind, ty| TExpr { kind, ty, span };
        match &e.kind {
            ExprKind::Int(v) => mk(TExprKind::Const(Value::Int(*v)), Type::Int),
            ExprKind::Float(v) => mk(TExprKind::Const(Value::Float(*v)), Type::Float),
            ExprKind::Str(s) => mk(TExprKind::Const(Value::str(s)), Type::Str),
            ExprKind::Bool(b) => mk(TExprKind::Const(Value::Bool(*b)), Type::Bool),
            ExprKind::SelfRef => {
                if self.const_context {
                    self.error("constants cannot use `self`", span);
                    return TExpr::error(span);
                }
                mk(TExprKind::SelfEntity, Type::Entity)
            }
            ExprKind::Ident(name) => self.check_ident(name, span),
            ExprKind::Unary(UnaryOp::Neg, inner) => {
                let t = self.check_expr(inner, expected);
                if t.is_error() {
                    return t;
                }
                match (&t.kind, &t.ty) {
                    (TExprKind::Const(Value::Int(v)), _) => {
                        mk(TExprKind::Const(Value::Int(v.wrapping_neg())), Type::Int)
                    }
                    (TExprKind::Const(Value::Float(v)), _) => {
                        mk(TExprKind::Const(Value::Float(-v)), Type::Float)
                    }
                    (_, ty) => {
                        let op = match ty {
                            Type::Int => UnOp::NegInt,
                            Type::Float => UnOp::NegFloat,
                            Type::Vec2 => UnOp::NegVec2,
                            Type::Vec3 => UnOp::NegVec3,
                            other => {
                                self.error(
                                    format!("operator `-` cannot be applied to type `{other}`"),
                                    span,
                                );
                                return TExpr::error(span);
                            }
                        };
                        let ty = ty.clone();
                        mk(TExprKind::Unary(op, Box::new(t)), ty)
                    }
                }
            }
            ExprKind::Unary(UnaryOp::Not, inner) => {
                let t = self.check_expr(inner, Some(&Type::Bool));
                if t.is_error() {
                    return t;
                }
                if t.ty != Type::Bool {
                    self.error(
                        format!("operator `not` cannot be applied to type `{}`", t.ty),
                        span,
                    );
                    return TExpr::error(span);
                }
                if let TExprKind::Const(Value::Bool(b)) = t.kind {
                    return mk(TExprKind::Const(Value::Bool(!b)), Type::Bool);
                }
                mk(TExprKind::Unary(UnOp::Not, Box::new(t)), Type::Bool)
            }
            ExprKind::Binary(op @ (BinaryOp::And | BinaryOp::Or), a, b) => {
                let l = self.check_expr(a, Some(&Type::Bool));
                let r = self.check_expr(b, Some(&Type::Bool));
                if l.is_error() || r.is_error() {
                    return TExpr::error(span);
                }
                if l.ty != Type::Bool || r.ty != Type::Bool {
                    self.error(
                        format!(
                            "operator `{}` cannot be applied to types `{}` and `{}`",
                            op.symbol(),
                            l.ty,
                            r.ty
                        ),
                        span,
                    );
                    return TExpr::error(span);
                }
                let kind = if *op == BinaryOp::And {
                    TExprKind::And(Box::new(l), Box::new(r))
                } else {
                    TExprKind::Or(Box::new(l), Box::new(r))
                };
                mk(kind, Type::Bool)
            }
            ExprKind::Binary(op, a, b) => {
                let l = self.check_expr(a, None);
                let r = self.check_expr(b, None);
                if l.is_error() || r.is_error() {
                    return TExpr::error(span);
                }
                let Some((bop, result, lt, rt)) = binop_types(*op, &l.ty, &r.ty) else {
                    let d = Diagnostic::error(
                        format!(
                            "operator `{}` cannot be applied to types `{}` and `{}`",
                            op.symbol(),
                            l.ty,
                            r.ty
                        ),
                        span,
                    );
                    let d = binop_hint(d, *op, &l.ty, &r.ty);
                    self.push_diag(d);
                    return TExpr::error(span);
                };
                let l = self.coerce(l, &lt);
                let r = self.coerce(r, &rt);
                let e = mk(TExprKind::Binary(bop, Box::new(l), Box::new(r)), result);
                // Fold operations on constants (e.g. `W * W` with `let W`).
                // Faulting operations (integer division by zero) are not
                // folded, so they still fail at run time.
                match const_eval(&e) {
                    Some(v) if !matches!(v, Value::Array(_) | Value::Map(_)) => TExpr {
                        kind: TExprKind::Const(v),
                        ..e
                    },
                    _ => e,
                }
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => self.check_call(callee, type_args, args, span),
            ExprKind::MethodCall {
                receiver,
                method,
                type_args,
                args,
            } => self.check_method_call(receiver, method, type_args, args, span),
            ExprKind::Field { object, field } => self.check_field(object, field, span),
            ExprKind::Index { object, index } => {
                let coll = self.check_expr(object, None);
                if let Type::Map(kv) = coll.ty.clone() {
                    let (k, v) = *kv;
                    let key = self.check_expr(index, Some(&k));
                    let key = self.coerce(key, &k);
                    if key.is_error() {
                        return TExpr::error(span);
                    }
                    return mk(TExprKind::MapGet(Box::new(coll), Box::new(key)), v);
                }
                let idx = self.check_expr(index, Some(&Type::Int));
                let idx = self.coerce(idx, &Type::Int);
                if coll.is_error() || idx.is_error() {
                    return TExpr::error(span);
                }
                let Type::Array(elem) = coll.ty.clone() else {
                    self.error(
                        format!("cannot index into a value of type `{}`", coll.ty),
                        coll.span,
                    );
                    return TExpr::error(span);
                };
                mk(TExprKind::Index(Box::new(coll), Box::new(idx)), *elem)
            }
            ExprKind::Array(elems) => self.check_array(elems, expected, span),
            ExprKind::StructLit {
                path,
                type_args,
                fields,
            } => self.check_struct_lit(path, type_args, fields, expected, span),
            ExprKind::Map(entries) => self.check_map_lit(entries, expected, span),
            ExprKind::Format(parts) => self.check_format(parts, span),
            ExprKind::Lambda(l) => self
                .check_lambda(l, span, expected, lambda::LambdaUse::Value)
                .map_or_else(|| TExpr::error(span), |(e, _)| e),
            ExprKind::CallValue { callee, args } => {
                let f = self.check_expr(callee, None);
                self.call_fn_value(f, args, span)
            }
        }
    }

    /// `object.field`: struct fields, vector components, host properties,
    /// enum variants (`State.Idle`) and imported constants (`util.MAX`).
    fn check_field(&mut self, object: &Expr, field: &Ident, span: Span) -> TExpr {
        // Only this access may be a signal or function reference, not the
        // accesses inside `object`.
        let want_signal = std::mem::take(&mut self.allow_signal_ref);
        let want_fn = std::mem::take(&mut self.allow_fn_ref);
        if let ExprKind::Ident(name) = &object.kind
            && !self.is_variable(name)
            && self.script_named(name).is_some()
        {
            self.push_diag(
                Diagnostic::error(
                    format!("`{name}` is a script type, not a value"),
                    object.span,
                )
                .with_note(format!(
                    "help: reach the script on an entity through a handle: `e.script({name}).{}`",
                    field.name
                )),
            );
            return TExpr::error(span);
        }
        if let Some(res) = self.static_path(object) {
            if self.probe.is_some() {
                self.probe_static(&res, &expr_display(object), field.span);
            }
            return self.check_static_member(res, object, field, span);
        }
        if let ExprKind::Ident(name) = &object.kind
            && self.is_module(name)
            && !self.is_variable(name)
        {
            if self.probe.is_some() {
                self.probe_module(name, field.span);
            }
            self.error(
                format!(
                    "`{name}` is a module; module members must be called, e.g. `{name}.{}()`",
                    field.name
                ),
                span,
            );
            return TExpr::error(span);
        }
        let obj = self.check_expr(object, None);
        if obj.is_error() {
            return obj;
        }
        if self.probe.is_some() {
            self.probe_value(&obj.ty, field.span);
        }
        if let Type::Script(st) = &obj.ty {
            let st = Rc::clone(st);
            self.allow_signal_ref = want_signal;
            self.allow_fn_ref = want_fn;
            let e = self.check_handle_field(obj, &st, field, span);
            self.allow_signal_ref = false;
            self.allow_fn_ref = false;
            return e;
        }
        let mk = |kind, ty| TExpr { kind, ty, span };
        if let Some(comp) = builtins::component_index(&obj.ty, &field.name) {
            return mk(TExprKind::Comp(Box::new(obj), comp), Type::Float);
        }
        if let Type::Struct(st) = &obj.ty {
            if let Some(idx) = st.field_index(&field.name) {
                self.sym_member_use(SymbolKind::Field, &obj.ty, &field.name, field.span);
                let fty = st.fields[idx].ty.clone();
                if fty == Type::Unit {
                    // A field poisoned by an earlier error.
                    return TExpr::error(span);
                }
                let idx = u16::try_from(idx).unwrap_or(u16::MAX);
                // Fields of constant structs fold.
                if let TExprKind::Const(Value::Struct(s)) = &obj.kind
                    && let Some(v) = s.fields.get(usize::from(idx))
                {
                    return mk(TExprKind::Const(v.clone()), fty);
                }
                return mk(TExprKind::Field(Box::new(obj), idx), fty);
            }
            if self.lookup_method(&obj.ty, &field.name).is_some() {
                self.error(
                    format!(
                        "`{}` is a method of `{}`; call it with `{}()`",
                        field.name, obj.ty, field.name
                    ),
                    field.span,
                );
                return TExpr::error(span);
            }
            self.unknown_field(&obj.ty, field);
            return TExpr::error(span);
        }
        if let Some(prop) = self.reg.lookup_property(&obj.ty, &field.name).cloned() {
            self.sym_host(SymbolKind::HostProperty, prop.getter, field.span);
            let getter = self.import(prop.getter, None);
            return mk(TExprKind::CallHost(getter, vec![obj]), prop.ty);
        }
        if builtins::has_method(&obj.ty, &field.name)
            || self.reg.lookup_method(&obj.ty, &field.name).is_some()
            || self.lookup_method(&obj.ty, &field.name).is_some()
        {
            self.error(
                format!(
                    "`{}` is a method of `{}`; call it with `{}()`",
                    field.name, obj.ty, field.name
                ),
                field.span,
            );
            return TExpr::error(span);
        }
        self.unknown_property(&obj.ty, field);
        TExpr::error(span)
    }

    fn is_variable(&self, name: &str) -> bool {
        self.lookup_local(name).is_some()
            || (self.is_root() && self.global_map.contains_key(name))
            || (!self.unit().consts.is_empty() && self.unit().consts.contains_key(name))
    }

    fn check_ident(&mut self, name: &str, span: Span) -> TExpr {
        if let Some(b) = self.lookup_local(name).cloned() {
            self.use_local(name, b.id, span);
            return match &b.ty {
                Some(ty) => TExpr {
                    kind: TExprKind::Local(b.id),
                    ty: ty.clone(),
                    span,
                },
                None => TExpr::error(span),
            };
        }
        if self.symbols.is_some() && self.lookup_global(name).is_some() {
            self.sym_global_use(name, span);
        }
        if let Some((idx, g)) = self.lookup_global(name) {
            if idx >= self.visible_globals {
                let line = g.span.line;
                self.push_diag(
                    Diagnostic::error(
                        format!("global variable `{name}` is used before its declaration"),
                        span,
                    )
                    .with_note(format!("`{name}` is declared on line {line}")),
                );
                return TExpr::error(span);
            }
            if let (Some(v), Some(ty)) = (&g.constant, &g.ty) {
                return TExpr {
                    kind: TExprKind::Const(v.clone()),
                    ty: ty.clone(),
                    span,
                };
            }
            if self.const_context {
                self.push_diag(
                    Diagnostic::error(
                        format!("`{name}` is a variable and cannot be used in a constant"),
                        span,
                    )
                    .with_note(
                        "constants and field defaults may only use literals and other constants",
                    ),
                );
                return TExpr::error(span);
            }
            return match &g.ty {
                Some(ty) => TExpr {
                    kind: TExprKind::Global(idx),
                    ty: ty.clone(),
                    span,
                },
                None => TExpr::error(span),
            };
        }
        if let Some(c) = self.unit().consts.get(name).cloned() {
            self.sym_const_use(self.cur, name, span);
            return TExpr {
                kind: TExprKind::Const(c.value),
                ty: c.ty,
                span,
            };
        }
        if self.const_context && self.vars_ahead.contains(name) {
            self.push_diag(
                Diagnostic::error(
                    format!("`{name}` is a variable and cannot be used in a constant"),
                    span,
                )
                .with_note(
                    "constants and field defaults may only use literals and other constants",
                ),
            );
            return TExpr::error(span);
        }
        if self.own_signal(name).is_some() {
            self.signal_value_error(name, span);
        } else if self.script_named(name).is_some() {
            self.push_diag(
                Diagnostic::error(format!("`{name}` is a script type, not a value"), span)
                    .with_note(format!(
                        "help: get the handle of the script on an entity with `e.script({name})`"
                    )),
            );
        } else if self.is_module(name) {
            self.error(format!("`{name}` is a module, not a value"), span);
        } else if self.unit().generic_fns.contains_key(name) {
            self.generic_fn_value_error(name, span);
        } else if let Some(&idx) = self.unit().funcs.get(name) {
            if self.const_context {
                self.push_diag(
                    Diagnostic::error("constants cannot hold functions", span)
                        .with_note("use `let` or `var` for a variable that holds a function"),
                );
                return TExpr::error(span);
            }
            self.sym_fn_use(idx, span);
            return self.named_fn_value(idx, name, span);
        } else if self.unit().types.contains_key(name) {
            self.error(format!("`{name}` is a type, not a value"), span);
        } else if self.unit().failed_consts.contains(name) {
            // Already reported at the constant's declaration.
        } else if self.consts_ahead.contains(name) {
            self.push_diag(
                Diagnostic::error(
                    format!("constant `{name}` is used before its declaration"),
                    span,
                )
                .with_note("constants are evaluated in source order; move the declaration up"),
            );
        } else {
            let mut d = Diagnostic::error(format!("unknown variable `{name}`"), span);
            let suggestion = match name {
                "this" if self.in_method.is_none() => Some("self".to_string()),
                "null" | "nil" | "None" | "undefined" => {
                    d = d.with_note(
                        "Spark has no null value: test entities with `e.valid()` and use an enum for optional values",
                    );
                    None
                }
                _ => {
                    if let Some(help) = self.missing_import_help(name) {
                        d = d.with_note(help);
                        None
                    } else if let Some(q) = self.imported_member(name, decl::Member::Const) {
                        d = d
                            .with_note(format!(
                                "help: did you mean `{q}`? Imported names need their module prefix"
                            ))
                            .with_replacement(q);
                        None
                    } else if let Some(v) = self.variant_named(name) {
                        Some(v)
                    } else {
                        did_you_mean(name, self.visible_value_names())
                    }
                }
            };
            self.push_diag(with_suggestion(d, suggestion));
        }
        TExpr::error(span)
    }

    fn check_array(&mut self, elems: &[Expr], expected: Option<&Type>, span: Span) -> TExpr {
        let expected_elem = expected.and_then(Type::element).cloned();
        if elems.is_empty() {
            return match expected_elem {
                Some(elem) => TExpr {
                    kind: TExprKind::Array(Vec::new()),
                    ty: Type::array(elem),
                    span,
                },
                None => {
                    self.error(
                        "cannot infer the type of an empty array; add a type annotation such as `var a: [int] = []`",
                        span,
                    );
                    TExpr::error(span)
                }
            };
        }
        let checked: Vec<TExpr> = elems
            .iter()
            .map(|e| self.check_expr(e, expected_elem.as_ref()))
            .collect();
        if checked.iter().any(TExpr::is_error) {
            return TExpr::error(span);
        }
        let elem_ty = match expected_elem {
            Some(t) => t,
            None => unify_numeric(&checked),
        };
        if elem_ty == Type::Unit {
            self.error("arrays cannot contain `unit`", span);
            return TExpr::error(span);
        }
        let items: Vec<TExpr> = checked
            .into_iter()
            .map(|t| self.coerce(t, &elem_ty))
            .collect();
        if items.iter().any(TExpr::is_error) {
            return TExpr::error(span);
        }
        TExpr {
            kind: TExprKind::Array(items),
            ty: Type::array(elem_ty),
            span,
        }
    }

    /// Checks call arguments against parameter types.
    fn check_args(&mut self, args: &[Expr], params: &[Type]) -> Vec<TExpr> {
        args.iter()
            .enumerate()
            .map(|(i, a)| {
                let expected = params.get(i);
                let t = self.check_expr(a, expected);
                match expected {
                    Some(p) => self.coerce(t, p),
                    None => t,
                }
            })
            .collect()
    }

    /// `assert_eq(a, b)` / `assert_ne(a, b)`, optionally with a message:
    /// two values of one type, compared like `==`.
    fn check_assert_cmp(&mut self, name: &str, args: &[Expr], span: Span) -> TExpr {
        if self.const_context {
            return self.const_call_error(name, span);
        }
        if !(2..=3).contains(&args.len()) {
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "`{name}` expects two values and an optional message, found {}",
                        plural(args.len(), "argument")
                    ),
                    span,
                )
                .with_note(format!(
                    "example: `{name}(score, 3)` or `{name}(score, 3, \"after one coin\")`"
                )),
            );
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        }
        let left = self.check_expr(&args[0], None);
        let right = if left.is_error() {
            self.check_expr(&args[1], None)
        } else {
            let ty = left.ty.clone();
            let t = self.check_expr(&args[1], Some(&ty));
            self.coerce(t, &ty)
        };
        let mut targs = vec![left, right];
        if targs.iter().any(TExpr::is_error) {
            return TExpr::error(span);
        }
        let ty = &targs[0].ty;
        if *ty == Type::Unit || ty.contains_func() {
            self.error(
                format!("`{name}` cannot compare values of type `{ty}`"),
                targs[0].span,
            );
            return TExpr::error(span);
        }
        let equal = name == "assert_eq";
        let builtin = match (equal, args.get(2)) {
            (true, None) => Builtin::AssertEq,
            (false, None) => Builtin::AssertNe,
            (true, Some(_)) => Builtin::AssertEqMsg,
            (false, Some(_)) => Builtin::AssertNeMsg,
        };
        if let Some(m) = args.get(2) {
            let t = self.check_expr(m, Some(&Type::Str));
            let t = self.coerce(t, &Type::Str);
            if t.is_error() {
                return TExpr::error(span);
            }
            targs.push(t);
        }
        Self::finish_call(
            |a| TExprKind::CallBuiltin(builtin, a),
            targs,
            Type::Unit,
            span,
        )
    }

    fn arity_ok(
        &mut self,
        kind: &str,
        name: &str,
        expected: usize,
        found: usize,
        span: Span,
    ) -> bool {
        if expected == found {
            return true;
        }
        self.error(
            format!(
                "{kind} `{name}` expects {}, found {found}",
                plural(expected, "argument")
            ),
            span,
        );
        false
    }

    fn finish_call(
        make: impl FnOnce(Vec<TExpr>) -> TExprKind,
        args: Vec<TExpr>,
        ret: Type,
        span: Span,
    ) -> TExpr {
        if args.iter().any(TExpr::is_error) {
            return TExpr::error(span);
        }
        TExpr {
            kind: make(args),
            ty: ret,
            span,
        }
    }

    /// Calls script function `idx` (of any unit) with the given arguments.
    fn call_script_fn(&mut self, idx: u32, name: &str, args: &[Expr], span: Span) -> TExpr {
        let sig = self.funcs[idx as usize].clone();
        let params: Vec<Type> = sig
            .params
            .iter()
            .map(|p| p.clone().unwrap_or(Type::Unit))
            .collect();
        let targs = self.check_args(args, &params);
        let poisoned = sig.params.iter().any(Option::is_none);
        if !self.arity_ok("function", name, params.len(), args.len(), span) || poisoned {
            return TExpr::error(span);
        }
        Self::finish_call(|a| TExprKind::Call(idx, a), targs, sig.ret, span)
    }

    /// Rejects calls in constants (only pure builtins fold).
    fn const_call_error(&mut self, name: &str, span: Span) -> TExpr {
        self.push_diag(
            Diagnostic::error(
                format!("`{name}` cannot be called in a constant"),
                span,
            )
            .with_note("constants and field defaults may only use literals, operators, other constants and pure builtins such as `vec3(...)` or `math.sqrt(...)`"),
        );
        TExpr::error(span)
    }

    /// A direct call of the message handler when the script declares
    /// several (one per message type): the handler is chosen by the static
    /// type of the first argument.
    fn call_message_handler(&mut self, name: &str, args: &[Expr], span: Span) -> TExpr {
        let Some(first) = args.first() else {
            return self.call_script_fn(self.message_fns[0], name, args, span);
        };
        let msg = self.check_expr(first, None);
        if msg.is_error() {
            for a in &args[1..] {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        }
        let pick = |want: &Type, funcs: &[FuncSig], fns: &[u32]| {
            fns.iter().copied().find(|&i| {
                funcs[i as usize]
                    .params
                    .first()
                    .is_some_and(|p| p.as_ref() == Some(want))
            })
        };
        let idx = pick(&msg.ty, &self.funcs, &self.message_fns).or_else(|| {
            (msg.ty == Type::Int)
                .then(|| pick(&Type::Float, &self.funcs, &self.message_fns))
                .flatten()
        });
        let Some(idx) = idx else {
            let types: Vec<String> = self
                .message_fns
                .iter()
                .filter_map(|&i| self.funcs[i as usize].params.first().cloned().flatten())
                .map(|t| format!("`{t}`"))
                .collect();
            self.push_diag(
                Diagnostic::error(
                    format!("no `{name}` handler of this script takes a `{}`", msg.ty),
                    msg.span,
                )
                .with_note(format!("the handlers take {}", types.join(", "))),
            );
            for a in &args[1..] {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        };
        self.sym_fn_use(idx, span);
        let sig = self.funcs[idx as usize].clone();
        let params: Vec<Type> = sig
            .params
            .iter()
            .map(|p| p.clone().unwrap_or(Type::Unit))
            .collect();
        if !self.arity_ok("function", name, params.len(), args.len(), span) {
            return TExpr::error(span);
        }
        let mut targs = vec![self.coerce(msg, &params[0])];
        targs.extend(self.check_args(&args[1..], &params[1..]));
        Self::finish_call(|a| TExprKind::Call(idx, a), targs, sig.ret, span)
    }

    fn check_call(
        &mut self,
        callee: &Ident,
        type_args: &[TypeExpr],
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        let name = callee.name.as_str();
        let holds_fn = match self.lookup_local(name) {
            Some(b) => matches!(b.ty, Some(Type::Func(_))),
            None => self
                .lookup_global(name)
                .is_some_and(|(_, g)| matches!(g.ty, Some(Type::Func(_)))),
        };
        if holds_fn {
            self.deny_type_args(name, type_args);
            let f = self.check_ident(name, callee.span);
            return self.call_fn_value(f, args, span);
        }
        if let Some(id) = self.generic_fn_in(self.cur, name, args.len()) {
            return self.call_generic_fn(id, name, type_args, None, args, callee.span, span);
        }
        self.deny_type_args(name, type_args);
        if self.message_fns.len() > 1 && self.is_message_overload(name) && !self.const_context {
            return self.call_message_handler(name, args, span);
        }
        if let Some(&idx) = self.unit().funcs.get(name) {
            self.sym_fn_use(idx, callee.span);
            if self.const_context {
                return self.const_call_error(name, span);
            }
            return self.call_script_fn(idx, name, args, span);
        }
        if self.const_context && self.fn_names_ahead.contains(name) {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return self.const_call_error(name, span);
        }
        if self.symbols.is_some()
            && (matches!(
                name,
                "print" | "int" | "float" | "str" | "broadcast" | "assert_eq" | "assert_ne"
            ) || coroutine::COROUTINE_FUNCTIONS.contains(&name)
                || builtins::global_fn(name, args.len()).is_some())
        {
            self.sym_engine(
                SymbolKind::Builtin,
                name,
                callee.span,
                format!("{name}(...)"),
            );
        }
        if let Some(e) = self.check_coroutine_call(name, args, span) {
            return e;
        }
        match name {
            "print" => {
                if self.const_context {
                    return self.const_call_error(name, span);
                }
                let targs: Vec<TExpr> = args.iter().map(|a| self.check_expr(a, None)).collect();
                for t in &targs {
                    if !t.is_error() && t.ty == Type::Unit {
                        self.error("cannot print a value of type `unit`", t.span);
                        return TExpr::error(span);
                    }
                    if !t.is_error() && t.ty.contains_func() {
                        self.error(
                            format!(
                                "cannot print a value of type `{}` (it holds a function)",
                                t.ty
                            ),
                            t.span,
                        );
                        return TExpr::error(span);
                    }
                }
                return Self::finish_call(TExprKind::Print, targs, Type::Unit, span);
            }
            "int" | "float" | "str" => return self.check_conversion(name, args, span),
            "broadcast" => return self.check_broadcast(args, span),
            "assert_eq" | "assert_ne" => return self.check_assert_cmp(name, args, span),
            _ => {}
        }
        if let Some(Sig::Call {
            builtin,
            params,
            ret,
        }) = builtins::global_fn(name, args.len())
        {
            let targs = self.check_args(args, &params);
            if !self.arity_ok("function", name, params.len(), args.len(), span) {
                return TExpr::error(span);
            }
            return Self::finish_call(|a| TExprKind::CallBuiltin(builtin, a), targs, ret, span);
        }
        if let Some(id) = self.reg.lookup_global(name) {
            self.sym_host(SymbolKind::HostFunction, id, callee.span);
            if self.const_context {
                return self.const_call_error(name, span);
            }
            return self.check_host_call(id, None, &[], args, span);
        }
        if let Some(t) = self.unit().types.get(name).cloned() {
            self.push_diag(
                Diagnostic::error(format!("`{name}` is a type, not a function"), callee.span)
                    .with_note(match t {
                        NamedType::Struct(_) => {
                            format!("help: create a value with `{name} {{ field: value }}`")
                        }
                        NamedType::Enum(_) => {
                            format!("help: create a value with `{name}.Variant`")
                        }
                    }),
            );
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        }
        if self.lookup_local(name).is_some() || self.lookup_global(name).is_some() {
            let f = self.check_ident(name, callee.span);
            return self.call_fn_value(f, args, span);
        }
        let mut d = Diagnostic::error(format!("unknown function `{name}`"), callee.span);
        if let Some(q) = self.imported_member(name, decl::Member::Func) {
            d = d
                .with_note(format!(
                    "help: did you mean `{q}`? Imported names need their module prefix"
                ))
                .with_replacement(q);
            self.push_diag(d);
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        }
        let mut cands: Vec<&str> = self.unit().funcs.keys().map(String::as_str).collect();
        cands.extend(builtins::BUILTIN_FUNCTIONS);
        cands.extend(coroutine::COROUTINE_FUNCTIONS);
        cands.extend(self.reg.global_names());
        let suggestion = did_you_mean(name, cands);
        if suggestion.is_none()
            && let Some(hint) = crate::suggest::method_hint(name)
        {
            d = d.with_note(format!(
                "help: this is a method or module function in Spark: `{hint}`"
            ));
        }
        self.push_diag(with_suggestion(d, suggestion));
        for a in args {
            let _ = self.check_expr(a, None);
        }
        TExpr::error(span)
    }

    fn check_conversion(&mut self, name: &str, args: &[Expr], span: Span) -> TExpr {
        let targs: Vec<TExpr> = args.iter().map(|a| self.check_expr(a, None)).collect();
        if !self.arity_ok("function", name, 1, args.len(), span) || targs[0].is_error() {
            return TExpr::error(span);
        }
        let arg = targs
            .into_iter()
            .next()
            .unwrap_or_else(|| TExpr::error(span));
        let mk = |kind, ty| TExpr { kind, ty, span };
        let builtin = match (name, &arg.ty) {
            ("int", Type::Int) | ("float", Type::Float) | ("str", Type::Str) => {
                return TExpr { span, ..arg };
            }
            ("float", Type::Int) => {
                return TExpr {
                    span,
                    ..int_to_float(arg)
                };
            }
            ("int", Type::Float) => Builtin::FloatToInt,
            ("int", Type::Bool) => Builtin::BoolToInt,
            ("int", Type::Str) => Builtin::StrToInt,
            ("float", Type::Bool) => Builtin::BoolToFloat,
            ("float", Type::Str) => Builtin::StrToFloat,
            ("str", ty) if *ty != Type::Unit && !ty.contains_func() => Builtin::ToStr,
            (_, ty) => {
                self.error(
                    format!("cannot convert a value of type `{ty}` to `{name}`"),
                    arg.span,
                );
                return TExpr::error(span);
            }
        };
        let ty = Type::from_name(name).unwrap_or(Type::Unit);
        let e = mk(TExprKind::CallBuiltin(builtin, vec![arg]), ty);
        match const_eval(&e) {
            Some(v) => TExpr {
                kind: TExprKind::Const(v),
                ..e
            },
            None => e,
        }
    }

    fn check_host_call(
        &mut self,
        entry_id: u32,
        receiver: Option<TExpr>,
        type_args: &[TypeExpr],
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        let reg = self.reg;
        let Some(entry) = reg.entry(entry_id) else {
            return TExpr::error(span);
        };
        let skip = usize::from(receiver.is_some());
        if let Some(generic) = &entry.generic {
            return self.check_generic_host_call(entry, generic, entry_id, type_args, args, span);
        }
        self.deny_type_args(&entry.name, type_args);
        let params = &entry.params[skip.min(entry.params.len())..];
        let mut targs = Vec::with_capacity(args.len() + skip);
        targs.extend(receiver);
        targs.extend(self.check_args(args, params));
        let (kind, name) = if skip == 1 {
            (
                "method",
                entry.name.rsplit('.').next().unwrap_or(&entry.name),
            )
        } else {
            ("function", entry.name.as_str())
        };
        if !self.arity_ok(kind, name, params.len(), args.len(), span) {
            return TExpr::error(span);
        }
        let import = self.import(entry_id, None);
        Self::finish_call(
            |a| TExprKind::CallHost(import, a),
            targs,
            entry.ret.clone(),
            span,
        )
    }

    /// A call of a generic host module function: `T` is the static type of
    /// the argument in the generic position, checked without an expected
    /// type; the call imports the function instantiated at `T`.
    fn check_generic_host_call(
        &mut self,
        entry: &HostEntry<C>,
        generic: &GenericEntry<C>,
        entry_id: u32,
        type_args: &[TypeExpr],
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        // `data.load<Item>(path)`: the call names `T`.
        let mut named = None;
        match type_args {
            [] => {}
            [t] => match self.resolve_value_type(t) {
                Some(ty) => named = Some((ty, t.span)),
                None => {
                    for a in args {
                        let _ = self.check_expr(a, None);
                    }
                    return TExpr::error(span);
                }
            },
            [_, second, ..] => {
                self.error(
                    format!(
                        "`{}` takes one type argument, found {}",
                        entry.name,
                        type_args.len()
                    ),
                    second.span,
                );
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                return TExpr::error(span);
            }
        }
        if named.is_none() && generic.param.is_none() {
            self.error(
                format!(
                    "`{}` needs the type it returns: write it after the name, as in `{}<Item>(...)`",
                    entry.name, entry.name
                ),
                span,
            );
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        }
        let mut targs = Vec::with_capacity(args.len());
        let mut instance = named.clone();
        for (i, a) in args.iter().enumerate() {
            if generic.param == Some(i) {
                let t = match &named {
                    Some((ty, _)) => {
                        let t = self.check_expr(a, Some(ty));
                        self.coerce(t, ty)
                    }
                    None => {
                        let t = self.check_expr(a, None);
                        if !t.is_error() {
                            instance = Some((t.ty.clone(), a.span));
                        }
                        t
                    }
                };
                targs.push(t);
            } else {
                let expected = entry.params.get(i);
                let t = self.check_expr(a, expected);
                targs.push(match expected {
                    Some(p) => self.coerce(t, p),
                    None => t,
                });
            }
        }
        if !self.arity_ok(
            "function",
            &entry.name,
            entry.params.len(),
            args.len(),
            span,
        ) {
            return TExpr::error(span);
        }
        let Some((ty, arg_span)) = instance else {
            return TExpr::error(span);
        };
        let rejected = if ty == Type::Unit {
            Some("it has no value".to_string())
        } else if ty.contains_func() {
            Some("function values belong to the script that made them".to_string())
        } else {
            (generic.accepts)(&ty).err()
        };
        if let Some(why) = rejected {
            self.error(
                format!("`{}` cannot take a value of type `{ty}`: {why}", entry.name),
                arg_span,
            );
            return TExpr::error(span);
        }
        let (_, ret) = entry.instantiate(Some(&ty));
        let import = self.import(entry_id, Some(ty));
        Self::finish_call(|a| TExprKind::CallHost(import, a), targs, ret, span)
    }

    /// Reports type arguments written after something that is not generic.
    fn deny_type_args(&mut self, name: &str, type_args: &[TypeExpr]) {
        if let Some(first) = type_args.first() {
            self.error(
                format!("`{name}` is not a generic function: it takes no type arguments"),
                first.span,
            );
        }
    }

    #[allow(clippy::too_many_lines)]
    fn check_method_call(
        &mut self,
        receiver: &Expr,
        method: &Ident,
        type_args: &[TypeExpr],
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        let signal_method = matches!(method.name.as_str(), "emit" | "connect" | "disconnect");
        // `opened.emit(...)`: a signal of this script (any method, so a
        // misspelt one gets the signal methods as suggestions).
        if let ExprKind::Ident(name) = &receiver.kind
            && let Some(sig) = self.own_signal(name)
        {
            self.sym_signal_use(name, receiver.span);
            return self.check_signal_method(sig, method, args, span);
        }
        // `util.lerp(...)`, `State.Hit(...)`, `util.State.Hit(...)`.
        if let Some(res) = self.static_path(receiver) {
            if self.probe.is_some() {
                self.probe_static(&res, &expr_display(receiver), method.span);
            }
            return self.check_static_call(res, receiver, method, type_args, args, span);
        }
        // `items.map<str>(f)`: the array methods taking a function are
        // generic; any other method with type arguments is an error.
        let array_fn = prelude::ARRAY_FUNCTION_NAMES.contains(&method.name.as_str());
        // A generic host module function takes its `T` (checked with it).
        let host_generic = match &receiver.kind {
            ExprKind::Ident(module)
                if !self.is_variable(module) && self.host_modules.contains(module.as_str()) =>
            {
                self.reg
                    .lookup_module_fn(module, &method.name)
                    .and_then(|id| self.reg.entry(id))
                    .is_some_and(|e| e.generic.is_some())
            }
            _ => false,
        };
        if !array_fn && !host_generic {
            self.deny_type_args(&method.name, type_args);
        }
        // Module calls: `math.sin(x)`, `input.key_down("W")`.
        if let ExprKind::Ident(module) = &receiver.kind
            && !self.is_variable(module)
        {
            if self.probe.is_some()
                && (builtins::BUILTIN_MODULES.contains(&module.as_str())
                    || self.host_modules.contains(module.as_str()))
            {
                self.probe_module(module, method.span);
            }
            if builtins::BUILTIN_MODULES.contains(&module.as_str()) {
                if self.symbols.is_some() {
                    let full = format!("{module}.{}", method.name);
                    self.sym_engine(
                        SymbolKind::Builtin,
                        &full,
                        method.span,
                        format!("{full}(...)"),
                    );
                }
                return self.check_builtin_module_call(module, method, args, span);
            }
            if self.host_modules.contains(module.as_str()) {
                if self.const_context {
                    return self.const_call_error(&format!("{module}.{}", method.name), span);
                }
                let qualified = format!("{module}.{}", method.name);
                return match self.reg.lookup_module_fn(module, &method.name) {
                    Some(id) => {
                        self.sym_host(SymbolKind::HostFunction, id, method.span);
                        self.check_host_call(id, None, type_args, args, span)
                    }
                    None => match self.call_prelude_fn(
                        module,
                        &qualified,
                        method,
                        &[],
                        None,
                        args,
                        span,
                    ) {
                        Ok(e) => e,
                        Err(_) => {
                            let script_fns = self.prelude_fn_names(module);
                            let mut cands = self.reg.module_function_names(module);
                            cands.extend(script_fns.iter().map(|(n, _)| n.as_str()));
                            let suggestion = did_you_mean(&method.name, cands);
                            self.push_diag(with_suggestion(
                                Diagnostic::error(
                                    format!(
                                        "unknown function `{}` in module `{module}`",
                                        method.name
                                    ),
                                    method.span,
                                ),
                                suggestion,
                            ));
                            TExpr::error(span)
                        }
                    },
                };
            }
            if self.script_named(module).is_some() {
                self.push_diag(
                    Diagnostic::error(
                        format!("`{module}` is a script, so its functions run on the entities it is attached to"),
                        receiver.span,
                    )
                    .with_note(format!(
                        "help: call it through a handle: `e.script({module}).{}(...)`; move code shared by several scripts into a module (a file without variables, signals or `pub fn`s)",
                        method.name
                    )),
                );
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                return TExpr::error(span);
            }
            if !self.unit().funcs.contains_key(module.as_str()) {
                let mut cands = self.visible_value_names();
                cands.extend(builtins::BUILTIN_MODULES);
                cands.extend(self.host_modules.iter().map(String::as_str));
                cands.extend(self.unit().imports.keys().map(String::as_str));
                cands.extend(self.unit().types.keys().map(String::as_str));
                let suggestion = did_you_mean(module, cands);
                let d = Diagnostic::error(
                    format!("unknown variable or module `{module}`"),
                    receiver.span,
                );
                let d = if let Some(help) = self.missing_import_help(module) {
                    d.with_note(help)
                } else if suggestion.is_none() {
                    d.with_note(format!(
                        "help: if `{module}` is a script, import it with its path in the project: `import \"scripts/{module}.spk\"`"
                    ))
                } else {
                    with_suggestion(d, suggestion)
                };
                self.push_diag(d);
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                return TExpr::error(span);
            }
        }

        let mut recv = if signal_method && matches!(receiver.kind, ExprKind::Field { .. }) {
            // `door.opened.connect(f)`: the receiver may be a signal.
            self.allow_signal_ref = true;
            let e = self.check_expr(receiver, None);
            self.allow_signal_ref = false;
            if let TExprKind::SignalRef(i) = e.kind {
                if let Some(sig) = self
                    .pending_signals
                    .get_mut(i as usize)
                    .and_then(Option::take)
                {
                    return self.check_signal_method(sig, method, args, span);
                }
                return TExpr::error(span);
            }
            e
        } else {
            self.check_expr(receiver, None)
        };
        if recv.is_error() {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        }
        if self.probe.is_some() {
            self.probe_value(&recv.ty, method.span);
        }
        if array_fn && matches!(recv.ty, Type::Array(_)) {
            let shown = format!("array.{}", method.name);
            match self.call_prelude_fn(
                prelude::ARRAY_MODULE,
                &shown,
                method,
                type_args,
                Some(recv),
                args,
                span,
            ) {
                Ok(e) => return e,
                Err(Some(r)) => recv = r,
                Err(None) => return TExpr::error(span),
            }
        } else if array_fn {
            self.deny_type_args(&method.name, type_args);
        }
        if method.name == "script" && recv.ty.is_entity_like() {
            return self.check_script_of(recv, args, span);
        }
        if let Type::Script(st) = &recv.ty {
            let st = Rc::clone(st);
            return self.check_handle_call(recv, &st, method, args, span);
        }
        if recv.ty == Type::Coroutine {
            return self.check_coroutine_method(recv, method, args, span);
        }
        if let Some(m) = self.lookup_method(&recv.ty, &method.name) {
            self.sym_member_use(SymbolKind::Method, &recv.ty, &method.name, method.span);
            return self.check_user_method_call(m, recv, receiver, method, args, span);
        }
        if recv.ty == Type::Entity && method.name == "send" {
            self.sym_engine(
                SymbolKind::HostMethod,
                "entity.send",
                method.span,
                "entity.send(message)".into(),
            );
            return self.check_send(recv, args, span);
        }
        if let Some(id) = self.reg.lookup_method(&recv.ty, &method.name) {
            self.sym_host(SymbolKind::HostMethod, id, method.span);
            if self.const_context {
                return self.const_call_error(&method.name, span);
            }
            return self.check_host_call(id, Some(recv), &[], args, span);
        }
        if let Some(Sig::Call {
            builtin,
            params,
            ret,
        }) = builtins::method(&recv.ty, &method.name)
        {
            if self.symbols.is_some() {
                let detail = format!("{}.{}(...)", recv.ty, method.name);
                let full = format!("{}.{}", builtin_receiver(&recv.ty), method.name);
                self.sym_engine(SymbolKind::Builtin, &full, method.span, detail);
            }
            let mut targs = vec![recv];
            targs.extend(self.check_args(args, &params));
            if !self.arity_ok("method", &method.name, params.len(), args.len(), span) {
                return TExpr::error(span);
            }
            let e = Self::finish_call(|a| TExprKind::CallBuiltin(builtin, a), targs, ret, span);
            return match const_eval(&e) {
                Some(v) if !matches!(v, Value::Array(_) | Value::Map(_)) => TExpr {
                    kind: TExprKind::Const(v),
                    ..e
                },
                _ => e,
            };
        }
        if let Type::Struct(s) = &recv.ty
            && let Some(fi) = s.field_index(&method.name)
            && matches!(s.fields[fi].ty, Type::Func(_))
        {
            let fty = s.fields[fi].ty.clone();
            self.sym_member_use(SymbolKind::Field, &recv.ty, &method.name, method.span);
            let f = TExpr {
                kind: TExprKind::Field(Box::new(recv), u16::try_from(fi).unwrap_or(u16::MAX)),
                ty: fty,
                span: receiver.span.to(method.span),
            };
            return self.call_fn_value(f, args, span);
        }
        let is_field = self.reg.lookup_property(&recv.ty, &method.name).is_some()
            || builtins::component_index(&recv.ty, &method.name).is_some()
            || matches!(&recv.ty, Type::Struct(s) if s.field_index(&method.name).is_some());
        if is_field {
            self.error(
                format!(
                    "`{}` is a property of `{}`, not a method; remove the parentheses",
                    method.name, recv.ty
                ),
                method.span,
            );
        } else {
            let mut cands: Vec<&str> = self.reg.member_names(&recv.ty);
            // The name lists cover every element type (`join` is listed for
            // all arrays); suggest only methods this receiver has.
            cands.extend(
                builtins::method_names(&recv.ty)
                    .iter()
                    .copied()
                    .filter(|n| builtins::method(&recv.ty, n).is_some()),
            );
            let user = self.method_names(&recv.ty);
            cands.extend(user.iter().map(String::as_str));
            if matches!(&recv.ty, Type::Array(_)) {
                cands.extend(prelude::ARRAY_FUNCTION_NAMES);
            }
            let mut d = Diagnostic::error(
                format!("unknown method `{}` on type `{}`", method.name, recv.ty),
                method.span,
            );
            if matches!(&recv.ty, Type::Array(_))
                && matches!(method.name.as_str(), "sort" | "sorted_indices")
            {
                // Say how to order other elements.
                d = d.with_note(
                    "note: only arrays of `int`, `float` or `str` have `sort()`; \
                     order other elements with a comparison: \
                     `items.sort_by(fn(a, b) => a.hp < b.hp)`",
                );
            } else {
                d = with_suggestion(d, did_you_mean(&method.name, cands));
            }
            self.push_diag(d);
        }
        for a in args {
            let _ = self.check_expr(a, None);
        }
        TExpr::error(span)
    }

    fn check_builtin_module_call(
        &mut self,
        module: &str,
        method: &Ident,
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        let targs: Vec<TExpr> = args.iter().map(|a| self.check_expr(a, None)).collect();
        let arg_types: Vec<Type> = targs.iter().map(|t| t.ty.clone()).collect();
        let qualified = format!("{module}.{}", method.name);
        match builtins::module_fn(module, &method.name, &arg_types) {
            None => {
                let suggestion = did_you_mean(
                    &method.name,
                    builtins::module_fn_names(module).iter().copied(),
                );
                self.push_diag(with_suggestion(
                    Diagnostic::error(
                        format!("unknown function `{}` in module `{module}`", method.name),
                        method.span,
                    ),
                    suggestion,
                ));
                TExpr::error(span)
            }
            Some(Sig::Const(value, ty)) => {
                if !self.arity_ok("function", &qualified, 0, args.len(), span) {
                    return TExpr::error(span);
                }
                TExpr {
                    kind: TExprKind::Const(value),
                    ty,
                    span,
                }
            }
            Some(Sig::Call {
                builtin,
                params,
                ret,
            }) => {
                if self.const_context && !builtin.is_pure() {
                    return self.const_call_error(&qualified, span);
                }
                if !self.arity_ok("function", &qualified, params.len(), args.len(), span) {
                    return TExpr::error(span);
                }
                let targs: Vec<TExpr> = targs
                    .into_iter()
                    .zip(&params)
                    .map(|(t, p)| self.coerce(t, p))
                    .collect();
                let e = Self::finish_call(|a| TExprKind::CallBuiltin(builtin, a), targs, ret, span);
                if self.const_context {
                    return match const_eval(&e) {
                        Some(v) => TExpr {
                            kind: TExprKind::Const(v),
                            ..e
                        },
                        None => e,
                    };
                }
                e
            }
        }
    }

    /// The expression for the default value of a `var x: T` without an
    /// initializer. Arrays and maps (also inside structs and enums) are
    /// created fresh on every evaluation; everything else is a constant.
    fn default_expr(&mut self, ty: &Type, span: Span) -> TExpr {
        let kind = match ty {
            Type::Array(_) => TExprKind::Array(Vec::new()),
            Type::Map(..) => TExprKind::NewMap(Vec::new()),
            Type::Struct(s) if contains_container(ty) => {
                let fields = s
                    .fields
                    .iter()
                    .map(|f| {
                        if contains_container(&f.ty) {
                            self.default_expr(&f.ty, span)
                        } else {
                            TExpr {
                                kind: TExprKind::Const(f.default.clone()),
                                ty: f.ty.clone(),
                                span,
                            }
                        }
                    })
                    .collect();
                TExprKind::NewStruct(self.struct_type_index(s), fields)
            }
            Type::Enum(e) if contains_container(ty) => {
                let payload = e
                    .variants
                    .first()
                    .map(|v| {
                        v.fields
                            .iter()
                            .map(|t| self.default_expr(t, span))
                            .collect()
                    })
                    .unwrap_or_default();
                TExprKind::NewVariant(self.ctor_index(e, 0), 0, payload)
            }
            other => TExprKind::Const(other.default_value()),
        };
        TExpr {
            kind,
            ty: ty.clone(),
            span,
        }
    }

    /// Index of a struct type in the program's struct table.
    fn struct_type_index(&mut self, s: &Rc<StructType>) -> u32 {
        let key = Rc::as_ptr(s).addr();
        if let Some(&i) = self.struct_index.get(&key) {
            return i;
        }
        let i = u32::try_from(self.struct_types.len()).unwrap_or(u32::MAX);
        self.struct_types.push(Rc::clone(s));
        self.struct_index.insert(key, i);
        i
    }

    /// Index of a variant constructor in the program's constructor table.
    fn ctor_index(&mut self, e: &Rc<EnumType>, tag: u32) -> u32 {
        let key = (Rc::as_ptr(e).addr(), tag);
        if let Some(&i) = self.ctor_index.get(&key) {
            return i;
        }
        let i = u32::try_from(self.variant_ctors.len()).unwrap_or(u32::MAX);
        self.variant_ctors.push((Rc::clone(e), tag));
        self.ctor_index.insert(key, i);
        i
    }
}

/// How the API reference names the receiver of a built-in method
/// (`array.push`, `str.split`, `map.get`).
fn builtin_receiver(ty: &Type) -> String {
    match ty {
        Type::Array(_) => "array".into(),
        Type::Map(..) => "map".into(),
        other => other.to_string(),
    }
}

/// The source spelling of a static path (`util`, `util.State`) for probe
/// results.
fn expr_display(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Ident(name) => name.clone(),
        ExprKind::Field { object, field } => format!("{}.{}", expr_display(object), field.name),
        _ => String::new(),
    }
}

/// Returns `true` if the *default value* of `ty` contains an array or map
/// (which must be created fresh for every value). Uses the flags computed
/// when the types were built, so it is O(1) per level.
fn contains_container(ty: &Type) -> bool {
    match ty {
        Type::Enum(e) => e
            .variants
            .first()
            .is_some_and(|v| v.fields.iter().any(Type::has_container)),
        other => other.has_container(),
    }
}

/// The element type of a literal without an expected type: the type of the
/// first element, or `float` if all elements are numeric and one is a
/// float.
fn unify_numeric(items: &[TExpr]) -> Type {
    let first = items.first().map_or(Type::Unit, |t| t.ty.clone());
    let all_numeric = items.iter().all(|t| t.ty.is_numeric());
    if all_numeric && items.iter().any(|t| t.ty == Type::Float) {
        Type::Float
    } else {
        first
    }
}

/// Adds hints to an "operator cannot be applied" error.
fn binop_hint(d: Diagnostic, op: BinaryOp, l: &Type, r: &Type) -> Diagnostic {
    match (op, l, r) {
        (BinaryOp::Add, Type::Str, other) | (BinaryOp::Add, other, Type::Str)
            if *other != Type::Str && *other != Type::Unit =>
        {
            d.with_note(
                "help: convert the value with `str(...)`, e.g. `\"score: \" + str(score)`, or use a format string `f\"score: {score}\"`",
            )
        }
        (BinaryOp::Eq | BinaryOp::Ne, Type::Array(_), _) | (BinaryOp::Eq | BinaryOp::Ne, Type::Map(..), _) => {
            d.with_note("arrays and maps cannot be compared with `==`; compare their elements")
        }
        (BinaryOp::Eq | BinaryOp::Ne, Type::Struct(_) | Type::Enum(_), _) if l == r => {
            match l.incomparable_part() {
                Some((path, ty)) => d.with_note(format!(
                    "`{l}` cannot be compared because `{path}` has type `{ty}`; arrays and maps cannot be compared with `==`, so compare the fields you need"
                )),
                None => d,
            }
        }
        (BinaryOp::BitAnd | BinaryOp::BitOr, Type::Bool, Type::Bool) => d.with_note(format!(
            "help: use `{}` for booleans; `{}` works on `int`s",
            if op == BinaryOp::BitAnd { "and" } else { "or" },
            op.symbol()
        )),
        (BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::Shl | BinaryOp::Shr, _, _) => {
            d.with_note("bitwise operators work on `int`s only")
        }
        (_, Type::Int, Type::Vec2 | Type::Vec3) | (_, Type::Vec2 | Type::Vec3, Type::Int)
            if op != BinaryOp::Mul && op != BinaryOp::Div =>
        {
            d.with_note("vectors can only be scaled (`*`, `/`) by numbers")
        }
        _ => d,
    }
}

fn int_to_float(e: TExpr) -> TExpr {
    #[allow(clippy::cast_precision_loss)]
    if let TExprKind::Const(Value::Int(v)) = e.kind {
        return TExpr {
            kind: TExprKind::Const(Value::Float(v as f64)),
            ty: Type::Float,
            span: e.span,
        };
    }
    let span = e.span;
    TExpr {
        kind: TExprKind::IntToFloat(Box::new(e)),
        ty: Type::Float,
        span,
    }
}

/// Determines the specialized operator for `l op r`.
///
/// Returns `(op, result type, left operand type, right operand type)`; the
/// operand types may differ from `l`/`r` only by `int → float` widening.
pub(crate) fn binop_types(op: BinaryOp, l: &Type, r: &Type) -> Option<(BinOp, Type, Type, Type)> {
    use Type::{Bool, Entity, Float, Int, Quat, Str, Vec2, Vec3};
    let num = |t: &Type| t.is_numeric();
    let same = |o: BinOp, t: Type| Some((o, t.clone(), t.clone(), t));
    match op {
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
            let pick = |ops: [BinOp; 5]| match op {
                BinaryOp::Add => ops[0],
                BinaryOp::Sub => ops[1],
                BinaryOp::Mul => ops[2],
                BinaryOp::Div => ops[3],
                _ => ops[4],
            };
            match (l, r) {
                (Int, Int) => same(
                    pick([
                        BinOp::AddInt,
                        BinOp::SubInt,
                        BinOp::MulInt,
                        BinOp::DivInt,
                        BinOp::RemInt,
                    ]),
                    Int,
                ),
                (a, b) if num(a) && num(b) => same(
                    pick([
                        BinOp::AddFloat,
                        BinOp::SubFloat,
                        BinOp::MulFloat,
                        BinOp::DivFloat,
                        BinOp::RemFloat,
                    ]),
                    Float,
                ),
                (Vec2, Vec2) if op != BinaryOp::Rem => same(
                    pick([
                        BinOp::AddVec2,
                        BinOp::SubVec2,
                        BinOp::MulVec2,
                        BinOp::DivVec2,
                        BinOp::AddVec2,
                    ]),
                    Vec2,
                ),
                (Vec3, Vec3) if op != BinaryOp::Rem => same(
                    pick([
                        BinOp::AddVec3,
                        BinOp::SubVec3,
                        BinOp::MulVec3,
                        BinOp::DivVec3,
                        BinOp::AddVec3,
                    ]),
                    Vec3,
                ),
                (Vec2, b) if num(b) && op == BinaryOp::Mul => {
                    Some((BinOp::MulVec2Float, Vec2, Vec2, Float))
                }
                (Vec2, b) if num(b) && op == BinaryOp::Div => {
                    Some((BinOp::DivVec2Float, Vec2, Vec2, Float))
                }
                (a, Vec2) if num(a) && op == BinaryOp::Mul => {
                    Some((BinOp::MulFloatVec2, Vec2, Float, Vec2))
                }
                (Vec3, b) if num(b) && op == BinaryOp::Mul => {
                    Some((BinOp::MulVec3Float, Vec3, Vec3, Float))
                }
                (Vec3, b) if num(b) && op == BinaryOp::Div => {
                    Some((BinOp::DivVec3Float, Vec3, Vec3, Float))
                }
                (a, Vec3) if num(a) && op == BinaryOp::Mul => {
                    Some((BinOp::MulFloatVec3, Vec3, Float, Vec3))
                }
                (Quat, Quat) if op == BinaryOp::Mul => same(BinOp::MulQuat, Quat),
                (Quat, Vec3) if op == BinaryOp::Mul => Some((BinOp::MulQuatVec3, Vec3, Quat, Vec3)),
                (Str, Str) if op == BinaryOp::Add => same(BinOp::Concat, Str),
                _ => None,
            }
        }
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
            let (iop, fop) = match op {
                BinaryOp::Lt => (BinOp::LtInt, BinOp::LtFloat),
                BinaryOp::Le => (BinOp::LeInt, BinOp::LeFloat),
                BinaryOp::Gt => (BinOp::GtInt, BinOp::GtFloat),
                _ => (BinOp::GeInt, BinOp::GeFloat),
            };
            match (l, r) {
                (Int, Int) => Some((iop, Bool, Int, Int)),
                (a, b) if num(a) && num(b) => Some((fop, Bool, Float, Float)),
                _ => None,
            }
        }
        BinaryOp::Eq | BinaryOp::Ne => {
            let eq = op == BinaryOp::Eq;
            match (l, r) {
                (Int, Int) => Some((if eq { BinOp::EqInt } else { BinOp::NeInt }, Bool, Int, Int)),
                (a, b) if num(a) && num(b) => Some((
                    if eq { BinOp::EqFloat } else { BinOp::NeFloat },
                    Bool,
                    Float,
                    Float,
                )),
                (a, b)
                    if a == b
                        && (matches!(
                            a,
                            Bool | Str | Vec2 | Vec3 | Quat | Entity | Type::Script(_)
                        ) || (matches!(a, Type::Struct(_) | Type::Enum(_))
                            && a.is_comparable())) =>
                {
                    Some((
                        if eq { BinOp::Eq } else { BinOp::Ne },
                        Bool,
                        a.clone(),
                        a.clone(),
                    ))
                }
                _ => None,
            }
        }
        BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::Shl | BinaryOp::Shr => {
            let o = match op {
                BinaryOp::BitAnd => BinOp::BitAndInt,
                BinaryOp::BitOr => BinOp::BitOrInt,
                BinaryOp::BitXor => BinOp::BitXorInt,
                BinaryOp::Shl => BinOp::ShlInt,
                _ => BinOp::ShrInt,
            };
            (*l == Int && *r == Int).then_some((o, Int, Int, Int))
        }
        BinaryOp::And | BinaryOp::Or => None,
    }
}

/// Evaluates a typed expression at compile time if it only consists of
/// literals, arithmetic and pure builtins. Arrays are never constant (each
/// instance must get its own array).
pub(crate) fn const_eval(e: &TExpr) -> Option<Value> {
    match &e.kind {
        TExprKind::Const(v) => Some(v.clone()),
        TExprKind::IntToFloat(inner) => match const_eval(inner)? {
            #[allow(clippy::cast_precision_loss)]
            Value::Int(v) => Some(Value::Float(v as f64)),
            _ => None,
        },
        TExprKind::Unary(op, inner) => {
            let v = const_eval(inner)?;
            Some(match (op, v) {
                (UnOp::NegInt, Value::Int(v)) => Value::Int(v.wrapping_neg()),
                (UnOp::NegFloat, Value::Float(v)) => Value::Float(-v),
                (UnOp::NegVec2, Value::Vec2(v)) => Value::Vec2(-v),
                (UnOp::NegVec3, Value::Vec3(v)) => Value::Vec3(-v),
                (UnOp::Not, Value::Bool(b)) => Value::Bool(!b),
                _ => return None,
            })
        }
        TExprKind::Binary(op, a, b) => const_binop(*op, &const_eval(a)?, &const_eval(b)?),
        TExprKind::CallBuiltin(b, args) if b.is_pure() => {
            let vals: Option<Vec<Value>> = args.iter().map(const_eval).collect();
            let mut rng = crate::rng::Rng::new(0);
            builtins::exec(*b, &vals?, &mut rng, &mut crate::meter::Meter::unlimited()).ok()
        }
        TExprKind::NewStruct(_, fields) => {
            // Struct values are only built from constants when the type is
            // known; the type travels with the expression.
            let Type::Struct(ty) = &e.ty else {
                return None;
            };
            let fields: Option<Vec<Value>> = fields.iter().map(const_eval).collect();
            let fields = fields?;
            if fields
                .iter()
                .any(|v| matches!(v, Value::Array(_) | Value::Map(_)))
            {
                return None;
            }
            Some(Value::Struct(crate::value::StructValue::new(ty, &fields)))
        }
        TExprKind::NewVariant(_, tag, payload) => {
            let Type::Enum(ty) = &e.ty else {
                return None;
            };
            let tag = *tag;
            let payload: Option<Vec<Value>> = payload.iter().map(const_eval).collect();
            let payload = payload?;
            if payload
                .iter()
                .any(|v| matches!(v, Value::Array(_) | Value::Map(_)))
            {
                return None;
            }
            Some(ty.make(tag, &payload))
        }
        TExprKind::Field(obj, idx) => match const_eval(obj)? {
            Value::Struct(s) => s.fields.get(usize::from(*idx)).cloned(),
            _ => None,
        },
        TExprKind::Format(parts) => {
            let mut out = String::new();
            for p in parts {
                match const_eval(p)? {
                    Value::Str(s) => out.push_str(&s),
                    _ => return None,
                }
            }
            builtins::make_str(out).ok()
        }
        _ => None,
    }
}

#[allow(clippy::cast_possible_truncation)]
fn const_binop(op: BinOp, a: &Value, b: &Value) -> Option<Value> {
    use Value as V;
    Some(match (op, a, b) {
        (BinOp::AddInt, V::Int(x), V::Int(y)) => V::Int(x.wrapping_add(*y)),
        (BinOp::SubInt, V::Int(x), V::Int(y)) => V::Int(x.wrapping_sub(*y)),
        (BinOp::MulInt, V::Int(x), V::Int(y)) => V::Int(x.wrapping_mul(*y)),
        (BinOp::DivInt, V::Int(x), V::Int(y)) if *y != 0 => V::Int(x.wrapping_div(*y)),
        (BinOp::RemInt, V::Int(x), V::Int(y)) if *y != 0 => V::Int(x.wrapping_rem(*y)),
        (BinOp::BitAndInt, V::Int(x), V::Int(y)) => V::Int(x & y),
        (BinOp::BitOrInt, V::Int(x), V::Int(y)) => V::Int(x | y),
        (BinOp::BitXorInt, V::Int(x), V::Int(y)) => V::Int(x ^ y),
        // Out-of-range shift counts are not folded: they fail at run time.
        (BinOp::ShlInt, V::Int(x), V::Int(y)) if (0..64).contains(y) => V::Int(x << y),
        (BinOp::ShrInt, V::Int(x), V::Int(y)) if (0..64).contains(y) => V::Int(x >> y),
        (BinOp::AddFloat, V::Float(x), V::Float(y)) => V::Float(x + y),
        (BinOp::SubFloat, V::Float(x), V::Float(y)) => V::Float(x - y),
        (BinOp::MulFloat, V::Float(x), V::Float(y)) => V::Float(x * y),
        (BinOp::DivFloat, V::Float(x), V::Float(y)) => V::Float(x / y),
        (BinOp::RemFloat, V::Float(x), V::Float(y)) => V::Float(x % y),
        (BinOp::AddVec2, V::Vec2(x), V::Vec2(y)) => V::Vec2(*x + *y),
        (BinOp::SubVec2, V::Vec2(x), V::Vec2(y)) => V::Vec2(*x - *y),
        (BinOp::MulVec2, V::Vec2(x), V::Vec2(y)) => V::Vec2(*x * *y),
        (BinOp::DivVec2, V::Vec2(x), V::Vec2(y)) => V::Vec2(*x / *y),
        (BinOp::MulVec2Float, V::Vec2(x), V::Float(y)) => V::Vec2(*x * (*y as f32)),
        (BinOp::MulFloatVec2, V::Float(x), V::Vec2(y)) => V::Vec2((*x as f32) * *y),
        (BinOp::DivVec2Float, V::Vec2(x), V::Float(y)) => V::Vec2(*x / (*y as f32)),
        (BinOp::AddVec3, V::Vec3(x), V::Vec3(y)) => V::Vec3(*x + *y),
        (BinOp::SubVec3, V::Vec3(x), V::Vec3(y)) => V::Vec3(*x - *y),
        (BinOp::MulVec3, V::Vec3(x), V::Vec3(y)) => V::Vec3(*x * *y),
        (BinOp::DivVec3, V::Vec3(x), V::Vec3(y)) => V::Vec3(*x / *y),
        (BinOp::MulVec3Float, V::Vec3(x), V::Float(y)) => V::Vec3(*x * (*y as f32)),
        (BinOp::MulFloatVec3, V::Float(x), V::Vec3(y)) => V::Vec3((*x as f32) * *y),
        (BinOp::DivVec3Float, V::Vec3(x), V::Float(y)) => V::Vec3(*x / (*y as f32)),
        (BinOp::MulQuat, V::Quat(x), V::Quat(y)) => V::Quat(*x * *y),
        (BinOp::MulQuatVec3, V::Quat(x), V::Vec3(y)) => V::Vec3(*x * *y),
        (BinOp::Concat, V::Str(x), V::Str(y)) => {
            return builtins::make_str(format!("{x}{y}")).ok();
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(v: Value, ty: Type) -> TExpr {
        TExpr {
            kind: TExprKind::Const(v),
            ty,
            span: Span::default(),
        }
    }

    fn bin(op: BinOp, a: TExpr, b: TExpr, ty: Type) -> TExpr {
        TExpr {
            kind: TExprKind::Binary(op, Box::new(a), Box::new(b)),
            ty,
            span: Span::default(),
        }
    }

    #[test]
    fn operator_specialization_table() {
        use BinaryOp as O;
        assert_eq!(
            binop_types(O::Add, &Type::Int, &Type::Float),
            Some((BinOp::AddFloat, Type::Float, Type::Float, Type::Float))
        );
        assert_eq!(
            binop_types(O::Mul, &Type::Float, &Type::Vec3),
            Some((BinOp::MulFloatVec3, Type::Vec3, Type::Float, Type::Vec3))
        );
        assert_eq!(
            binop_types(O::Mul, &Type::Quat, &Type::Vec3),
            Some((BinOp::MulQuatVec3, Type::Vec3, Type::Quat, Type::Vec3))
        );
        assert_eq!(
            binop_types(O::Gt, &Type::Int, &Type::Int).map(|r| r.0),
            Some(BinOp::GtInt)
        );
        assert_eq!(
            binop_types(O::Eq, &Type::Entity, &Type::Entity).map(|r| r.0),
            Some(BinOp::Eq)
        );
        assert_eq!(binop_types(O::Lt, &Type::Str, &Type::Str), None);
        assert_eq!(binop_types(O::Rem, &Type::Vec3, &Type::Vec3), None);
        assert_eq!(binop_types(O::Div, &Type::Float, &Type::Vec2), None);
        assert_eq!(binop_types(O::Add, &Type::Quat, &Type::Quat), None);
        assert_eq!(binop_types(O::And, &Type::Bool, &Type::Bool), None);
        assert_eq!(
            binop_types(O::Eq, &Type::array(Type::Int), &Type::array(Type::Int)),
            None
        );
    }

    #[test]
    fn constant_evaluation() {
        let two = || lit(Value::Int(2), Type::Int);
        let e = bin(
            BinOp::MulInt,
            two(),
            lit(Value::Int(21), Type::Int),
            Type::Int,
        );
        assert_eq!(const_eval(&e), Some(Value::Int(42)));
        let e = bin(
            BinOp::DivInt,
            two(),
            lit(Value::Int(0), Type::Int),
            Type::Int,
        );
        assert_eq!(const_eval(&e), None, "division by zero is not constant");
        let e = TExpr {
            kind: TExprKind::IntToFloat(Box::new(two())),
            ty: Type::Float,
            span: Span::default(),
        };
        assert_eq!(const_eval(&e), Some(Value::Float(2.0)));
        let e = TExpr {
            kind: TExprKind::Array(vec![two()]),
            ty: Type::array(Type::Int),
            span: Span::default(),
        };
        assert_eq!(const_eval(&e), None, "arrays are never constant");
        let call = |b| TExpr {
            kind: TExprKind::CallBuiltin(b, vec![]),
            ty: Type::Float,
            span: Span::default(),
        };
        assert_eq!(const_eval(&call(Builtin::Random)), None);
        let e = TExpr {
            kind: TExprKind::CallBuiltin(
                Builtin::Vec3New,
                vec![
                    lit(Value::Float(1.0), Type::Float),
                    lit(Value::Float(2.0), Type::Float),
                    lit(Value::Float(3.0), Type::Float),
                ],
            ),
            ty: Type::Vec3,
            span: Span::default(),
        };
        assert_eq!(
            const_eval(&e),
            Some(Value::Vec3(glam::Vec3::new(1.0, 2.0, 3.0)))
        );
        let e = bin(
            BinOp::Concat,
            lit(Value::str("a"), Type::Str),
            lit(Value::str("b"), Type::Str),
            Type::Str,
        );
        assert_eq!(const_eval(&e), Some(Value::str("ab")));
        let e = TExpr {
            kind: TExprKind::Global(0),
            ty: Type::Int,
            span: Span::default(),
        };
        assert_eq!(const_eval(&e), None);
    }
}
