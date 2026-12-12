//! Generic functions and structs: `fn max_of<T>(items: [T]) -> T`,
//! `struct Stack<T> { items: [T] }`.
//!
//! Generics are *monomorphised*: every distinct list of type arguments
//! gets its own copy of the function (or struct and methods), checked in
//! the scope of the file that declares the generic with each type
//! parameter replaced by its argument. The instantiation is an ordinary
//! function or struct type afterwards, so bytecode, the interpreter, the
//! JIT and the ahead-of-time C backend need no support of their own, and
//! a generic is exactly as fast as the hand-written copy it replaces.
//!
//! Type parameters are unconstrained, like C++ templates: the body of
//! `max_of<T>` may use `<` on `T`, and an instantiation at a type without
//! `<` is an error reported in the generic's body with a note naming the
//! instantiation and where it was required. Errors that do not depend on
//! the type parameters (a misspelt variable, a missing `return`) are
//! reported even for generics nobody instantiates: after the program is
//! built, each generic is checked once more with *opaque* stand-in types
//! (empty structs named after its parameters), keeping only the
//! diagnostics that do not mention a parameter. That pass also records
//! the symbols of generic bodies for the editor and language server; the
//! code it produces is thrown away.
//!
//! Type arguments of a call are inferred from its arguments by matching
//! each parameter's written type against the argument's type (lambdas
//! last, so `map(xs, fn(x) => x * 2)` knows `x` from `xs`), or written
//! explicitly: `max_of<float>([])`. A generic struct literal takes its
//! arguments from the written type (`Stack<int> { items: [] }`) or from
//! the expected type (`var s: Stack<int> = Stack { items: [] }`).

use super::coroutine::{NoWait, NoWaitFn};
use super::decl::MAX_TYPE_DEPTH;
use super::{Checker, FuncSig, PendingFn};
use crate::ast::{FnDecl, Ident, StructDecl, TypeExpr, TypeExprKind};
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use crate::tir::{TExpr, TExprKind, TFunction};
use crate::types::{FuncType, StructType, Type};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

/// Most distinct instantiations of one generic function or struct: more
/// almost always means a generic that instantiates itself at ever larger
/// types (`f<T>` calling `f<[T]>`).
pub(super) const MAX_INSTANTIATIONS: usize = 64;

/// The module of the opaque stand-in types of the template pass (never a
/// file path, so they cannot equal a real type), followed by which
/// generic they belong to (so two generics' `T`s differ too).
pub(super) const OPAQUE_MODULE: &str = "<type parameter>";

/// A generic function declaration and its instantiations.
#[derive(Debug)]
pub(super) struct GenericFn {
    unit: usize,
    decl: Rc<FnDecl>,
    /// Type arguments → function index.
    insts: Vec<(Vec<Type>, u32)>,
}

/// A generic struct declaration and its instantiations.
#[derive(Debug)]
pub(super) struct GenericStruct {
    unit: usize,
    decl: Rc<StructDecl>,
    /// Type arguments → the instantiated type (`None` while it is being
    /// built, or when building it failed).
    insts: Vec<(Vec<Type>, Option<Rc<StructType>>)>,
}

/// A function body waiting to be checked for one instantiation.
#[derive(Debug)]
pub(super) struct Instantiation {
    unit: usize,
    decl: Rc<FnDecl>,
    func: u32,
    subst: HashMap<String, Type>,
    /// `Some((receiver, mutating))` for methods of a generic struct.
    method: Option<(Type, bool)>,
    /// `max_of<int>`, for notes on errors.
    label: String,
    /// Where it was first required: unit and span.
    site: Option<(usize, Span)>,
    /// Record symbols while checking it (only the template pass does).
    record: bool,
}

/// The generic declarations of a program and the instantiation work list.
#[derive(Debug, Default)]
pub(super) struct Generics {
    fns: Vec<GenericFn>,
    structs: Vec<GenericStruct>,
    queue: VecDeque<Instantiation>,
    /// Instantiated struct type (by address) → its generic and arguments.
    struct_of: HashMap<usize, (usize, Vec<Type>)>,
    /// Running the template pass.
    templates: bool,
    /// Instantiating a generic's template itself (not one it uses): its
    /// bodies record symbols.
    template_top: bool,
    /// Names of all type parameters (diagnostics of the template pass that
    /// mention one are dropped).
    param_names: Vec<String>,
    /// The "not known yet" type in the expected type of a lambda argument
    /// whose result type is still being inferred.
    hole: Option<Rc<StructType>>,
    /// While checking the body of a script function of a module (see
    /// `prelude.rs`): where in the user's code it was required, which is
    /// also where whatever it instantiates in turn was required.
    prelude_site: Option<(usize, Span)>,
}

fn type_list(types: &[Type]) -> String {
    types
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Does `msg` mention one of `names` inside a backquoted part?
fn mentions_param(msg: &str, names: &[String]) -> bool {
    msg.split('`').skip(1).step_by(2).any(|quoted| {
        quoted
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|word| names.iter().any(|n| n == word))
    })
}

