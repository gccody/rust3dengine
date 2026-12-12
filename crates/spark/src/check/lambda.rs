//! Function values: lambdas, named functions used as values, and calls
//! through values of function type (`fn(int) -> int`).
//!
//! Function values are *defunctionalized*: no new value kind or
//! instruction exists for them, so the interpreter, the JIT and the
//! ahead-of-time C backend run them unchanged. A function value is a
//! struct value whose field 0 (`fn`) is a small integer *tag* naming the
//! function, field 1 (`nesting`) counts how many function values it holds
//! inside itself, and the remaining fields are the variables a lambda
//! captured. Every function type used in a program gets one synthesized
//! *dispatcher* function, `(f, args...) -> ret`, that matches on the tag
//! and calls the function it names, passing a lambda its captured values
//! (the value itself) as an extra last parameter. `f(x)` on a value is a
//! call of the dispatcher.
//!
//! This keeps every property the rest of the language relies on:
//!
//! * captures are copies made when the lambda is created (assigning a
//!   captured variable is an error), so values stay acyclic — and a
//!   lambda may not capture an array or map that can hold function
//!   values, which is the only way a cycle could form;
//! * the tag is checked in one place, so calling a function variable that
//!   was never assigned is a clear runtime error, not a crash;
//! * how deeply function values nest is counted at run time and bounded
//!   ([`MAX_FN_NESTING`]), so dropping or copying a chain of lambdas that
//!   capture lambdas can never exhaust the native stack;
//! * function values cannot wait (they are called from anywhere, including
//!   hooks that must finish at once); `start(fn() { ... })` runs a lambda
//!   literal as a coroutine instead, and that lambda may wait.
//!
//! Function values never cross a script boundary (they are not allowed in
//! `pub` signatures, signals, messages, exported variables or saves) and
//! hot reload resets them, because their tags belong to one compilation.

use super::coroutine::{NoWait, NoWaitFn};
use super::{Binding, BindingKind, Checker, FuncSig, LoopInfo};
use crate::ast::{
    Block, Expr, ExprKind, ForIter, FormatPart, Ident, Lambda, LambdaBody, PatternKind, Stmt,
    StmtKind,
};
use crate::builtins::Builtin;
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use crate::tir::{BinOp, LocalId, TExpr, TExprKind, TFunction, TPlace, TStmt};
use crate::types::{
    FN_DEPTH_FIELD, FN_TAG_FIELD, FieldDef, FuncType, StructType, Type, unset_fn_type,
};
use crate::value::{StructValue, Value};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// How many function values may nest inside each other (a lambda that
/// captures a lambda that captures a lambda...). Deeper chains are a
/// runtime error when created.
pub(crate) const MAX_FN_NESTING: i64 = 32;

/// How many variables one lambda may capture (struct values hold at most
/// 255 fields, two of which identify the function).
const MAX_CAPTURES: usize = 253;

/// The runtime error of calling a function value that holds no function.
pub(crate) const UNSET_FN_MESSAGE: &str = "called a function value that holds no function (a `fn(...)` variable or field that was never assigned)";

/// The functions values of one function type can name, and the
/// dispatcher that calls them.
#[derive(Debug)]
pub(super) struct FnDispatch {
    ty: Rc<FuncType>,
    /// The dispatcher's function index.
    func: u32,
    /// Targets by tag: the function and, for lambdas, the struct type of
    /// their values (passed as the last argument).
    targets: Vec<(u32, bool)>,
    /// Tag of each named function used as a value.
    named: HashMap<u32, i64>,
}

/// The per-function state of the checker, saved while a lambda's body is
/// checked.
pub(super) struct FnState {
    bindings: HashMap<String, Vec<Binding>>,
    scopes: Vec<Vec<String>>,
    next_local: u32,
    local_info: Vec<(String, Option<Type>)>,
    loops: Vec<LoopInfo>,
    ret: Type,
    fn_name: String,
    in_method: Option<bool>,
    fn_poisoned: bool,
    infer_ret: Option<u32>,
    local_decls: Vec<(Span, BindingKind)>,
    local_used: Vec<bool>,
    local_removal: Vec<Option<Span>>,
    unused: Vec<Diagnostic>,
}

/// How a lambda is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LambdaUse {
    /// As a value of its function type (stored, passed, called).
    Value,
    /// As the coroutine of `start(fn() { ... })`: it may wait.
    Coroutine,
}

/// A checked lambda used as a coroutine: its function index and the
/// expression creating its captured values (its only argument).
pub(super) struct CoroutineLambda {
    pub(super) func: u32,
    pub(super) env: TExpr,
}

