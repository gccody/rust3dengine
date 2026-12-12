//! Coroutines: `wait*`, `start`, `stop_coroutines` and `coroutine`
//! handles, and the pass that finds which functions can suspend.
//!
//! A function *suspends* when it waits (`wait`, `wait_realtime`,
//! `wait_frames`, `wait_until`, `wait_signal`) or calls a function that
//! does. That is inferred, not declared: there is no `async` keyword to
//! forget. A suspending function only ever runs inside a coroutine, so the
//! places where a coroutine cannot begin are where the checker reports
//! it, pointing at the wait that makes the function suspend:
//!
//! * hooks the host declared as not waiting (`on_update` runs every frame:
//!   a wait there would start a new coroutine 60 times a second);
//! * struct and enum methods (a `mut fn` receiver is written back when the
//!   call returns, which a suspended call never does);
//! * global initializers;
//! * `pub fn`s that return a value (another script calling one gets its
//!   result at once, so it cannot wait first).
//!
//! Everything else that suspends — `on_start`, event hooks, message
//! handlers, signal targets, `pub fn`s — runs as a coroutine when the
//! host calls it (see `Instance`), and a function given to `start(f)` is
//! a coroutine whether it suspends or not.

use super::{Checker, Expr, ExprKind};
use crate::ast::Ident;
use crate::bytecode::{CoOp, WaitKind};
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use crate::tir::{TExpr, TExprKind, TFunction, TGlobal, TGlobalInit, TPlace, TStmt};
use crate::types::Type;
use std::rc::Rc;

/// Names of the coroutine builtins (reserved like `print`).
pub(crate) const COROUTINE_FUNCTIONS: &[&str] = &[
    "wait",
    "wait_realtime",
    "wait_frames",
    "wait_until",
    "wait_signal",
    "start",
    "stop_coroutines",
];

/// Why a function that suspends cannot (see the module docs).
#[derive(Clone, Debug)]
pub(super) enum NoWait {
    /// A hook the host declared as not waiting.
    Hook(String),
    /// A struct or enum method.
    Method,
    /// A `pub fn` returning a value.
    PubFnWithResult,
    /// A function used as a value (the name, or `lambda`).
    FnValue(String),
    /// A `test` block (the runner calls it and checks it at once).
    Test,
}

/// A function that must not suspend, found while checking declarations.
#[derive(Clone, Debug)]
pub(super) struct NoWaitFn {
    pub(super) func: u32,
    pub(super) unit: usize,
    pub(super) span: Span,
    pub(super) why: NoWait,
}

/// What makes a function suspend: a wait at `span`, or a call at `span`
/// of function `callee`, which suspends.
#[derive(Clone, Copy, Debug)]
struct Cause {
    span: Span,
    callee: Option<u32>,
}