/// The type parameters named in `t` that `bound` does not bind yet.
fn mentions_unbound(t: &TypeExpr, params: &[Ident], bound: &[Option<Type>]) -> bool {
    match &t.kind {
        TypeExprKind::Named(n) => params
            .iter()
            .position(|p| p.name == *n)
            .is_some_and(|k| bound[k].is_none()),
        TypeExprKind::Qualified(_) => false,
        TypeExprKind::Applied { args, .. } => {
            args.iter().any(|a| mentions_unbound(a, params, bound))
        }
        TypeExprKind::Array(e) => mentions_unbound(e, params, bound),
        TypeExprKind::Map(k, v) => {
            mentions_unbound(k, params, bound) || mentions_unbound(v, params, bound)
        }
        TypeExprKind::Func { params: ps, ret } => {
            ps.iter().any(|p| mentions_unbound(p, params, bound))
                || ret
                    .as_ref()
                    .is_some_and(|r| mentions_unbound(r, params, bound))
        }
    }
}

/// A type-parameter binding that disagrees with an argument.
struct Conflict {
    param: String,
    old: Type,
    new: Type,
}

impl<C> Checker<'_, C> {
    // ------------------------------------------------------------------
    // Declarations
    // ------------------------------------------------------------------

    /// Checks the type parameter list of a generic declaration.
    fn check_type_params(&mut self, params: &[Ident]) -> bool {
        let mut ok = true;
        for p in params {
            if Type::from_name(&p.name).is_some() {
                self.error(
                    format!(
                        "`{}` is a built-in type and cannot be a type parameter",
                        p.name
                    ),
                    p.span,
                );
                ok = false;
            }
            if !self.generics.param_names.contains(&p.name) {
                self.generics.param_names.push(p.name.clone());
            }
        }
        ok
    }

    /// Registers a generic struct of the current unit (built per
    /// instantiation).
    pub(super) fn declare_generic_struct(&mut self, d: &StructDecl) {
        let name = &d.name.name;
        if self.unit().generic_types.contains_key(name) {
            self.error(format!("duplicate type `{name}`"), d.name.span);
            return;
        }
        if !self.check_type_params(&d.type_params) {
            return;
        }
        for m in &d.methods {
            self.deny_method_type_params(&m.func);
        }
        let id = self.generics.structs.len();
        self.generics.structs.push(GenericStruct {
            unit: self.cur,
            decl: Rc::new(d.clone()),
            insts: Vec::new(),
        });
        let cur = self.cur;
        self.units[cur].generic_types.insert(name.clone(), id);
    }

    /// Methods take the type parameters of their struct; their own are
    /// not supported.
    pub(super) fn deny_method_type_params(&mut self, f: &FnDecl) {
        if let Some(first) = f.type_params.first() {
            self.push_diag(
                Diagnostic::error("methods cannot have type parameters of their own", first.span)
                    .with_note("help: declare them on the struct (`struct Stack<T> { ... }`) or make this a generic function outside it"),
            );
        }
    }

    /// Registers a generic function of the current unit.
    pub(super) fn declare_generic_fn(&mut self, f: &FnDecl) {
        let name = &f.name.name;
        let mut ok = self.check_type_params(&f.type_params);
        if f.public {
            self.push_diag(
                Diagnostic::error("a `pub fn` cannot be generic", f.name.span).with_note(
                    "other scripts call `pub fn`s through handles, compiled separately; keep the generic function private and call it from a `pub fn` with concrete types",
                ),
            );
            ok = false;
        }
        if self.is_root() && self.reg.hook_decl(name).is_some() {
            self.error(
                format!("the engine hook `{name}` cannot be generic"),
                f.name.span,
            );
            ok = false;
        }
        if super::builtins::BUILTIN_FUNCTIONS.contains(&name.as_str()) {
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
        } else if self.unit().generic_fns.contains_key(name) || self.unit().funcs.contains_key(name)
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
        if !ok {
            return;
        }
        let id = self.generics.fns.len();
        self.generics.fns.push(GenericFn {
            unit: self.cur,
            decl: Rc::new(f.clone()),
            insts: Vec::new(),
        });
        let cur = self.cur;
        self.units[cur].generic_fns.insert(name.clone(), id);
    }

    /// How completion shows generic function `id`: `<T>(items, keep)`.
    pub(super) fn generic_fn_detail(&self, id: usize) -> String {
        let d = &self.generics.fns[id].decl;
        let tps: Vec<&str> = d.type_params.iter().map(|p| p.name.as_str()).collect();
        let ps: Vec<&str> = d.params.iter().map(|p| p.name.name.as_str()).collect();
        format!("<{}>({})", tps.join(", "), ps.join(", "))
    }

    /// The generic function a call with `argc` arguments names (`f` or
    /// `module.f`). Script functions of modules may be overloaded on their
    /// parameter count; a call with another count gets the first of them
    /// (and its arity error).
    pub(super) fn generic_fn_in(&self, unit: usize, name: &str, argc: usize) -> Option<usize> {
        let u = &self.units[unit];
        if u.prelude {
            u.generic_fns
                .get(&super::prelude::overload_key(name, argc))
                .or_else(|| u.generic_fns.get(name))
                .copied()
        } else {
            u.generic_fns.get(name).copied()
        }
    }

    /// Registers function `decl` of the script-function unit `unit` (a
    /// generic function, possibly without type parameters, instantiated
    /// only when called).
    pub(super) fn add_prelude_fn(&mut self, unit: usize, decl: Rc<FnDecl>) {
        let id = self.generics.fns.len();
        let name = decl.name.name.clone();
        let key = super::prelude::overload_key(&name, decl.params.len());
        self.generics.fns.push(GenericFn {
            unit,
            decl,
            insts: Vec::new(),
        });
        let fns = &mut self.units[unit].generic_fns;
        fns.insert(key, id);
        fns.entry(name).or_insert(id);
    }

    /// The declaration of generic function `id`.
    pub(super) fn generic_fn_decl(&self, id: usize) -> Rc<FnDecl> {
        Rc::clone(&self.generics.fns[id].decl)
    }

    /// The generic struct `t` (the `base` of an `Applied` type, or a struct
    /// literal's path) names, if any.
    pub(super) fn generic_struct_named(&mut self, path: &[Ident]) -> Option<usize> {
        match path {
            [name] => self.unit().generic_types.get(&name.name).copied(),
            [module, name] => {
                let &u = self.unit().imports.get(&module.name)?;
                self.units[u].generic_types.get(&name.name).copied()
            }
            _ => None,
        }
    }

    /// The generic struct and arguments `ty` was instantiated from.
    fn generic_of(&self, ty: &Type) -> Option<&(usize, Vec<Type>)> {
        let Type::Struct(s) = ty else { return None };
        self.generics.struct_of.get(&Rc::as_ptr(s).addr())
    }

    /// Does this instantiation record symbols (only a template itself)?
    fn records(&self) -> bool {
        self.generics.templates && self.generics.template_top
    }

    // ------------------------------------------------------------------
    // Scopes
    // ------------------------------------------------------------------

    /// Runs `f` with `unit` as the current namespace and `subst` as the
    /// type parameters in scope, collecting the diagnostics it reports
    /// instead of keeping them. Symbols are recorded only if `record`.
    fn in_generic_scope<R>(
        &mut self,
        unit: usize,
        subst: HashMap<String, Type>,
        record: bool,
        f: impl FnOnce(&mut Self) -> R,
    ) -> (R, Vec<Diagnostic>) {
        let before = self.diags.len();
        let cur = std::mem::replace(&mut self.cur, unit);
        let saved_subst = std::mem::replace(&mut self.subst, subst);
        // Types still pending belong to the unit being declared.
        let pending = (unit != cur).then(|| std::mem::take(&mut self.pending_types));
        let symbols = if record { None } else { self.symbols.take() };
        let r = f(self);
        if symbols.is_some() {
            self.symbols = symbols;
        }
        if let Some(pending) = pending {
            self.pending_types = pending;
        }
        self.subst = saved_subst;
        self.cur = cur;
        let diags = self.diags.split_off(before.min(self.diags.len()));
        (r, diags)
    }

    /// Reports the errors that resolving an instantiation's signature or
    /// fields produced, at the place that required it.
    fn report_instance_errors(&mut self, what: &str, diags: Vec<Diagnostic>, span: Span) -> bool {
        if self.generics.templates {
            // Kept or dropped by `keep_template_diags`.
            self.diags.extend(diags);
            return true;
        }
        let errors: Vec<Diagnostic> = diags.into_iter().filter(Diagnostic::is_error).collect();
        let Some(first) = errors.first() else {
            return true;
        };
        let mut d = Diagnostic::error(
            format!("`{what}` is not a valid type: {}", first.message),
            span,
        );
        for e in errors.iter().skip(1) {
            d = d.with_note(e.message.clone());
        }
        self.push_diag(d);
        false
    }

    // ------------------------------------------------------------------
    // Structs
    // ------------------------------------------------------------------

    /// The struct type of generic struct `id` at `args`, built (with its
    /// methods declared and queued for checking) on first use.
    pub(super) fn instantiate_struct(
        &mut self,
        id: usize,
        args: Vec<Type>,
        span: Span,
    ) -> Option<Rc<StructType>> {
        let g = &self.generics.structs[id];
        let (unit, decl) = (g.unit, Rc::clone(&g.decl));
        let label = format!("{}<{}>", decl.name.name, type_list(&args));
        if args.len() != decl.type_params.len() {
            self.error(
                format!(
                    "`{}` takes {} type argument{}, found {}",
                    decl.name.name,
                    decl.type_params.len(),
                    if decl.type_params.len() == 1 { "" } else { "s" },
                    args.len()
                ),
                span,
            );
            return None;
        }
        let existing = g
            .insts
            .iter()
            .find(|(a, _)| *a == args)
            .map(|(_, st)| st.clone());
        let count = g.insts.len();
        if let Some(st) = existing {
            if st.is_none() {
                self.push_diag(
                    Diagnostic::error(
                        format!("recursive type `{label}`: a type cannot contain itself (directly or through arrays, maps or other types)"),
                        span,
                    )
                    .with_note("help: store an index into an array (or an entity handle) instead of the value itself"),
                );
            }
            return st;
        }
        if count >= MAX_INSTANTIATIONS || self.building.len() >= MAX_TYPE_DEPTH as usize {
            self.error(
                format!("too many instantiations of `{}` (building `{label}`); does it use itself with ever larger type arguments?", decl.name.name),
                span,
            );
            return None;
        }
        self.generics.structs[id].insts.push((args.clone(), None));
        let slot = self.generics.structs[id].insts.len() - 1;
        let subst: HashMap<String, Type> = decl
            .type_params
            .iter()
            .map(|p| p.name.clone())
            .zip(args.iter().cloned())
            .collect();
        self.building.push(label.clone());
        let record = self.records();
        let (st, diags) = self.in_generic_scope(unit, subst.clone(), record, |c| {
            c.build_struct_named(&decl, label.clone())
        });
        self.building.pop();
        let valid = self.report_instance_errors(&label, diags, span);
        let depth = crate::types::type_depth(&Type::Struct(Rc::clone(&st)));
        if depth > MAX_TYPE_DEPTH {
            self.error(
                format!(
                    "type `{label}` is nested too deeply ({depth} levels; the limit is {MAX_TYPE_DEPTH})"
                ),
                span,
            );
            return None;
        }
        if !valid {
            return None;
        }
        self.generics.structs[id].insts[slot].1 = Some(Rc::clone(&st));
        self.generics
            .struct_of
            .insert(Rc::as_ptr(&st).addr(), (id, args));
        let ty = Type::Struct(Rc::clone(&st));
        if record {
            self.sym_generic_struct_decl(unit, &decl, &st);
        }
        // Methods: declared now (calls may follow at once), bodies queued.
        let key = Rc::as_ptr(&st).addr();
        for m in &decl.methods {
            if !m.func.type_params.is_empty() {
                continue;
            }
            let recv = (ty.clone(), m.mutating);
            let ((sig, declared), _) = self.in_generic_scope(unit, subst.clone(), record, |c| {
                c.declare_fn(&m.func, Some(&recv))
            });
            if declared && !decl.fields.iter().any(|f| f.name.name == m.func.name.name) {
                self.methods.entry(key).or_default().insert(
                    m.func.name.name.clone(),
                    super::MethodSym {
                        func: sig,
                        mutating: m.mutating,
                    },
                );
            }
            self.generics.queue.push_back(Instantiation {
                unit,
                decl: Rc::new(m.func.clone()),
                func: sig,
                subst: subst.clone(),
                method: Some(recv),
                label: format!("{label}.{}", m.func.name.name),
                site: Some((self.cur, span)),
                record,
            });
        }
        Some(st)
    }

    /// Resolves `Name<args>` / `module.Name<args>` written as a type.
    pub(super) fn resolve_applied(&mut self, base: &TypeExpr, args: &[TypeExpr]) -> Option<Type> {
        let path: Vec<Ident> = match &base.kind {
            TypeExprKind::Named(n) => vec![Ident {
                name: n.clone(),
                span: base.span,
            }],
            TypeExprKind::Qualified(q) => vec![q.0.clone(), q.1.clone()],
            _ => {
                self.error("expected a generic type name before `<`", base.span);
                return None;
            }
        };
        let mut targs = Vec::with_capacity(args.len());
        for a in args {
            targs.push(self.resolve_value_type(a));
        }
        let Some(id) = self.generic_struct_named(&path) else {
            // Not generic: say what it is.
            let shown = path
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>()
                .join(".");
            let _ = self.resolve_type(base);
            self.error(format!("`{shown}` is not a generic type"), base.span);
            return None;
        };
        if let [module, _] = path.as_slice()
            && let Some(&u) = self.unit().imports.get(&module.name)
        {
            self.sym_module_use(u, module.span);
        }
        let targs: Vec<Type> = targs.into_iter().collect::<Option<_>>()?;
        let st = self.instantiate_struct(id, targs, base.span.to(args.last()?.span))?;
        let ty = Type::Struct(st);
        if let Some(last) = path.last() {
            self.sym_type_use(&ty, last.span);
        }
        Some(ty)
    }

    /// A generic struct named without type arguments where a type is
    /// expected.
    pub(super) fn missing_type_args(&mut self, name: &str, span: Span) {
        let params = self
            .unit()
            .generic_types
            .get(name)
            .map(|&i| {
                self.generics.structs[i]
                    .decl
                    .type_params
                    .iter()
                    .map(|p| p.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        self.push_diag(
            Diagnostic::error(
                format!("`{name}` is generic: write its type arguments"),
                span,
            )
            .with_note(format!(
                "help: for example `{name}<int>` (`{name}<{params}>`)"
            )),
        );
    }

    /// The struct type of a generic struct literal: from its written type
    /// arguments, else from the expected type.
    pub(super) fn generic_struct_lit_type(
        &mut self,
        id: usize,
        path: &[Ident],
        type_args: &[TypeExpr],
        expected: Option<&Type>,
    ) -> Option<Rc<StructType>> {
        let last = path.last()?;
        if !type_args.is_empty() {
            let mut targs = Vec::with_capacity(type_args.len());
            for a in type_args {
                targs.push(self.resolve_value_type(a));
            }
            let targs: Vec<Type> = targs.into_iter().collect::<Option<_>>()?;
            let span = last.span.to(type_args.last()?.span);
            let st = self.instantiate_struct(id, targs, span)?;
            self.sym_type_use(&Type::Struct(Rc::clone(&st)), last.span);
            return Some(st);
        }
        if let Some(exp) = expected
            && let Some((g, _)) = self.generic_of(exp)
            && *g == id
            && let Type::Struct(st) = exp
        {
            let st = Rc::clone(st);
            self.sym_type_use(exp, last.span);
            return Some(st);
        }
        let name = &self.generics.structs[id].decl.name.name;
        let params = self.generics.structs[id]
            .decl
            .type_params
            .iter()
            .map(|p| p.name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let shown = path
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>()
            .join(".");
        self.push_diag(
            Diagnostic::error(
                format!("the type arguments of `{shown}` are not known here"),
                last.span,
            )
            .with_note(format!(
                "help: write them (`{shown}<int> {{ ... }}`; `{name}<{params}>`), or give the variable a type"
            )),
        );
        None
    }

    // ------------------------------------------------------------------
    // Functions
    // ------------------------------------------------------------------

    /// The function index of generic function `id` at `args`, declared
    /// (and its body queued for checking) on first use.
    fn instantiate_fn(&mut self, id: usize, args: Vec<Type>, span: Span) -> Option<u32> {
        let g = &self.generics.fns[id];
        if let Some(&(_, f)) = g.insts.iter().find(|(a, _)| *a == args) {
            return Some(f);
        }
        let (unit, decl) = (g.unit, Rc::clone(&g.decl));
        let label = if decl.type_params.is_empty() {
            decl.name.name.clone()
        } else {
            format!("{}<{}>", decl.name.name, type_list(&args))
        };
        if g.insts.len() >= MAX_INSTANTIATIONS {
            self.error(
                format!("too many instantiations of `{}` (now `{label}`); does it call itself with ever larger type arguments?", decl.name.name),
                span,
            );
            return None;
        }
        let subst: HashMap<String, Type> = decl
            .type_params
            .iter()
            .map(|p| p.name.clone())
            .zip(args.iter().cloned())
            .collect();
        let record = self.records();
        let ((params, ret), diags) = self.in_generic_scope(unit, subst.clone(), record, |c| {
            let params: Vec<Option<Type>> = decl
                .params
                .iter()
                .map(|p| c.resolve_value_type(&p.ty))
                .collect();
            let ret = match &decl.ret {
                Some(t) => c.resolve_type(t),
                None => Some(Type::Unit),
            };
            (params, ret)
        });
        if !self.report_instance_errors(&label, diags, span) {
            return None;
        }
        let func = u32::try_from(self.funcs.len()).unwrap_or(u32::MAX);
        let prefix = self.units[unit].prefix.clone();
        self.funcs.push(FuncSig {
            params,
            ret: ret.unwrap_or(Type::Unit),
            name: format!("{prefix}{label}"),
        });
        self.generics.fns[id].insts.push((args, func));
        self.generics.queue.push_back(Instantiation {
            unit,
            decl,
            func,
            subst,
            method: None,
            label,
            site: if self.units[self.cur].prelude {
                self.generics.prelude_site
            } else {
                Some((self.cur, span))
            },
            record: self.records(),
        });
        Some(func)
    }

    /// Matches parameter type `pattern` (written in the generic's file)
    /// against an argument's type, binding type parameters.
    fn unify(
        &self,
        pattern: &TypeExpr,
        actual: &Type,
        params: &[Ident],
        bound: &mut [Option<Type>],
    ) -> Result<(), Conflict> {
        if self.is_hole(actual) {
            return Ok(());
        }
        match (&pattern.kind, actual) {
            (TypeExprKind::Named(n), _) => {
                let Some(k) = params.iter().position(|p| p.name == *n) else {
                    return Ok(());
                };
                match &bound[k] {
                    None => bound[k] = Some(actual.clone()),
                    Some(old) if old == actual => {}
                    // Integers widen to floats, as for ordinary arguments.
                    Some(Type::Int) if *actual == Type::Float => bound[k] = Some(Type::Float),
                    Some(Type::Float) if *actual == Type::Int => {}
                    Some(old) => {
                        return Err(Conflict {
                            param: n.clone(),
                            old: old.clone(),
                            new: actual.clone(),
                        });
                    }
                }
                Ok(())
            }
            (TypeExprKind::Array(p), Type::Array(e)) => self.unify(p, e, params, bound),
            (TypeExprKind::Map(pk, pv), Type::Map(kv)) => {
                self.unify(pk, &kv.0, params, bound)?;
                self.unify(pv, &kv.1, params, bound)
            }
            (TypeExprKind::Func { params: ps, ret }, Type::Func(ft)) => {
                for (p, a) in ps.iter().zip(&ft.params) {
                    self.unify(p, a, params, bound)?;
                }
                match ret {
                    Some(r) => self.unify(r, &ft.ret, params, bound),
                    None => Ok(()),
                }
            }
            (TypeExprKind::Applied { args, .. }, Type::Struct(_)) => {
                if let Some((_, sargs)) = self.generic_of(actual) {
                    let sargs = sargs.clone();
                    for (p, a) in args.iter().zip(&sargs) {
                        self.unify(p, a, params, bound)?;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The "not known yet" type of [`Generics::hole`].
    fn hole(&mut self) -> Type {
        let h = self.generics.hole.get_or_insert_with(|| {
            Rc::new(StructType::new(
                "?".into(),
                format!("{OPAQUE_MODULE}?"),
                Vec::new(),
            ))
        });
        Type::Struct(Rc::clone(h))
    }

    /// Is `ty` (or a type inside it) still being inferred?
    pub(super) fn is_hole(&self, ty: &Type) -> bool {
        let Some(h) = &self.generics.hole else {
            return false;
        };
        fn has(ty: &Type, h: &Rc<StructType>) -> bool {
            match ty {
                Type::Struct(s) => Rc::ptr_eq(s, h),
                Type::Array(e) => has(e, h),
                Type::Map(kv) => has(&kv.0, h) || has(&kv.1, h),
                Type::Func(f) => f.params.iter().any(|p| has(p, h)) || has(&f.ret, h),
                _ => false,
            }
        }
        has(ty, h)
    }

    /// The expected type of an argument whose parameter type is `pattern`,
    /// given the type parameters bound so far: the full type when all are
    /// bound; for a function type, its known parts with the others still
    /// open (so a lambda's parameter types come from earlier arguments and
    /// its result type from its body).
    fn expected_arg(
        &mut self,
        unit: usize,
        decl: &Rc<FnDecl>,
        pattern: &TypeExpr,
        bound: &[Option<Type>],
    ) -> Option<Type> {
        let params = &decl.type_params;
        let subst: HashMap<String, Type> = params
            .iter()
            .zip(bound)
            .filter_map(|(p, b)| b.clone().map(|b| (p.name.clone(), b)))
            .collect();
        if !mentions_unbound(pattern, params, bound) {
            let (t, _) = self.in_generic_scope(unit, subst, false, |c| c.resolve_type(pattern));
            return t;
        }
        let TypeExprKind::Func { params: ps, ret } = &pattern.kind else {
            return None;
        };
        let hole = self.hole();
        let mut fps = Vec::with_capacity(ps.len());
        for p in ps {
            if mentions_unbound(p, params, bound) {
                fps.push(hole.clone());
            } else {
                let (t, _) =
                    self.in_generic_scope(unit, subst.clone(), false, |c| c.resolve_type(p));
                fps.push(t?);
            }
        }
        let fret = match ret {
            Some(r) if mentions_unbound(r, params, bound) => hole,
            Some(r) => {
                self.in_generic_scope(unit, subst, false, |c| c.resolve_type(r))
                    .0?
            }
            None => Type::Unit,
        };
        Some(Type::Func(Rc::new(FuncType::new(fps, fret))))
    }

    /// A call of generic function `id`: infers (or takes) its type
    /// arguments, instantiates it and checks the arguments.
    ///
    /// `receiver` is the already checked first argument of a method-style
    /// call of a module's script function (`items.map(f)` calls
    /// `array.map(items, f)`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_generic_fn(
        &mut self,
        id: usize,
        shown: &str,
        type_args: &[TypeExpr],
        receiver: Option<TExpr>,
        args: &[crate::ast::Expr],
        name_span: Span,
        span: Span,
    ) -> TExpr {
        let (unit, decl) = {
            let g = &self.generics.fns[id];
            (g.unit, Rc::clone(&g.decl))
        };
        if self.units[unit].prelude {
            self.sym_prelude_fn_use(id, shown, name_span);
        } else {
            self.sym_generic_fn_use(unit, &decl.name.name, name_span);
        }
        if self.const_context {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return self.const_call_error(shown, span);
        }
        let offset = usize::from(receiver.is_some());
        let tps = &decl.type_params;
        let mut bound: Vec<Option<Type>> = vec![None; tps.len()];
        let mut ok = true;
        if !type_args.is_empty() {
            if type_args.len() == tps.len() {
                for (k, a) in type_args.iter().enumerate() {
                    match self.resolve_value_type(a) {
                        Some(t) => bound[k] = Some(t),
                        None => ok = false,
                    }
                }
            } else {
                self.error(
                    format!(
                        "`{shown}` takes {} type argument{}, found {}",
                        tps.len(),
                        if tps.len() == 1 { "" } else { "s" },
                        type_args.len()
                    ),
                    type_args[0].span,
                );
                ok = false;
            }
        }
        let explicit = !type_args.is_empty();
        let mut checked: Vec<Option<TExpr>> = vec![None; args.len() + offset];
        if let Some(r) = receiver {
            if let Some(param) = decl.params.first()
                && !explicit
                && let Err(c) = self.unify(&param.ty, &r.ty, tps, &mut bound)
            {
                self.error(
                    format!(
                        "`{}` cannot be both `{}` and `{}` in this call of `{shown}`",
                        c.param, c.old, c.new
                    ),
                    r.span,
                );
                ok = false;
            }
            checked[0] = Some(r);
        }
        // Lambdas last: their parameter types come from the other arguments.
        let order: Vec<usize> = (0..args.len())
            .filter(|&i| !matches!(args[i].kind, crate::ast::ExprKind::Lambda(_)))
            .chain(
                (0..args.len())
                    .filter(|&i| matches!(args[i].kind, crate::ast::ExprKind::Lambda(_))),
            )
            .collect();
        for i in order {
            let a = &args[i];
            let Some(param) = decl.params.get(i + offset) else {
                checked[i + offset] = Some(self.check_expr(a, None));
                continue;
            };
            let expected = self.expected_arg(unit, &decl, &param.ty, &bound);
            let t = self.check_expr(a, expected.as_ref());
            if !t.is_error()
                && !explicit
                && let Err(c) = self.unify(&param.ty, &t.ty, tps, &mut bound)
            {
                self.push_diag(
                    Diagnostic::error(
                        format!(
                            "`{}` cannot be both `{}` and `{}` in this call of `{shown}`",
                            c.param, c.old, c.new
                        ),
                        a.span,
                    )
                    .with_note(format!(
                        "help: convert the argument, or write the type arguments: `{shown}<{}>(...)`",
                        c.old
                    )),
                );
                ok = false;
            }
            checked[i + offset] = Some(t);
        }
        if args.len() + offset != decl.params.len() {
            let want = decl.params.len().saturating_sub(offset);
            self.error(
                format!(
                    "{} `{shown}` expects {want} argument{}, found {}",
                    if offset == 0 { "function" } else { "method" },
                    if want == 1 { "" } else { "s" },
                    args.len()
                ),
                span,
            );
            return TExpr::error(span);
        }
        let checked: Vec<TExpr> = checked.into_iter().flatten().collect();
        if !ok || checked.iter().any(TExpr::is_error) {
            return TExpr::error(span);
        }
        let missing: Vec<&str> = tps
            .iter()
            .zip(&bound)
            .filter(|(_, b)| b.is_none())
            .map(|(p, _)| p.name.as_str())
            .collect();
        if !missing.is_empty() {
            let list = tps
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "cannot infer `{}` for this call of `{shown}`",
                        missing.join("`, `")
                    ),
                    name_span,
                )
                .with_note(format!(
                    "help: write the type arguments: `{shown}<{}>(...)` (`{shown}<{list}>`)",
                    bound
                        .iter()
                        .map(|b| b
                            .as_ref()
                            .map_or_else(|| "int".to_string(), ToString::to_string))
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            );
            return TExpr::error(span);
        }
        let targs: Vec<Type> = bound.into_iter().flatten().collect();
        let Some(func) = self.instantiate_fn(id, targs, name_span) else {
            return TExpr::error(span);
        };
        let sig = self.funcs[func as usize].clone();
        if sig.params.iter().any(Option::is_none) {
            return TExpr::error(span);
        }
        let targs: Vec<TExpr> = checked
            .into_iter()
            .zip(sig.params.iter().flatten())
            .map(|(t, p)| self.coerce(t, p))
            .collect();
        if targs.iter().any(TExpr::is_error) {
            return TExpr::error(span);
        }
        TExpr {
            kind: TExprKind::Call(func, targs),
            ty: sig.ret,
            span,
        }
    }

    /// A generic function named where a value is expected.
    pub(super) fn generic_fn_value_error(&mut self, name: &str, span: Span) {
        self.push_diag(
            Diagnostic::error(
                format!("the generic function `{name}` cannot be used as a value"),
                span,
            )
            .with_note(format!(
                "help: wrap a call in a lambda with concrete types: `fn(a: int, b: int) => {name}(a, b)`"
            )),
        );
    }

    // ------------------------------------------------------------------
    // Checking bodies
    // ------------------------------------------------------------------

    /// Checks every queued instantiation body (which may queue more).
    pub(super) fn drain_instantiations(
        &mut self,
        functions: &mut Vec<Option<TFunction>>,
        no_wait: &mut Vec<NoWaitFn>,
    ) {
        let caller = self.cur;
        while let Some(inst) = self.generics.queue.pop_front() {
            self.enter_unit(inst.unit);
            let saved_subst = std::mem::replace(&mut self.subst, inst.subst);
            let symbols = if inst.record {
                None
            } else {
                self.symbols.take()
            };
            let before = self.diags.len();
            let saved_site = std::mem::replace(
                &mut self.generics.prelude_site,
                if self.units[inst.unit].prelude {
                    inst.site
                } else {
                    None
                },
            );
            let pending = PendingFn {
                unit: inst.unit,
                decl: &inst.decl,
                idx: Some(inst.func),
                sig: inst.func,
                method: inst.method.clone(),
            };
            let tf = self.check_fn(&pending);
            if symbols.is_some() {
                self.symbols = symbols;
            }
            self.subst = saved_subst;
            self.generics.prelude_site = saved_site;
            if self.units[inst.unit].prelude {
                if self.generics.templates {
                    // Only the user's generics are checked as templates.
                    self.diags.truncate(before);
                } else {
                    self.prelude_errors(before, &inst.label, inst.site);
                }
            } else {
                self.note_instantiation(before, &inst.label, inst.site);
            }
            if inst.method.is_some() {
                no_wait.push(NoWaitFn {
                    func: inst.func,
                    unit: inst.unit,
                    span: inst.decl.name.span,
                    why: NoWait::Method,
                });
            }
            let slot = inst.func as usize;
            if functions.len() <= slot {
                functions.resize_with(slot + 1, || None);
            }
            functions[slot] = Some(tf);
        }
        self.enter_unit(caller);
    }

    /// Adds "in `max_of<str>`, required at ..." to the errors an
    /// instantiation reported since `before`, and drops diagnostics an
    /// earlier instantiation already reported at the same place.
    fn note_instantiation(&mut self, before: usize, label: &str, site: Option<(usize, Span)>) {
        let new = self.diags.split_off(before.min(self.diags.len()));
        let where_ = site.map(|(u, s)| {
            if u == self.cur {
                format!("line {}", s.line)
            } else {
                format!("{}:{}:{}", self.units[u].path, s.line, s.col)
            }
        });
        for mut d in new {
            if self.generics.templates && mentions_param(&d.message, &self.generics.param_names) {
                continue;
            }
            let dup = self
                .diags
                .iter()
                .any(|e| e.span == d.span && e.message == d.message);
            if dup {
                continue;
            }
            if d.is_error() && !self.generics.templates {
                d = d.with_note(match &where_ {
                    Some(w) => format!("in `{label}`, required at {w}"),
                    None => format!("in `{label}`"),
                });
            }
            self.push_diag(d);
        }
    }

    /// The template pass: checks every generic once with opaque type
    /// parameters, keeping the diagnostics that do not depend on them and
    /// recording symbols. Runs after the program is built; the code it
    /// produces is discarded.
    pub(super) fn check_generic_templates(&mut self) {
        self.generics.templates = true;
        let mut sink: Vec<Option<TFunction>> = Vec::new();
        let mut no_wait = Vec::new();
        let opaque = |params: &[Ident], owner: &str| -> Vec<Type> {
            params
                .iter()
                .map(|p| {
                    Type::Struct(Rc::new(StructType::new(
                        p.name.clone(),
                        format!("{OPAQUE_MODULE}{owner}"),
                        Vec::new(),
                    )))
                })
                .collect()
        };
        for id in 0..self.generics.structs.len() {
            let (unit, decl) = {
                let g = &self.generics.structs[id];
                (g.unit, Rc::clone(&g.decl))
            };
            self.enter_unit(unit);
            let before = self.diags.len();
            let args = opaque(&decl.type_params, &format!("struct {id}"));
            self.generics.template_top = true;
            let _ = self.instantiate_struct(id, args, decl.name.span);
            self.generics.template_top = false;
            self.keep_template_diags(before);
            self.drain_instantiations(&mut sink, &mut no_wait);
        }
        for id in 0..self.generics.fns.len() {
            let (unit, decl) = {
                let g = &self.generics.fns[id];
                (g.unit, Rc::clone(&g.decl))
            };
            if self.units[unit].prelude {
                continue;
            }
            self.enter_unit(unit);
            let before = self.diags.len();
            let args = opaque(&decl.type_params, &format!("fn {id}"));
            self.generics.template_top = true;
            if let Some(func) = self.instantiate_fn(id, args, decl.name.span) {
                let sig = self.funcs[func as usize].clone();
                self.sym_generic_fn_decl(&decl, &sig.params, &sig.ret);
            }
            self.generics.template_top = false;
            self.keep_template_diags(before);
            self.drain_instantiations(&mut sink, &mut no_wait);
        }
        self.generics.templates = false;
        self.enter_unit(0);
    }

    /// Keeps the diagnostics reported since `before` that do not mention a
    /// type parameter and were not reported already.
    fn keep_template_diags(&mut self, before: usize) {
        let new = self.diags.split_off(before.min(self.diags.len()));
        for d in new {
            if mentions_param(&d.message, &self.generics.param_names) {
                continue;
            }
            let dup = self
                .diags
                .iter()
                .any(|e| e.span == d.span && e.message == d.message);
            if !dup {
                self.push_diag(d);
            }
        }
    }
}