impl<C> Checker<'_, C> {
    fn take_fn_state(&mut self) -> FnState {
        FnState {
            bindings: std::mem::take(&mut self.bindings),
            scopes: std::mem::take(&mut self.scopes),
            next_local: std::mem::take(&mut self.next_local),
            local_info: std::mem::take(&mut self.local_info),
            loops: std::mem::take(&mut self.loops),
            ret: std::mem::replace(&mut self.ret, Type::Unit),
            fn_name: std::mem::take(&mut self.fn_name),
            in_method: self.in_method.take(),
            fn_poisoned: std::mem::take(&mut self.fn_poisoned),
            infer_ret: self.infer_ret.take(),
            local_decls: std::mem::take(&mut self.local_decls),
            local_used: std::mem::take(&mut self.local_used),
            local_removal: std::mem::take(&mut self.local_removal),
            unused: std::mem::take(&mut self.unused),
        }
    }

    fn restore_fn_state(&mut self, s: FnState) {
        self.bindings = s.bindings;
        self.scopes = s.scopes;
        self.next_local = s.next_local;
        self.local_info = s.local_info;
        self.loops = s.loops;
        self.ret = s.ret;
        self.fn_name = s.fn_name;
        self.in_method = s.in_method;
        self.fn_poisoned = s.fn_poisoned;
        self.infer_ret = s.infer_ret;
        self.local_decls = s.local_decls;
        self.local_used = s.local_used;
        self.local_removal = s.local_removal;
        self.unused = s.unused;
    }

    /// Resolves `fn(params) -> ret` written as a type.
    pub(super) fn resolve_fn_type(
        &mut self,
        params: &[crate::ast::TypeExpr],
        ret: Option<&crate::ast::TypeExpr>,
    ) -> Option<Type> {
        let mut ok = true;
        let mut ps = Vec::with_capacity(params.len());
        for p in params {
            match self.resolve_value_type(p) {
                Some(t) => ps.push(t),
                None => ok = false,
            }
        }
        let ret = match ret {
            Some(r) => self.resolve_type(r),
            None => Some(Type::Unit),
        };
        let ret = ret?;
        ok.then(|| Type::Func(Rc::new(FuncType::new(ps, ret))))
    }

    /// Reports a function type where values cannot go (`what` names the
    /// place: "a `pub fn`'s parameters"). Returns `false` if it did.
    pub(super) fn deny_fn_type(&mut self, ty: &Type, what: &str, span: Span) -> bool {
        if !ty.contains_func() {
            return true;
        }
        self.push_diag(
            Diagnostic::error(
                format!("function values cannot be used in {what} (`{ty}` holds one)"),
                span,
            )
            .with_note("function values belong to the script that made them: pass data instead, or connect a signal to a function"),
        );
        false
    }

    /// A function type's dispatcher (created on first use).
    fn dispatch_index(&mut self, ft: &Rc<FuncType>) -> usize {
        if let Some(i) = self.fn_dispatch.iter().position(|d| *d.ty == **ft) {
            return i;
        }
        let func = u32::try_from(self.funcs.len()).unwrap_or(u32::MAX);
        let mut params = vec![Some(Type::Func(Rc::clone(ft)))];
        params.extend(ft.params.iter().cloned().map(Some));
        self.funcs.push(FuncSig {
            params,
            ret: ft.ret.clone(),
            name: format!("{}", Type::Func(Rc::clone(ft))),
        });
        self.fn_dispatch.push(FnDispatch {
            ty: Rc::clone(ft),
            func,
            targets: Vec::new(),
            named: HashMap::new(),
        });
        self.fn_dispatch.len() - 1
    }

    /// The tag of function `func` among the values of type `ft`.
    fn fn_tag(&mut self, ft: &Rc<FuncType>, func: u32, lambda: bool) -> i64 {
        let d = self.dispatch_index(ft);
        let d = &mut self.fn_dispatch[d];
        if !lambda && let Some(&t) = d.named.get(&func) {
            return t;
        }
        let tag = i64::try_from(d.targets.len()).unwrap_or(i64::MAX);
        d.targets.push((func, lambda));
        if !lambda {
            d.named.insert(func, tag);
        }
        tag
    }

    /// `f(args)` where `f` is a value of function type.
    pub(super) fn call_fn_value(&mut self, callee: TExpr, args: &[Expr], span: Span) -> TExpr {
        let Type::Func(ft) = callee.ty.clone() else {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            if !callee.is_error() {
                self.push_diag(
                    Diagnostic::error(
                        format!("a value of type `{}` cannot be called", callee.ty),
                        callee.span,
                    )
                    .with_note("only functions and values of a function type (`fn(int) -> int`) can be called"),
                );
            }
            return TExpr::error(span);
        };
        if self.const_context {
            return self.const_call_error("a function value", span);
        }
        let targs = self.check_args(args, &ft.params);
        if !self.arity_ok(
            "function value of type",
            &Type::Func(Rc::clone(&ft)).to_string(),
            ft.params.len(),
            args.len(),
            span,
        ) || callee.is_error()
            || targs.iter().any(TExpr::is_error)
        {
            return TExpr::error(span);
        }
        let d = self.dispatch_index(&ft);
        let func = self.fn_dispatch[d].func;
        let mut all = vec![callee];
        all.extend(targs);
        TExpr {
            kind: TExprKind::Call(func, all),
            ty: ft.ret.clone(),
            span,
        }
    }

    /// The name of the dispatcher of function type `ty` (a `Type::Func`),
    /// made callable by name so the host can call connected function
    /// values through it.
    pub(super) fn connect_dispatcher(&mut self, ty: &Type) -> Option<String> {
        let Type::Func(ft) = ty else { return None };
        let d = self.dispatch_index(ft);
        let func = self.fn_dispatch[d].func;
        if !self.named_dispatchers.contains(&func) {
            self.named_dispatchers.push(func);
        }
        Some(ty.to_string())
    }

    /// `start(f, args)` where `f` is a function value: the dispatcher runs
    /// as the coroutine (function values do not wait, so this only defers
    /// the call to the coroutine pass).
    pub(super) fn fn_value_start(
        &mut self,
        f: TExpr,
        ft: &Rc<FuncType>,
        args: &[Expr],
        span: Span,
    ) -> Option<TExpr> {
        let targs = self.check_args(args, &ft.params);
        if !self.arity_ok(
            "function value of type",
            &Type::Func(Rc::clone(ft)).to_string(),
            ft.params.len(),
            args.len(),
            span,
        ) || targs.iter().any(TExpr::is_error)
        {
            return None;
        }
        let d = self.dispatch_index(ft);
        let func = self.fn_dispatch[d].func;
        let mut all = vec![f];
        all.extend(targs);
        Some(TExpr {
            kind: TExprKind::StartCo(func, all),
            ty: Type::Coroutine,
            span,
        })
    }

    /// The named function `idx` used as a value (`list.sort_by(by_score)`).
    pub(super) fn named_fn_value(&mut self, idx: u32, name: &str, span: Span) -> TExpr {
        let sig = self.funcs[idx as usize].clone();
        if sig.params.iter().any(Option::is_none) {
            return TExpr::error(span);
        }
        if self.message_fns.len() > 1 && self.is_message_overload(name) {
            self.error(
                "a message handler with several overloads cannot be used as a value",
                span,
            );
            return TExpr::error(span);
        }
        let ft = Rc::new(FuncType::new(
            sig.params.into_iter().flatten().collect(),
            sig.ret,
        ));
        let tag = self.fn_tag(&ft, idx, false);
        self.extra_no_wait.push(NoWaitFn {
            func: idx,
            unit: self.cur,
            span,
            why: NoWait::FnValue(name.to_string()),
        });
        let st = unset_fn_type();
        let value = Value::Struct(StructValue::new(&st, &[Value::Int(tag), Value::Int(0)]));
        TExpr {
            kind: TExprKind::Const(value),
            ty: Type::Func(ft),
            span,
        }
    }

    /// Checks a lambda expression.
    pub(super) fn check_lambda(
        &mut self,
        l: &Lambda,
        span: Span,
        expected: Option<&Type>,
        usage: LambdaUse,
    ) -> Option<(TExpr, u32)> {
        if self.const_context {
            self.push_diag(
                Diagnostic::error("constants cannot hold functions", span)
                    .with_note("use `let` or `var` for a variable that holds a lambda"),
            );
            return None;
        }
        let want = match expected {
            Some(Type::Func(ft)) if ft.params.len() == l.params.len() => Some(Rc::clone(ft)),
            _ => None,
        };
        // Parameter and result types.
        let mut params = Vec::with_capacity(l.params.len());
        let mut ok = true;
        let mut seen = HashSet::new();
        for (i, p) in l.params.iter().enumerate() {
            if !seen.insert(p.name.name.as_str()) {
                self.error(
                    format!("duplicate parameter `{}`", p.name.name),
                    p.name.span,
                );
                ok = false;
            }
            // A parameter type still being inferred (a generic call's type
            // parameter no earlier argument fixed) is not known.
            let known = want
                .as_ref()
                .filter(|w| !self.is_hole(&w.params[i]))
                .map(|w| w.params[i].clone());
            let ty = match (&p.ty, &known) {
                (Some(t), known) => {
                    let ty = self.resolve_value_type(t);
                    if let (Some(ty), Some(k), Some(w)) = (&ty, known, &want)
                        && ty != k
                    {
                        self.push_diag(Diagnostic::error(
                            format!(
                                "parameter `{}` has type `{ty}`, but a `{}` is expected here",
                                p.name.name,
                                Type::Func(Rc::clone(w))
                            ),
                            t.span,
                        ));
                        ok = false;
                    }
                    ty
                }
                (None, Some(k)) => Some(k.clone()),
                (None, None) => {
                    self.push_diag(
                        Diagnostic::error(
                            format!("the type of parameter `{}` is not known here", p.name.name),
                            p.name.span,
                        )
                        .with_note(format!(
                            "help: write it: `fn({}: int)`; it can be left out where the lambda's type is known (a typed variable, a parameter)",
                            p.name.name
                        )),
                    );
                    None
                }
            };
            match ty {
                Some(t) => params.push(t),
                None => ok = false,
            }
        }
        let want_ret = want
            .as_ref()
            .filter(|w| !self.is_hole(&w.ret))
            .map(|w| w.ret.clone());
        let declared_ret = match &l.ret {
            Some(t) => {
                let r = self.resolve_type(t);
                if let (Some(r), Some(k), Some(w)) = (&r, &want_ret, &want)
                    && r != k
                {
                    self.push_diag(Diagnostic::error(
                        format!(
                            "the lambda returns `{r}`, but a `{}` is expected here",
                            Type::Func(Rc::clone(w))
                        ),
                        t.span,
                    ));
                    ok = false;
                }
                match r {
                    Some(r) => Some(r),
                    None => {
                        ok = false;
                        None
                    }
                }
            }
            None => want_ret,
        };
        // Captures: the enclosing function's locals the body names.
        let mut free = Vec::new();
        free_names_lambda(l, &mut Scopes::default(), &mut free);
        let mut captures: Vec<(String, LocalId, Type, Span, BindingKind)> = Vec::new();
        for name in free {
            let Some(b) = self.lookup_local(&name).cloned() else {
                continue;
            };
            if let Some(u) = self.local_used.get_mut(b.id as usize) {
                *u = true;
            }
            let Some(ty) = b.ty else {
                ok = false;
                continue;
            };
            if ty.func_in_container() || (ty.contains_func() && !matches!(ty, Type::Func(_))) {
                self.push_diag(
                    Diagnostic::error(
                        format!("a lambda cannot capture `{name}` (of type `{ty}`): it holds function values inside an array, map or struct"),
                        span,
                    )
                    .with_note("a lambda stored where it captured itself would never be freed; keep the list in a script variable (lambdas read script variables directly) or copy the function you need into a local first"),
                );
                ok = false;
                continue;
            }
            let (decl, kind) = self
                .local_decls
                .get(b.id as usize)
                .copied()
                .unwrap_or((span, b.kind));
            captures.push((name, b.id, ty, decl, kind));
        }
        if captures.len() > MAX_CAPTURES {
            self.error(
                format!(
                    "a lambda can capture at most {MAX_CAPTURES} variables (this one uses {})",
                    captures.len()
                ),
                l.fn_span,
            );
            ok = false;
        }
        if !ok {
            // Check the body anyway for its own errors.
            let saved = self.take_fn_state();
            self.reset_fn_state(Type::Unit, "lambda");
            for p in &l.params {
                self.declare(&p.name, None, BindingKind::Param);
            }
            match &l.body {
                LambdaBody::Block(b) => {
                    let _ = self.check_block(b);
                }
                LambdaBody::Expr(e) => {
                    let _ = self.check_expr(e, None);
                }
            }
            self.unused.clear();
            self.restore_fn_state(saved);
            return None;
        }

        // The struct type of the lambda's values.
        let mut fields = vec![
            FieldDef {
                name: Rc::from(FN_TAG_FIELD),
                ty: Type::Int,
                default: Value::Int(-1),
                asset: None,
            },
            FieldDef {
                name: Rc::from(FN_DEPTH_FIELD),
                ty: Type::Int,
                default: Value::Int(0),
                asset: None,
            },
        ];
        for (name, _, ty, _, _) in &captures {
            fields.push(FieldDef {
                name: Rc::from(name.as_str()),
                ty: ty.clone(),
                default: ty.default_value(),
                asset: None,
            });
        }
        let unit_path = self.unit().path.to_string();
        let outer_name = self.fn_name.clone();
        let display_name = if outer_name.is_empty() {
            "lambda".to_string()
        } else {
            format!("{outer_name}.lambda")
        };
        let env_type = Rc::new(StructType::new("fn".to_string(), unit_path.clone(), fields));
        let env_ty = Type::Struct(Rc::clone(&env_type));

        // Its function: params, then the value itself.
        let func = u32::try_from(self.funcs.len()).unwrap_or(u32::MAX);
        let mut sig_params: Vec<Option<Type>> = params.iter().cloned().map(Some).collect();
        sig_params.push(Some(env_ty.clone()));
        self.funcs.push(FuncSig {
            params: sig_params,
            ret: declared_ret.clone().unwrap_or(Type::Unit),
            name: format!("{}{display_name}", self.unit().prefix),
        });

        let saved = self.take_fn_state();
        let ret_known = declared_ret.is_some();
        self.reset_fn_state(declared_ret.clone().unwrap_or(Type::Unit), &display_name);
        self.in_method = saved.in_method;
        for (p, ty) in l.params.iter().zip(&params) {
            self.check_var_name(&p.name);
            self.declare(&p.name, Some(ty.clone()), BindingKind::Param);
        }
        let env_ident = Ident {
            name: " env".to_string(),
            span: l.fn_span,
        };
        let env_local = self.declare_hidden(&env_ident, env_ty.clone());
        let mut body = Vec::new();
        for (k, (name, _, ty, decl, kind)) in captures.iter().enumerate() {
            if l.params.iter().any(|p| p.name.name == *name) {
                continue;
            }
            let id = self.declare_capture(name, ty.clone(), *decl, *kind);
            body.push(TStmt::Let {
                local: id,
                init: TExpr {
                    kind: TExprKind::Field(
                        Box::new(TExpr {
                            kind: TExprKind::Local(env_local),
                            ty: env_ty.clone(),
                            span,
                        }),
                        u16::try_from(k + 2).unwrap_or(u16::MAX),
                    ),
                    ty: ty.clone(),
                    span,
                },
            });
        }
        let mut ret = declared_ret.unwrap_or(Type::Unit);
        let diverges;
        self.push_scope();
        match &l.body {
            LambdaBody::Block(b) => {
                // Where the result type is being inferred, the first
                // `return` with a value decides it.
                let infer = !ret_known && want.as_ref().is_some_and(|w| self.is_hole(&w.ret));
                if infer {
                    self.infer_ret = Some(func);
                }
                let (stmts, d) = self.check_stmts(&b.stmts);
                if infer {
                    self.infer_ret = None;
                    ret = self.ret.clone();
                }
                diverges = d;
                body.extend(stmts);
            }
            LambdaBody::Expr(e) => {
                let expected_ret = ret_known.then(|| ret.clone());
                let t = self.check_expr(e, expected_ret.as_ref());
                let t = match &expected_ret {
                    Some(r) if *r != Type::Unit => self.coerce(t, r),
                    _ => t,
                };
                if !ret_known {
                    ret = t.ty.clone();
                    self.ret = ret.clone();
                    if let Some(sig) = self.funcs.get_mut(func as usize) {
                        sig.ret = ret.clone();
                    }
                }
                diverges = true;
                if t.is_error() {
                    body.push(TStmt::Expr(t));
                } else if ret == Type::Unit {
                    body.push(TStmt::Expr(t));
                    body.push(TStmt::Return(None, e.span));
                } else {
                    body.push(TStmt::Return(Some(t), e.span));
                }
            }
        }
        while !self.scopes.is_empty() {
            self.pop_scope();
        }
        let unused = std::mem::take(&mut self.unused);
        if !self.diags.iter().any(Diagnostic::is_error) {
            for d in unused {
                self.push_diag(d);
            }
        }
        if ret != Type::Unit && !diverges && !self.fn_poisoned {
            self.error(
                format!("the lambda must return a value of type `{ret}` on all paths"),
                l.fn_span,
            );
        }
        let mut tparams = params.clone();
        tparams.push(env_ty.clone());
        let tf = TFunction {
            name: format!("{}{display_name}", self.unit().prefix),
            path: Rc::from(unit_path.as_str()),
            params: tparams,
            ret: ret.clone(),
            body,
            span,
            keep_receiver: false,
            locals: std::mem::take(&mut self.local_info),
            suspends: false,
        };
        self.restore_fn_state(saved);
        self.extra_fns.push((func, tf));

        let ft = Rc::new(FuncType::new(params, ret));
        let tag = match usage {
            LambdaUse::Value => {
                self.extra_no_wait.push(NoWaitFn {
                    func,
                    unit: self.cur,
                    span: l.fn_span,
                    why: NoWait::FnValue("lambda".to_string()),
                });
                self.fn_tag(&ft, func, true)
            }
            LambdaUse::Coroutine => -1,
        };
        let cap_exprs: Vec<TExpr> = captures
            .iter()
            .map(|(_, id, ty, _, _)| TExpr {
                kind: TExprKind::Local(*id),
                ty: ty.clone(),
                span,
            })
            .collect();
        if captures.is_empty() {
            let value = Value::Struct(StructValue::new(
                &env_type,
                &[Value::Int(tag), Value::Int(0)],
            ));
            let ty = match usage {
                LambdaUse::Value => Type::Func(ft),
                LambdaUse::Coroutine => env_ty,
            };
            return Some((
                TExpr {
                    kind: TExprKind::Const(value),
                    ty,
                    span,
                },
                func,
            ));
        }
        let st_idx = self.struct_type_index(&env_type);
        let nested = captures
            .iter()
            .any(|(_, _, ty, _, _)| matches!(ty, Type::Func(_)));
        let make = if nested {
            let ctor = self.lambda_ctor(&env_type, st_idx, tag, &captures, &display_name, span);
            TExprKind::Call(ctor, cap_exprs)
        } else {
            let mut all = vec![
                TExpr {
                    kind: TExprKind::Const(Value::Int(tag)),
                    ty: Type::Int,
                    span,
                },
                TExpr {
                    kind: TExprKind::Const(Value::Int(0)),
                    ty: Type::Int,
                    span,
                },
            ];
            all.extend(cap_exprs);
            TExprKind::NewStruct(st_idx, all)
        };
        let ty = match usage {
            LambdaUse::Value => Type::Func(ft),
            LambdaUse::Coroutine => env_ty,
        };
        Some((
            TExpr {
                kind: make,
                ty,
                span,
            },
            func,
        ))
    }

    /// `start(fn() { ... })`: the lambda runs as a coroutine (and may wait).
    pub(super) fn check_coroutine_lambda(
        &mut self,
        l: &Lambda,
        span: Span,
    ) -> Option<CoroutineLambda> {
        if !l.params.is_empty() {
            self.push_diag(
                Diagnostic::error("a lambda started as a coroutine takes no parameters", span)
                    .with_note("it can use the variables around it: `start(fn() { wait(t); hit(target) })`"),
            );
            return None;
        }
        let (env, func) = self.check_lambda(l, span, None, LambdaUse::Coroutine)?;
        if self.funcs[func as usize].ret != Type::Unit {
            self.error(
                "a lambda started as a coroutine cannot return a value",
                span,
            );
            return None;
        }
        Some(CoroutineLambda { func, env })
    }

    /// Declares a parameter that is not visible to source code.
    fn declare_hidden(&mut self, name: &Ident, ty: Type) -> LocalId {
        let id = self.next_local;
        self.next_local += 1;
        self.local_info.push((name.name.clone(), Some(ty)));
        self.local_decls.push((name.span, BindingKind::Param));
        self.local_used.push(true);
        self.local_removal.push(None);
        id
    }

    /// Declares the copy of a captured variable inside a lambda. Its uses
    /// resolve to the original declaration for tooling (rename, go to
    /// definition).
    fn declare_capture(&mut self, name: &str, ty: Type, decl: Span, kind: BindingKind) -> LocalId {
        let id = self.next_local;
        self.next_local += 1;
        let depth = self.depth();
        self.local_info.push((name.to_string(), Some(ty.clone())));
        self.local_decls.push((decl, kind));
        self.local_used.push(true);
        self.local_removal.push(None);
        self.bindings
            .entry(name.to_string())
            .or_default()
            .push(Binding {
                id,
                ty: Some(ty),
                kind: BindingKind::Capture,
                depth,
            });
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(name.to_string());
        }
        id
    }

    /// A function creating the values of a lambda that captures function
    /// values: it counts their nesting and fails past [`MAX_FN_NESTING`].
    fn lambda_ctor(
        &mut self,
        env: &Rc<StructType>,
        st_idx: u32,
        tag: i64,
        captures: &[(String, LocalId, Type, Span, BindingKind)],
        name: &str,
        span: Span,
    ) -> u32 {
        let func = u32::try_from(self.funcs.len()).unwrap_or(u32::MAX);
        let env_ty = Type::Struct(Rc::clone(env));
        self.funcs.push(FuncSig {
            params: captures.iter().map(|c| Some(c.2.clone())).collect(),
            ret: env_ty.clone(),
            name: format!("{}{name}.new", self.unit().prefix),
        });
        let n = u32::try_from(captures.len()).unwrap_or(u32::MAX);
        let depth_local = n;
        let int = |v: i64| TExpr {
            kind: TExprKind::Const(Value::Int(v)),
            ty: Type::Int,
            span,
        };
        let local = |id: LocalId, ty: &Type| TExpr {
            kind: TExprKind::Local(id),
            ty: ty.clone(),
            span,
        };
        let depth_of = |id: LocalId, ty: &Type| TExpr {
            kind: TExprKind::Field(Box::new(local(id, ty)), 1),
            ty: Type::Int,
            span,
        };
        let mut body = vec![TStmt::Let {
            local: depth_local,
            init: int(1),
        }];
        for (i, c) in captures.iter().enumerate() {
            if !matches!(c.2, Type::Func(_)) {
                continue;
            }
            let id = u32::try_from(i).unwrap_or(u32::MAX);
            body.push(TStmt::If {
                branches: vec![(
                    TExpr {
                        kind: TExprKind::Binary(
                            BinOp::GeInt,
                            Box::new(depth_of(id, &c.2)),
                            Box::new(local(depth_local, &Type::Int)),
                        ),
                        ty: Type::Bool,
                        span,
                    },
                    vec![TStmt::Assign {
                        place: TPlace::Local(depth_local),
                        value: TExpr {
                            kind: TExprKind::Binary(
                                BinOp::AddInt,
                                Box::new(depth_of(id, &c.2)),
                                Box::new(int(1)),
                            ),
                            ty: Type::Int,
                            span,
                        },
                        span,
                    }],
                )],
                else_block: None,
            });
        }
        body.push(TStmt::If {
            branches: vec![(
                TExpr {
                    kind: TExprKind::Binary(
                        BinOp::GtInt,
                        Box::new(local(depth_local, &Type::Int)),
                        Box::new(int(MAX_FN_NESTING)),
                    ),
                    ty: Type::Bool,
                    span,
                },
                vec![TStmt::Expr(TExpr {
                    kind: TExprKind::CallBuiltin(
                        Builtin::AssertMsg,
                        vec![
                            TExpr {
                                kind: TExprKind::Const(Value::Bool(false)),
                                ty: Type::Bool,
                                span,
                            },
                            TExpr {
                                kind: TExprKind::Const(Value::str(&format!(
                                    "function values nest too deeply (a lambda capturing a lambda capturing a lambda... more than {MAX_FN_NESTING} levels); keep state in variables instead of chains of lambdas"
                                ))),
                                ty: Type::Str,
                                span,
                            },
                        ],
                    ),
                    ty: Type::Unit,
                    span,
                })],
            )],
            else_block: None,
        });
        let mut fields = vec![int(tag), local(depth_local, &Type::Int)];
        fields.extend(
            captures
                .iter()
                .enumerate()
                .map(|(i, c)| local(u32::try_from(i).unwrap_or(u32::MAX), &c.2)),
        );
        body.push(TStmt::Return(
            Some(TExpr {
                kind: TExprKind::NewStruct(st_idx, fields),
                ty: env_ty.clone(),
                span,
            }),
            span,
        ));
        let mut locals: Vec<(String, Option<Type>)> = captures
            .iter()
            .map(|c| (c.0.clone(), Some(c.2.clone())))
            .collect();
        locals.push(("nesting".to_string(), Some(Type::Int)));
        let tf = TFunction {
            name: format!("{}{name}.new", self.unit().prefix),
            path: Rc::clone(&self.unit().path),
            params: captures.iter().map(|c| c.2.clone()).collect(),
            ret: env_ty,
            body,
            span,
            keep_receiver: false,
            locals,
            suspends: false,
        };
        self.extra_fns.push((func, tf));
        func
    }

    /// Builds the dispatcher of every function type used (after every
    /// unit is checked, when all targets are known).
    pub(super) fn build_dispatchers(&mut self) {
        let dispatch = std::mem::take(&mut self.fn_dispatch);
        for d in &dispatch {
            let ft_ty = Type::Func(Rc::clone(&d.ty));
            let span = Span::default();
            let f = TExpr {
                kind: TExprKind::Local(0),
                ty: ft_ty.clone(),
                span,
            };
            let args: Vec<TExpr> =
                d.ty.params
                    .iter()
                    .enumerate()
                    .map(|(i, t)| TExpr {
                        kind: TExprKind::Local(u32::try_from(i + 1).unwrap_or(u32::MAX)),
                        ty: t.clone(),
                        span,
                    })
                    .collect();
            let arms: Vec<(Vec<Value>, Vec<TStmt>)> = d
                .targets
                .iter()
                .enumerate()
                .map(|(tag, &(func, lambda))| {
                    let mut a = args.clone();
                    if lambda {
                        a.push(f.clone());
                    }
                    let call = TExpr {
                        kind: TExprKind::Call(func, a),
                        ty: d.ty.ret.clone(),
                        span,
                    };
                    let stmts = if d.ty.ret == Type::Unit {
                        vec![TStmt::Expr(call), TStmt::Return(None, span)]
                    } else {
                        vec![TStmt::Return(Some(call), span)]
                    };
                    (
                        vec![Value::Int(i64::try_from(tag).unwrap_or(i64::MAX))],
                        stmts,
                    )
                })
                .collect();
            let fail = TStmt::Expr(TExpr {
                kind: TExprKind::CallBuiltin(
                    Builtin::AssertMsg,
                    vec![
                        TExpr {
                            kind: TExprKind::Const(Value::Bool(false)),
                            ty: Type::Bool,
                            span,
                        },
                        TExpr {
                            kind: TExprKind::Const(Value::str(UNSET_FN_MESSAGE)),
                            ty: Type::Str,
                            span,
                        },
                    ],
                ),
                ty: Type::Unit,
                span,
            });
            let mut default = vec![fail];
            if d.ty.ret == Type::Unit {
                default.push(TStmt::Return(None, span));
            } else {
                let v = self.default_expr(&d.ty.ret, span);
                default.push(TStmt::Return(Some(v), span));
            }
            let body = vec![TStmt::MatchValue {
                value: TExpr {
                    kind: TExprKind::Field(Box::new(f.clone()), 0),
                    ty: Type::Int,
                    span,
                },
                arms,
                default: Some(default),
                span,
            }];
            let mut params = vec![ft_ty.clone()];
            params.extend(d.ty.params.iter().cloned());
            let mut locals = vec![("f".to_string(), Some(ft_ty.clone()))];
            locals.extend(
                d.ty.params
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (format!("arg{i}"), Some(t.clone()))),
            );
            let tf = TFunction {
                name: ft_ty.to_string(),
                path: Rc::clone(&self.units[0].path),
                params,
                ret: d.ty.ret.clone(),
                body,
                span,
                keep_receiver: false,
                locals,
                suspends: false,
            };
            self.extra_fns.push((d.func, tf));
        }
        self.fn_dispatch = dispatch;
    }
}

