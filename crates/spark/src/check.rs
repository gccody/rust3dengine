//! Static type checking and name resolution: AST → typed IR.
//!
//! The checker reports every error it can find. Expressions that fail to
//! check become [`TExprKind::Error`] nodes and variables with unknown types
//! are "poisoned", which suppresses cascades of follow-up errors.

use crate::ast::{
    self, AssignOp, BinaryOp, Block, Expr, ExprKind, FnDecl, ForIter, GlobalDecl, Ident, Item,
    Stmt, StmtKind, TypeExpr, TypeExprKind, UnaryOp,
};
use crate::builtins::{self, Builtin, Sig};
use crate::diagnostic::Diagnostic;
use crate::host::HostRegistry;
use crate::span::Span;
use crate::tir::{
    BinOp, LocalId, TExpr, TExprKind, TFunction, TGlobal, TGlobalInit, TPlace, TProgram, TStmt,
    UnOp,
};
use crate::types::Type;
use crate::value::Value;
use std::collections::{HashMap, HashSet};

/// Type checks a parsed program against a host registry.
pub(crate) fn check<C>(
    program: &ast::Program,
    registry: &HostRegistry<C>,
) -> (TProgram, Vec<Diagnostic>) {
    let mut checker = Checker::new(registry);
    let tprogram = checker.run(program);
    (tprogram, checker.diags)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindingKind {
    Var,
    Let,
    Param,
    LoopVar,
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
    params: Vec<Option<Type>>,
    ret: Type,
}

struct LoopInfo {
    has_break: bool,
}

struct Checker<'r, C> {
    reg: &'r HostRegistry<C>,
    diags: Vec<Diagnostic>,
    host_modules: HashSet<String>,

    globals: Vec<GlobalSym>,
    global_map: HashMap<String, u32>,
    /// Number of globals visible to the code being checked (global
    /// initializers only see earlier globals).
    visible_globals: u32,

    funcs: Vec<FuncSig>,
    func_map: HashMap<String, u32>,

    imports: Vec<u32>,
    import_map: HashMap<u32, u32>,

    // Per-function state.
    bindings: HashMap<String, Vec<Binding>>,
    scopes: Vec<Vec<String>>,
    next_local: u32,
    loops: Vec<LoopInfo>,
    ret: Type,
    fn_name: String,
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("{n} {word}")
    } else {
        format!("{n} {word}s")
    }
}