impl<C> Checker<'_, C> {
    /// `wait(...)`, `start(...)` and the other coroutine builtins; `None`
    /// if `name` is not one of them.
    pub(super) fn check_coroutine_call(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TExpr> {
        if !COROUTINE_FUNCTIONS.contains(&name) {
            return None;
        }
        if self.const_context {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return Some(self.const_call_error(name, span));
        }
        let unit = |kind| TExpr {
            kind,
            ty: Type::Unit,
            span,
        };
        Some(match name {
            "wait" | "wait_realtime" | "wait_frames" => {
                let (kind, ty) = match name {
                    "wait" => (WaitKind::Seconds, Type::Float),
                    "wait_realtime" => (WaitKind::Realtime, Type::Float),
                    _ => (WaitKind::Frames, Type::Int),
                };
                let targs = self.check_args(args, std::slice::from_ref(&ty));
                if !self.arity_ok("function", name, 1, args.len(), span)
                    || targs.iter().any(TExpr::is_error)
                {
                    return Some(TExpr::error(span));
                }
                let arg = targs.into_iter().next()?;
                unit(TExprKind::Wait(kind as u8, Box::new(arg)))
            }
            "wait_until" => {
                let targs = self.check_args(args, &[Type::Bool]);
                if !self.arity_ok("function", name, 1, args.len(), span)
                    || targs.iter().any(TExpr::is_error)
                {
                    return Some(TExpr::error(span));
                }
                let arg = targs.into_iter().next()?;
                unit(TExprKind::WaitUntil(Box::new(arg)))
            }
            "wait_signal" => self.check_wait_signal(args, span),
            "start" => self.check_start(args, span),
            _ => {
                // stop_coroutines()
                if !self.arity_ok("function", name, 0, args.len(), span) {
                    for a in args {
                        let _ = self.check_expr(a, None);
                    }
                    return Some(TExpr::error(span));
                }
                unit(TExprKind::CoOp(CoOp::StopAll as u8, None))
            }
        })
    }

    /// `wait_signal(opened)` or `wait_signal(h.opened)`.
    fn check_wait_signal(&mut self, args: &[Expr], span: Span) -> TExpr {
        let [arg] = args else {
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "`wait_signal` takes 1 argument (a signal), found {}",
                        args.len()
                    ),
                    span,
                )
                .with_note("example: `wait_signal(opened)` or `wait_signal(door.opened)`"),
            );
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        };
        let sig = match &arg.kind {
            ExprKind::Ident(name) => self.own_signal(name).inspect(|_| {
                self.sym_signal_use(name, arg.span);
            }),
            ExprKind::Field { .. } => {
                self.allow_signal_ref = true;
                let e = self.check_expr(arg, None);
                self.allow_signal_ref = false;
                match e.kind {
                    TExprKind::SignalRef(i) => self
                        .pending_signals
                        .get_mut(i as usize)
                        .and_then(Option::take),
                    TExprKind::Error => return TExpr::error(span),
                    _ => None,
                }
            }
            _ => None,
        };
        let Some(sig) = sig else {
            if !matches!(arg.kind, ExprKind::Field { .. }) {
                let _ = self.check_expr(arg, None);
            }
            self.push_diag(
                Diagnostic::error("`wait_signal` expects a signal", arg.span).with_note(
                    "name a signal of this script (`opened`) or of a handle (`door.opened`)",
                ),
            );
            return TExpr::error(span);
        };
        let entity = sig.source.unwrap_or(TExpr {
            kind: TExprKind::SelfEntity,
            ty: Type::Entity,
            span,
        });
        let key = (sig.script, Rc::from(sig.name.as_str()));
        let idx = match self.wait_signals.iter().position(|s| *s == key) {
            Some(i) => i,
            None => {
                self.wait_signals.push(key);
                self.wait_signals.len() - 1
            }
        };
        if idx > usize::from(u16::MAX) {
            self.error("too many different signals awaited", span);
            return TExpr::error(span);
        }
        TExpr {
            kind: TExprKind::WaitSignal(Box::new(entity), u32::try_from(idx).unwrap_or(0)),
            ty: Type::Unit,
            span,
        }
    }

    /// `start(f, args...)`: `f` names a function of this file.
    fn check_start(&mut self, args: &[Expr], span: Span) -> TExpr {
        let Some((first, rest)) = args.split_first() else {
            self.push_diag(
                Diagnostic::error("`start` takes a function and its arguments", span).with_note(
                    "example: `let h = start(blink, 3)` runs `fn blink(times: int)` as a coroutine",
                ),
            );
            return TExpr::error(span);
        };
        if let ExprKind::Lambda(l) = &first.kind {
            if let Some(rest) = rest.first() {
                for a in args.iter().skip(1) {
                    let _ = self.check_expr(a, None);
                }
                self.push_diag(
                    Diagnostic::error(
                        "a lambda started as a coroutine takes no arguments",
                        rest.span,
                    )
                    .with_note("it can use the variables around it directly"),
                );
                return TExpr::error(span);
            }
            let Some(co) = self.check_coroutine_lambda(l, first.span) else {
                return TExpr::error(span);
            };
            return TExpr {
                kind: TExprKind::StartCo(co.func, vec![co.env]),
                ty: Type::Coroutine,
                span,
            };
        }
        let names_fn = match &first.kind {
            ExprKind::Ident(name) => {
                self.lookup_local(name).is_none()
                    && !self
                        .lookup_global(name)
                        .is_some_and(|(_, g)| matches!(g.ty, Some(Type::Func(_))))
                    && self.unit().funcs.contains_key(name.as_str())
            }
            _ => false,
        };
        if !names_fn {
            // A function value: started through its type's dispatcher.
            let f = self.check_expr(first, None);
            if let Type::Func(ft) = &f.ty {
                let ft = Rc::clone(ft);
                let Some(call) = self.fn_value_start(f, &ft, rest, span) else {
                    return TExpr::error(span);
                };
                return call;
            }
            for a in rest {
                let _ = self.check_expr(a, None);
            }
            if !f.is_error() {
                self.push_diag(
                    Diagnostic::error("`start` expects a function", first.span)
                        .with_note("example: `start(blink, 3)` runs `fn blink(times: int)` as a coroutine; `start(fn() { wait(1.0); open() })` runs a lambda"),
                );
            }
            return TExpr::error(span);
        }
        let target = match &first.kind {
            ExprKind::Ident(name) => self.unit().funcs.get(name.as_str()).copied(),
            _ => None,
        };
        let Some(idx) = target else {
            if !matches!(&first.kind, ExprKind::Ident(n) if self.lookup_local(n).is_none() && self.is_message_overload(n))
            {
                let _ = self.check_expr(first, None);
            }
            for a in rest {
                let _ = self.check_expr(a, None);
            }
            self.push_diag(
                Diagnostic::error("`start` expects the name of a function of this file", first.span)
                    .with_note("example: `start(blink, 3)` runs `fn blink(times: int)` as a coroutine; methods and other scripts' functions cannot be started"),
            );
            return TExpr::error(span);
        };
        if let ExprKind::Ident(name) = &first.kind {
            if self.message_fns.len() > 1 && self.is_message_overload(name) {
                self.error(
                    "a message handler with several overloads cannot be started by name",
                    first.span,
                );
                return TExpr::error(span);
            }
            self.sym_fn_use(idx, first.span);
        }
        let sig = self.funcs[idx as usize].clone();
        let params: Vec<Type> = sig
            .params
            .iter()
            .map(|p| p.clone().unwrap_or(Type::Unit))
            .collect();
        let targs = self.check_args(rest, &params);
        if !self.arity_ok("function", &sig.name, params.len(), rest.len(), span)
            || targs.iter().any(TExpr::is_error)
            || sig.params.iter().any(Option::is_none)
        {
            return TExpr::error(span);
        }
        TExpr {
            kind: TExprKind::StartCo(idx, targs),
            ty: Type::Coroutine,
            span,
        }
    }

    /// `h.running()` and `h.stop()` on a `coroutine` handle.
    pub(super) fn check_coroutine_method(
        &mut self,
        recv: TExpr,
        method: &Ident,
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        let (op, ty) = match method.name.as_str() {
            "running" => (CoOp::Running, Type::Bool),
            "stop" => (CoOp::Stop, Type::Unit),
            other => {
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                let mut d = Diagnostic::error(
                    format!("unknown method `{other}` on type `coroutine`"),
                    method.span,
                )
                .with_note("coroutine handles have `running()` and `stop()`");
                if let Some(s) = crate::suggest::did_you_mean(other, ["running", "stop"]) {
                    d = d
                        .with_note(format!("help: did you mean `{s}`?"))
                        .with_replacement(s);
                }
                self.push_diag(d);
                return TExpr::error(span);
            }
        };
        if self.const_context {
            return self.const_call_error(&method.name, span);
        }
        if !self.arity_ok("method", &method.name, 0, args.len(), span) {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        }
        TExpr {
            kind: TExprKind::CoOp(op as u8, Some(Box::new(recv))),
            ty,
            span,
        }
    }

    /// Marks every function that suspends and reports those that must not
    /// (see the module docs).
    pub(super) fn suspension_pass(
        &mut self,
        functions: &mut [Option<TFunction>],
        no_wait: &[NoWaitFn],
        globals: &[TGlobal],
    ) {
        let n = functions.len();
        // Direct causes and call edges.
        let mut cause: Vec<Option<Cause>> = vec![None; n];
        let mut calls: Vec<Vec<(u32, Span)>> = vec![Vec::new(); n];
        for (i, f) in functions.iter().enumerate() {
            let Some(f) = f else { continue };
            visit_stmts(&f.body, &mut |e| match &e.kind {
                TExprKind::Wait(..) | TExprKind::WaitUntil(_) | TExprKind::WaitSignal(..) => {
                    if cause[i].is_none() {
                        cause[i] = Some(Cause {
                            span: e.span,
                            callee: None,
                        });
                    }
                }
                TExprKind::Call(g, _) => calls[i].push((*g, e.span)),
                TExprKind::CallMut { func, .. } => calls[i].push((*func, e.span)),
                _ => {}
            });
        }
        // Propagate to callers until nothing changes (call graphs are
        // small; each round marks at least one function or stops).
        loop {
            let mut changed = false;
            for i in 0..n {
                if cause[i].is_some() {
                    continue;
                }
                if let Some(&(g, span)) = calls[i]
                    .iter()
                    .find(|(g, _)| cause.get(*g as usize).is_some_and(Option::is_some))
                {
                    cause[i] = Some(Cause {
                        span,
                        callee: Some(g),
                    });
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        for (i, f) in functions.iter_mut().enumerate() {
            if let Some(f) = f {
                f.suspends = cause[i].is_some();
            }
        }
        let names: Vec<String> = functions
            .iter()
            .map(|f| f.as_ref().map_or_else(String::new, |f| f.name.clone()))
            .collect();
        let explain = |i: u32| -> String {
            match cause.get(i as usize).copied().flatten() {
                Some(Cause { span, callee: None }) => {
                    format!("it waits on line {}", span.line)
                }
                Some(Cause {
                    span,
                    callee: Some(g),
                }) => format!(
                    "it calls `{}` on line {}, which waits",
                    names.get(g as usize).map_or("?", String::as_str),
                    span.line
                ),
                None => String::new(),
            }
        };
        let saved = self.cur;
        for nw in no_wait {
            if cause.get(nw.func as usize).is_none_or(Option::is_none) {
                continue;
            }
            let why = explain(nw.func);
            let d = match &nw.why {
                NoWait::Hook(name) => Diagnostic::error(
                    format!("`{name}` cannot wait: {why}"),
                    nw.span,
                )
                .with_note(format!(
                    "`{name}` runs every time the engine calls it and must finish right away; start a coroutine instead: `start(my_sequence)` (in `on_start`, or once when something happens)"
                )),
                NoWait::Test => Diagnostic::error(
                    format!("a test cannot wait: {why}"),
                    nw.span,
                )
                .with_note("a test runs to its end at once; call the steps a coroutine would take yourself (for example the function it waits in, or `on_update(0.5)`)"),
                NoWait::Method => Diagnostic::error(
                    format!("a method cannot wait: {why}"),
                    nw.span,
                )
                .with_note("move the waiting part into a function of the script and `start` it"),
                NoWait::PubFnWithResult => Diagnostic::error(
                    format!("a `pub fn` that returns a value cannot wait: {why}"),
                    nw.span,
                )
                .with_note("other scripts get its result at once; return nothing (it then runs as a coroutine) or move the waiting part into a function it `start`s"),
                NoWait::FnValue(name) if name == "lambda" => Diagnostic::error(
                    format!("a lambda used as a value cannot wait: {why}"),
                    nw.span,
                )
                .with_note("function values are called from anywhere and must finish at once; to run a lambda as a coroutine, start it: `start(fn() { ... })`"),
                NoWait::FnValue(name) => Diagnostic::error(
                    format!("`{name}` cannot be used as a value: {why}"),
                    nw.span,
                )
                .with_note(format!("function values are called from anywhere and must finish at once; run it as a coroutine instead: `start({name})`")),
            };
            self.enter_unit(nw.unit);
            self.push_diag(d);
        }
        // Global initializers run when the instance is created.
        self.enter_unit(0);
        for g in globals {
            let TGlobalInit::Expr(e) = &g.init else {
                continue;
            };
            let mut found = None;
            visit_expr(e, &mut |x| {
                if let TExprKind::Call(f, _) | TExprKind::CallMut { func: f, .. } = &x.kind
                    && found.is_none()
                    && cause.get(*f as usize).is_some_and(Option::is_some)
                {
                    found = Some((*f, x.span));
                }
            });
            if let Some((f, span)) = found {
                let d = Diagnostic::error(
                    format!(
                        "the initializer of `{}` calls `{}`, which waits",
                        g.name,
                        names.get(f as usize).map_or("?", String::as_str)
                    ),
                    span,
                )
                .with_note("global initializers run once when the script starts and cannot wait; set the variable in `on_start` instead");
                self.push_diag(d);
            }
        }
        self.enter_unit(saved);
    }
}

/// Calls `f` on `e` and every expression inside it.
pub(super) fn visit_expr(e: &TExpr, f: &mut dyn FnMut(&TExpr)) {
    f(e);
    let all = |xs: &[TExpr], f: &mut dyn FnMut(&TExpr)| {
        for x in xs {
            visit_expr(x, f);
        }
    };
    match &e.kind {
        TExprKind::Const(_)
        | TExprKind::Local(_)
        | TExprKind::Global(_)
        | TExprKind::SelfEntity
        | TExprKind::SignalRef(_)
        | TExprKind::FnRef(_)
        | TExprKind::Error => {}
        TExprKind::IntToFloat(a)
        | TExprKind::Unary(_, a)
        | TExprKind::Comp(a, _)
        | TExprKind::Field(a, _)
        | TExprKind::Broadcast(a)
        | TExprKind::Wait(_, a)
        | TExprKind::WaitUntil(a)
        | TExprKind::WaitSignal(a, _) => visit_expr(a, f),
        TExprKind::CoOp(_, a) => {
            if let Some(a) = a {
                visit_expr(a, f);
            }
        }
        TExprKind::Binary(_, a, b)
        | TExprKind::And(a, b)
        | TExprKind::Or(a, b)
        | TExprKind::Index(a, b)
        | TExprKind::MapGet(a, b)
        | TExprKind::Send(a, b) => {
            visit_expr(a, f);
            visit_expr(b, f);
        }
        TExprKind::Call(_, xs)
        | TExprKind::CallHost(_, xs)
        | TExprKind::CallBuiltin(_, xs)
        | TExprKind::Print(xs)
        | TExprKind::Array(xs)
        | TExprKind::NewStruct(_, xs)
        | TExprKind::NewVariant(_, _, xs)
        | TExprKind::Format(xs)
        | TExprKind::StartCo(_, xs) => all(xs, f),
        TExprKind::NewMap(kv) => {
            for (k, v) in kv {
                visit_expr(k, f);
                visit_expr(v, f);
            }
        }
        TExprKind::CallMut { place, args, .. } => {
            visit_place(place, f);
            all(args, f);
        }
    }
}

fn visit_place(p: &TPlace, f: &mut dyn FnMut(&TExpr)) {
    match p {
        TPlace::Local(_) | TPlace::Global(_) => {}
        TPlace::Index { array, index } => {
            visit_expr(array, f);
            visit_expr(index, f);
        }
        TPlace::Prop { object, .. } => visit_expr(object, f),
        TPlace::Comp { inner, .. } | TPlace::Field { inner, .. } => visit_place(inner, f),
        TPlace::MapEntry { map, key } => {
            visit_expr(map, f);
            visit_expr(key, f);
        }
    }
}

/// Calls `f` on every expression of `stmts`.
pub(super) fn visit_stmts(stmts: &[TStmt], f: &mut dyn FnMut(&TExpr)) {
    for s in stmts {
        match s {
            TStmt::Let { init, .. } => visit_expr(init, f),
            TStmt::Assign { place, value, .. } => {
                visit_place(place, f);
                visit_expr(value, f);
            }
            TStmt::Compound { place, rhs, .. } => {
                visit_place(place, f);
                visit_expr(rhs, f);
            }
            TStmt::Expr(e) => visit_expr(e, f),
            TStmt::If {
                branches,
                else_block,
            } => {
                for (c, b) in branches {
                    visit_expr(c, f);
                    visit_stmts(b, f);
                }
                if let Some(b) = else_block {
                    visit_stmts(b, f);
                }
            }
            TStmt::While { cond, body } => {
                visit_expr(cond, f);
                visit_stmts(body, f);
            }
            TStmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                visit_expr(start, f);
                visit_expr(end, f);
                if let Some(s) = step {
                    visit_expr(s, f);
                }
                visit_stmts(body, f);
            }
            TStmt::ForEach { array, body, .. } => {
                visit_expr(array, f);
                visit_stmts(body, f);
            }
            TStmt::ForMap { map, body, .. } => {
                visit_expr(map, f);
                visit_stmts(body, f);
            }
            TStmt::MatchEnum {
                value,
                arms,
                default,
                ..
            } => {
                visit_expr(value, f);
                for a in arms {
                    visit_stmts(&a.body, f);
                }
                if let Some(d) = default {
                    visit_stmts(d, f);
                }
            }
            TStmt::MatchValue {
                value,
                arms,
                default,
                ..
            } => {
                visit_expr(value, f);
                for (_, b) in arms {
                    visit_stmts(b, f);
                }
                if let Some(d) = default {
                    visit_stmts(d, f);
                }
            }
            TStmt::Return(e, _) => {
                if let Some(e) = e {
                    visit_expr(e, f);
                }
            }
            TStmt::Break(_) | TStmt::Continue(_) => {}
            TStmt::Block(b) => visit_stmts(b, f),
        }
    }
}