/// Names declared in the scopes of a lambda body being walked.
#[derive(Default)]
struct Scopes {
    stack: Vec<HashSet<String>>,
}

impl Scopes {
    fn declared(&self, name: &str) -> bool {
        self.stack.iter().any(|s| s.contains(name))
    }

    fn declare(&mut self, name: &str) {
        if let Some(s) = self.stack.last_mut() {
            s.insert(name.to_string());
        }
    }
}

fn note(name: &str, scopes: &Scopes, out: &mut Vec<String>) {
    if !scopes.declared(name) && !out.iter().any(|n| n == name) {
        out.push(name.to_string());
    }
}

/// The names a lambda's body uses that it does not declare itself (in
/// order of first use): its candidate captures.
fn free_names_lambda(l: &Lambda, scopes: &mut Scopes, out: &mut Vec<String>) {
    scopes
        .stack
        .push(l.params.iter().map(|p| p.name.name.clone()).collect());
    match &l.body {
        LambdaBody::Block(b) => free_names_block(b, scopes, out),
        LambdaBody::Expr(e) => free_names_expr(e, scopes, out),
    }
    scopes.stack.pop();
}

fn free_names_block(b: &Block, scopes: &mut Scopes, out: &mut Vec<String>) {
    scopes.stack.push(HashSet::new());
    for s in &b.stmts {
        free_names_stmt(s, scopes, out);
    }
    scopes.stack.pop();
}