impl<'r, C> Checker<'r, C> {
    fn new(reg: &'r HostRegistry<C>) -> Self {
        Self {
            reg,
            diags: Vec::new(),
            host_modules: reg.module_names().map(str::to_string).collect(),
            globals: Vec::new(),
            global_map: HashMap::new(),
            visible_globals: 0,
            funcs: Vec::new(),
            func_map: HashMap::new(),
            imports: Vec::new(),
            import_map: HashMap::new(),
            bindings: HashMap::new(),
            scopes: Vec::new(),
            next_local: 0,
            loops: Vec::new(),
            ret: Type::Unit,
            fn_name: String::new(),
        }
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

    fn is_module(&self, name: &str) -> bool {
        builtins::BUILTIN_MODULES.contains(&name) || self.host_modules.contains(name)
    }

    /// Reports an error if `name` may not be used as a variable name.
    fn check_var_name(&mut self, ident: &Ident) -> bool {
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

    fn import(&mut self, entry: u32) -> u32 {
        if let Some(&i) = self.import_map.get(&entry) {
            return i;
        }
        let i = u32::try_from(self.imports.len()).unwrap_or(u32::MAX);
        self.imports.push(entry);
        self.import_map.insert(entry, i);
        i
    }

    // ------------------------------------------------------------------
    // Types
    // ------------------------------------------------------------------

    fn resolve_type(&mut self, t: &TypeExpr) -> Option<Type> {
        match &t.kind {
            TypeExprKind::Named(name) => match Type::from_name(name) {
                Some(ty) => Some(ty),
                None => {
                    self.error(format!("unknown type `{name}`"), t.span);
                    None
                }
            },
            TypeExprKind::Array(inner) => {
                let elem = self.resolve_type(inner)?;
                if elem == Type::Unit {
                    self.error("arrays cannot contain `unit`", inner.span);
                    return None;
                }
                Some(Type::array(elem))
            }
        }
    }

    /// Resolves a type for a variable/parameter (which cannot be `unit`).
    fn resolve_value_type(&mut self, t: &TypeExpr) -> Option<Type> {
        let ty = self.resolve_type(t)?;
        if ty == Type::Unit {
            self.error("variables and parameters cannot have type `unit`", t.span);
            return None;
        }
        Some(ty)
    }

    fn coerce(&mut self, e: TExpr, target: &Type) -> TExpr {
        if e.is_error() || e.ty == *target {
            return e;
        }
        if e.ty == Type::Int && *target == Type::Float {
            return int_to_float(e);
        }
        self.error(
            format!("mismatched types: expected `{target}`, found `{}`", e.ty),
            e.span,
        );
        TExpr::error(e.span)
    }

    // ------------------------------------------------------------------
    // Program
    // ------------------------------------------------------------------

    fn run(&mut self, program: &ast::Program) -> TProgram {
        let fns: Vec<&FnDecl> = program
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Fn(f) => Some(f),
                Item::Global(_) => None,
            })
            .collect();
        let globals: Vec<&GlobalDecl> = program
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Global(g) => Some(g),
                Item::Fn(_) => None,
            })
            .collect();

        // Pass 1: declare globals (types filled in when initializers are
        // checked) and function signatures.
        for g in &globals {
            self.declare_global(g);
        }
        let mut fn_indices = Vec::with_capacity(fns.len());
        for f in &fns {
            fn_indices.push(self.declare_fn(f));
        }

        // Pass 2: global initializers, in declaration order.
        let mut tglobals = Vec::with_capacity(globals.len());
        for (i, g) in globals.iter().enumerate() {
            self.visible_globals = u32::try_from(i).unwrap_or(u32::MAX);
            tglobals.push(self.check_global(i, g));
        }
        self.visible_globals = u32::try_from(self.globals.len()).unwrap_or(u32::MAX);

        // Pass 3: function bodies.
        let mut functions = Vec::with_capacity(fns.len());
        let mut hooks = Vec::new();
        for (f, idx) in fns.iter().zip(fn_indices) {
            let tf = self.check_fn(f, idx);
            if let Some(idx) = idx {
                if let Some(hook) = self.check_hook(f, idx) {
                    hooks.push((hook, idx));
                }
                functions.push(tf);
            }
        }

        TProgram {
            globals: tglobals,
            functions,
            imports: std::mem::take(&mut self.imports),
            hooks,
        }
    }

    fn declare_global(&mut self, g: &GlobalDecl) {
        let ty = match &g.ty {
            Some(t) => self.resolve_value_type(t),
            None => None,
        };
        let valid_name = self.check_var_name(&g.name);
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
        self.globals.push(GlobalSym {
            ty,
            mutable: g.mutable,
            span: g.name.span,
            constant: None,
        });
    }

    fn declare_fn(&mut self, f: &FnDecl) -> Option<u32> {
        let name = &f.name.name;
        let mut ok = true;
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
        } else if self.func_map.contains_key(name) {
            self.error(format!("duplicate function `{name}`"), f.name.span);
            ok = false;
        } else if self.global_map.contains_key(name) {
            self.error(
                format!("function `{name}` conflicts with a global variable of the same name"),
                f.name.span,
            );
            ok = false;
        }
        let mut params = Vec::with_capacity(f.params.len());
        let mut seen = HashSet::new();
        for p in &f.params {
            if !seen.insert(p.name.name.as_str()) {
                self.error(
                    format!("duplicate parameter `{}`", p.name.name),
                    p.name.span,
                );
            }
            params.push(self.resolve_value_type(&p.ty));
        }
        let ret = match &f.ret {
            Some(t) => self.resolve_type(t).unwrap_or(Type::Unit),
            None => Type::Unit,
        };
        if !ok {
            return None;
        }
        let idx = u32::try_from(self.funcs.len()).unwrap_or(u32::MAX);
        self.funcs.push(FuncSig { params, ret });
        self.func_map.insert(name.clone(), idx);
        Some(idx)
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

    fn check_global(&mut self, index: usize, g: &GlobalDecl) -> TGlobal {
        self.reset_fn_state(Type::Unit, "<global initializer>");
        let annotated = self.globals[index].ty.clone();
        let name = g.name.name.clone();
        let mut init_expr = None;
        let mut ty = annotated.clone();
        match &g.init {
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
                } else if annotated.is_none() {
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
            && !t.is_exportable()
        {
            self.error(
                format!("values of type `{t}` cannot be exported"),
                g.name.span,
            );
        }
        TGlobal {
            name,
            ty: ty.unwrap_or(Type::Unit),
            mutable: g.mutable,
            exported: g.export,
            init,
        }
    }

    fn reset_fn_state(&mut self, ret: Type, name: &str) {
        self.bindings.clear();
        self.scopes.clear();
        self.scopes.push(Vec::new());
        self.next_local = 0;
        self.loops.clear();
        self.ret = ret;
        self.fn_name = name.to_string();
    }

    fn check_fn(&mut self, f: &FnDecl, idx: Option<u32>) -> TFunction {
        let (params, ret) = match idx.and_then(|i| self.funcs.get(i as usize)) {
            Some(sig) => (sig.params.clone(), sig.ret.clone()),
            None => (vec![None; f.params.len()], Type::Unit),
        };
        self.reset_fn_state(ret.clone(), &f.name.name);
        for (p, ty) in f.params.iter().zip(&params) {
            self.check_var_name(&p.name);
            self.declare(&p.name, ty.clone(), BindingKind::Param);
        }
        let (body, diverges) = self.check_stmts(&f.body.stmts);
        if idx.is_some() && ret != Type::Unit && !diverges {
            self.error(
                format!(
                    "function `{}` must return a value of type `{ret}` on all paths",
                    f.name.name
                ),
                f.name.span,
            );
        }
        TFunction {
            name: f.name.name.clone(),
            params: params
                .into_iter()
                .map(|p| p.unwrap_or(Type::Unit))
                .collect(),
            ret,
            body,
            span: f.span,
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
                if let Some(stack) = self.bindings.get_mut(&name) {
                    stack.pop();
                }
            }
        }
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

    fn lookup_local(&self, name: &str) -> Option<&Binding> {
        self.bindings.get(name)?.last()
    }

    fn lookup_global(&self, name: &str) -> Option<(u32, &GlobalSym)> {
        let &idx = self.global_map.get(name)?;
        self.globals.get(idx as usize).map(|g| (idx, g))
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
            self.push_diag(
                Diagnostic::error(
                    format!("mismatched types: expected `bool`, found `{}`", t.ty),
                    t.span,
                )
                .with_note("conditions must have type `bool`"),
            );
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
                            Some(t) => default_expr(t, name.span),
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
                let has_effect = matches!(
                    t.kind,
                    TExprKind::Call(..)
                        | TExprKind::CallHost(..)
                        | TExprKind::CallBuiltin(..)
                        | TExprKind::Print(..)
                        | TExprKind::Error
                );
                if !has_effect {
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
            StmtKind::For { var, iter, body } => (self.check_for(var, iter, body, s.span), false),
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

    fn check_for(&mut self, var: &Ident, iter: &ForIter, body: &Block, span: Span) -> TStmt {
        match iter {
            ForIter::Range(start, end) => {
                let bound = |this: &mut Self, e: &Expr| {
                    let t = this.check_expr(e, Some(&Type::Int));
                    if !t.is_error() && t.ty != Type::Int {
                        this.diags.push(
                            Diagnostic::error(
                                format!("mismatched types: expected `int`, found `{}`", t.ty),
                                t.span,
                            )
                            .with_note("range bounds must have type `int`"),
                        );
                        return TExpr::error(t.span);
                    }
                    t
                };
                let start = bound(self, start);
                let end = bound(self, end);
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
                    body: tbody,
                }
            }
            ForIter::Each(e) => {
                let arr = self.check_expr(e, None);
                let elem = match &arr.ty {
                    _ if arr.is_error() => None,
                    Type::Array(elem) => Some((**elem).clone()),
                    other => {
                        self.push_diag(
                            Diagnostic::error(
                                format!("cannot iterate over a value of type `{other}`"),
                                arr.span,
                            )
                            .with_note("use `for i in 0..n` to iterate over a range of integers"),
                        );
                        None
                    }
                };
                self.push_scope();
                self.check_var_name(var);
                let local = self.declare(var, elem.clone(), BindingKind::LoopVar);
                self.loops.push(LoopInfo { has_break: false });
                let (tbody, _) = self.check_block(body);
                self.loops.pop();
                self.pop_scope();
                TStmt::ForEach {
                    var: local,
                    array: arr,
                    body: tbody,
                    span,
                }
            }
        }
    }

    fn check_return(&mut self, value: Option<&Expr>, span: Span) -> TStmt {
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
        let place = self.check_place(target);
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
                    self.error(
                        format!(
                            "operator `{}` cannot be applied to types `{pty}` and `{}`",
                            op.symbol(),
                            rhs.ty
                        ),
                        span,
                    );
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

    fn check_place(&mut self, e: &Expr) -> Option<(TPlace, Type)> {
        match &e.kind {
            ExprKind::Ident(name) => {
                if let Some(b) = self.lookup_local(name).cloned() {
                    let ty = b.ty?;
                    let what = match b.kind {
                        BindingKind::Var => return Some((TPlace::Local(b.id), ty)),
                        BindingKind::Let => "immutable variable",
                        BindingKind::Param => "parameter",
                        BindingKind::LoopVar => "loop variable",
                    };
                    let mut d =
                        Diagnostic::error(format!("cannot assign to {what} `{name}`"), e.span);
                    if b.kind == BindingKind::Let {
                        d = d.with_note(format!(
                            "declare `{name}` with `var` instead of `let` to make it mutable"
                        ));
                    }
                    self.push_diag(d);
                    return None;
                }
                if let Some((idx, g)) = self.lookup_global(name)
                    && idx < self.visible_globals
                {
                    let (ty, mutable) = (g.ty.clone()?, g.mutable);
                    if !mutable {
                        self.push_diag(
                            Diagnostic::error(
                                format!("cannot assign to immutable variable `{name}`"),
                                e.span,
                            )
                            .with_note(format!(
                                "declare `{name}` with `var` instead of `let` to make it mutable"
                            )),
                        );
                        return None;
                    }
                    return Some((TPlace::Global(idx), ty));
                }
                self.error(format!("unknown variable `{name}`"), e.span);
                None
            }
            ExprKind::SelfRef => {
                self.error("cannot assign to `self`", e.span);
                None
            }
            ExprKind::Field { object, field } => {
                let obj = self.check_expr(object, None);
                if obj.is_error() {
                    return None;
                }
                if let Some(comp) = builtins::component_index(&obj.ty, &field.name) {
                    let (inner, _) = self.check_place(object)?;
                    return Some((
                        TPlace::Comp {
                            inner: Box::new(inner),
                            comp,
                        },
                        Type::Float,
                    ));
                }
                if let Some(prop) = self.reg.lookup_property(&obj.ty, &field.name).cloned() {
                    let Some(setter) = prop.setter else {
                        self.error(
                            format!("property `{}` of `{}` is read-only", field.name, obj.ty),
                            field.span,
                        );
                        return None;
                    };
                    let getter = self.import(prop.getter);
                    let setter = self.import(setter);
                    return Some((
                        TPlace::Prop {
                            object: obj,
                            getter,
                            setter,
                        },
                        prop.ty,
                    ));
                }
                self.error(
                    format!("unknown property `{}` on type `{}`", field.name, obj.ty),
                    field.span,
                );
                None
            }
            ExprKind::Index { object, index } => {
                let arr = self.check_expr(object, None);
                let idx = self.check_expr(index, Some(&Type::Int));
                let idx = self.coerce(idx, &Type::Int);
                if arr.is_error() || idx.is_error() {
                    return None;
                }
                let Type::Array(elem) = arr.ty.clone() else {
                    self.error(
                        format!("cannot index into a value of type `{}`", arr.ty),
                        arr.span,
                    );
                    return None;
                };
                Some((
                    TPlace::Index {
                        array: arr,
                        index: idx,
                    },
                    *elem,
                ))
            }
            _ => {
                self.error("invalid assignment target", e.span);
                None
            }
        }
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
            ExprKind::SelfRef => mk(TExprKind::SelfEntity, Type::Entity),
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
                };
                let l = self.coerce(l, &lt);
                let r = self.coerce(r, &rt);
                let e = mk(TExprKind::Binary(bop, Box::new(l), Box::new(r)), result);
                // Fold operations on constants (e.g. `W * W` with `let W`).
                // Faulting operations (integer division by zero) are not
                // folded, so they still fail at run time.
                match const_eval(&e) {
                    Some(v) if !matches!(v, Value::Array(_)) => TExpr {
                        kind: TExprKind::Const(v),
                        ..e
                    },
                    _ => e,
                }
            }
            ExprKind::Call { callee, args } => self.check_call(callee, args, span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.check_method_call(receiver, method, args, span),
            ExprKind::Field { object, field } => {
                if let ExprKind::Ident(name) = &object.kind
                    && self.is_module(name)
                    && !self.is_variable(name)
                {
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
                if let Some(comp) = builtins::component_index(&obj.ty, &field.name) {
                    return mk(TExprKind::Comp(Box::new(obj), comp), Type::Float);
                }
                if let Some(prop) = self.reg.lookup_property(&obj.ty, &field.name).cloned() {
                    let getter = self.import(prop.getter);
                    return mk(TExprKind::CallHost(getter, vec![obj]), prop.ty);
                }
                if builtins::has_method(&obj.ty, &field.name)
                    || self.reg.lookup_method(&obj.ty, &field.name).is_some()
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
                self.error(
                    format!("unknown property `{}` on type `{}`", field.name, obj.ty),
                    field.span,
                );
                TExpr::error(span)
            }
            ExprKind::Index { object, index } => {
                let arr = self.check_expr(object, None);
                let idx = self.check_expr(index, Some(&Type::Int));
                let idx = self.coerce(idx, &Type::Int);
                if arr.is_error() || idx.is_error() {
                    return TExpr::error(span);
                }
                let Type::Array(elem) = arr.ty.clone() else {
                    self.error(
                        format!("cannot index into a value of type `{}`", arr.ty),
                        arr.span,
                    );
                    return TExpr::error(span);
                };
                mk(TExprKind::Index(Box::new(arr), Box::new(idx)), *elem)
            }
            ExprKind::Array(elems) => self.check_array(elems, expected, span),
        }
    }

    fn is_variable(&self, name: &str) -> bool {
        self.lookup_local(name).is_some() || self.global_map.contains_key(name)
    }

    fn check_ident(&mut self, name: &str, span: Span) -> TExpr {
        if let Some(b) = self.lookup_local(name) {
            return match &b.ty {
                Some(ty) => TExpr {
                    kind: TExprKind::Local(b.id),
                    ty: ty.clone(),
                    span,
                },
                None => TExpr::error(span),
            };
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
            return match &g.ty {
                Some(ty) => TExpr {
                    kind: TExprKind::Global(idx),
                    ty: ty.clone(),
                    span,
                },
                None => TExpr::error(span),
            };
        }
        if self.is_module(name) {
            self.error(format!("`{name}` is a module, not a value"), span);
        } else if self.func_map.contains_key(name) {
            self.error(
                format!("`{name}` is a function; call it with `{name}(...)`"),
                span,
            );
        } else {
            self.error(format!("unknown variable `{name}`"), span);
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
            None => {
                let first = checked[0].ty.clone();
                let all_numeric = checked.iter().all(|t| t.ty.is_numeric());
                if all_numeric && checked.iter().any(|t| t.ty == Type::Float) {
                    Type::Float
                } else {
                    first
                }
            }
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

    fn check_call(&mut self, callee: &Ident, args: &[Expr], span: Span) -> TExpr {
        let name = callee.name.as_str();
        if let Some(&idx) = self.func_map.get(name) {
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
            return Self::finish_call(|a| TExprKind::Call(idx, a), targs, sig.ret, span);
        }
        match name {
            "print" => {
                let targs: Vec<TExpr> = args.iter().map(|a| self.check_expr(a, None)).collect();
                for t in &targs {
                    if !t.is_error() && t.ty == Type::Unit {
                        self.error("cannot print a value of type `unit`", t.span);
                        return TExpr::error(span);
                    }
                }
                return Self::finish_call(TExprKind::Print, targs, Type::Unit, span);
            }
            "int" | "float" | "str" => return self.check_conversion(name, args, span),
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
            return self.check_host_call(id, None, args, span);
        }
        self.error(format!("unknown function `{name}`"), callee.span);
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
            ("str", ty) if *ty != Type::Unit => Builtin::ToStr,
            (_, ty) => {
                self.error(
                    format!("cannot convert a value of type `{ty}` to `{name}`"),
                    arg.span,
                );
                return TExpr::error(span);
            }
        };
        let ty = Type::from_name(name).unwrap_or(Type::Unit);
        mk(TExprKind::CallBuiltin(builtin, vec![arg]), ty)
    }

    fn check_host_call(
        &mut self,
        entry_id: u32,
        receiver: Option<TExpr>,
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        let reg = self.reg;
        let Some(entry) = reg.entry(entry_id) else {
            return TExpr::error(span);
        };
        let skip = usize::from(receiver.is_some());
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
        let import = self.import(entry_id);
        Self::finish_call(
            |a| TExprKind::CallHost(import, a),
            targs,
            entry.ret.clone(),
            span,
        )
    }

    fn check_method_call(
        &mut self,
        receiver: &Expr,
        method: &Ident,
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        // Module calls: `math.sin(x)`, `input.key_down("W")`.
        if let ExprKind::Ident(module) = &receiver.kind
            && !self.is_variable(module)
        {
            if builtins::BUILTIN_MODULES.contains(&module.as_str()) {
                return self.check_builtin_module_call(module, method, args, span);
            }
            if self.host_modules.contains(module.as_str()) {
                return match self.reg.lookup_module_fn(module, &method.name) {
                    Some(id) => self.check_host_call(id, None, args, span),
                    None => {
                        self.error(
                            format!("unknown function `{}` in module `{module}`", method.name),
                            method.span,
                        );
                        TExpr::error(span)
                    }
                };
            }
            if !self.func_map.contains_key(module.as_str()) {
                self.error(
                    format!("unknown variable or module `{module}`"),
                    receiver.span,
                );
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                return TExpr::error(span);
            }
        }

        let recv = self.check_expr(receiver, None);
        if recv.is_error() {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        }
        if let Some(id) = self.reg.lookup_method(&recv.ty, &method.name) {
            return self.check_host_call(id, Some(recv), args, span);
        }
        if let Some(Sig::Call {
            builtin,
            params,
            ret,
        }) = builtins::method(&recv.ty, &method.name)
        {
            let mut targs = vec![recv];
            targs.extend(self.check_args(args, &params));
            if !self.arity_ok("method", &method.name, params.len(), args.len(), span) {
                return TExpr::error(span);
            }
            return Self::finish_call(|a| TExprKind::CallBuiltin(builtin, a), targs, ret, span);
        }
        if self.reg.lookup_property(&recv.ty, &method.name).is_some()
            || builtins::component_index(&recv.ty, &method.name).is_some()
        {
            self.error(
                format!(
                    "`{}` is a property of `{}`, not a method; remove the parentheses",
                    method.name, recv.ty
                ),
                method.span,
            );
        } else {
            self.error(
                format!("unknown method `{}` on type `{}`", method.name, recv.ty),
                method.span,
            );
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
                self.error(
                    format!("unknown function `{}` in module `{module}`", method.name),
                    method.span,
                );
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
                if !self.arity_ok("function", &qualified, params.len(), args.len(), span) {
                    return TExpr::error(span);
                }
                let targs: Vec<TExpr> = targs
                    .into_iter()
                    .zip(&params)
                    .map(|(t, p)| self.coerce(t, p))
                    .collect();
                Self::finish_call(|a| TExprKind::CallBuiltin(builtin, a), targs, ret, span)
            }
        }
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

/// The default-value expression for an uninitialized `var x: T`.
fn default_expr(ty: &Type, span: Span) -> TExpr {
    let kind = match ty {
        // Each evaluation must create a fresh array.
        Type::Array(_) => TExprKind::Array(Vec::new()),
        other => TExprKind::Const(other.default_value()),
    };
    TExpr {
        kind,
        ty: ty.clone(),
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
                (a, b) if a == b && matches!(a, Bool | Str | Vec2 | Vec3 | Quat | Entity) => {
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