fn free_names_stmt(s: &Stmt, scopes: &mut Scopes, out: &mut Vec<String>) {
    match &s.kind {
        StmtKind::Let { name, init, .. } => {
            if let Some(e) = init {
                free_names_expr(e, scopes, out);
            }
            scopes.declare(&name.name);
        }
        StmtKind::Assign { target, value, .. } => {
            free_names_expr(target, scopes, out);
            free_names_expr(value, scopes, out);
        }
        StmtKind::Expr(e) => free_names_expr(e, scopes, out),
        StmtKind::Return(e) => {
            if let Some(e) = e {
                free_names_expr(e, scopes, out);
            }
        }
        StmtKind::If {
            branches,
            else_block,
        } => {
            for (c, b) in branches {
                free_names_expr(c, scopes, out);
                free_names_block(b, scopes, out);
            }
            if let Some(b) = else_block {
                free_names_block(b, scopes, out);
            }
        }
        StmtKind::While { cond, body } => {
            free_names_expr(cond, scopes, out);
            free_names_block(body, scopes, out);
        }
        StmtKind::For {
            var,
            second,
            iter,
            body,
        } => {
            match iter {
                ForIter::Range(a, b) => {
                    free_names_expr(a, scopes, out);
                    free_names_expr(b, scopes, out);
                }
                ForIter::SteppedRange { start, end, step } => {
                    free_names_expr(start, scopes, out);
                    free_names_expr(end, scopes, out);
                    free_names_expr(step, scopes, out);
                }
                ForIter::Each(e) => free_names_expr(e, scopes, out),
            }
            let mut names = HashSet::new();
            names.insert(var.name.clone());
            if let Some(s) = second {
                names.insert(s.name.clone());
            }
            scopes.stack.push(names);
            free_names_block(body, scopes, out);
            scopes.stack.pop();
        }
        StmtKind::Match { value, arms } => {
            free_names_expr(value, scopes, out);
            for arm in arms {
                let mut names = HashSet::new();
                for p in &arm.patterns {
                    if let PatternKind::Variant {
                        bindings: Some(b), ..
                    } = &p.kind
                    {
                        names.extend(b.iter().map(|i| i.name.clone()));
                    }
                }
                scopes.stack.push(names);
                free_names_block(&arm.body, scopes, out);
                scopes.stack.pop();
            }
        }
        StmtKind::Block(b) => free_names_block(b, scopes, out),
        StmtKind::Break | StmtKind::Continue => {}
    }
}

fn free_names_expr(e: &Expr, scopes: &mut Scopes, out: &mut Vec<String>) {
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::SelfRef => {}
        ExprKind::Ident(name) => note(name, scopes, out),
        ExprKind::Unary(_, a) => free_names_expr(a, scopes, out),
        ExprKind::Binary(_, a, b) => {
            free_names_expr(a, scopes, out);
            free_names_expr(b, scopes, out);
        }
        ExprKind::Call { callee, args, .. } => {
            note(&callee.name, scopes, out);
            for a in args {
                free_names_expr(a, scopes, out);
            }
        }
        ExprKind::CallValue { callee, args } => {
            free_names_expr(callee, scopes, out);
            for a in args {
                free_names_expr(a, scopes, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            free_names_expr(receiver, scopes, out);
            for a in args {
                free_names_expr(a, scopes, out);
            }
        }
        ExprKind::Field { object, .. } => free_names_expr(object, scopes, out),
        ExprKind::Index { object, index } => {
            free_names_expr(object, scopes, out);
            free_names_expr(index, scopes, out);
        }
        ExprKind::Array(items) => {
            for a in items {
                free_names_expr(a, scopes, out);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (name, value) in fields {
                match value {
                    Some(v) => free_names_expr(v, scopes, out),
                    None => note(&name.name, scopes, out),
                }
            }
        }
        ExprKind::Map(entries) => {
            for (k, v) in entries {
                free_names_expr(k, scopes, out);
                free_names_expr(v, scopes, out);
            }
        }
        ExprKind::Format(parts) => {
            for p in parts {
                if let FormatPart::Expr { expr, .. } = p {
                    free_names_expr(expr, scopes, out);
                }
            }
        }
        ExprKind::Lambda(l) => free_names_lambda(l, scopes, out),
    }
}
