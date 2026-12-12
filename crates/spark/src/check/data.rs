//! Structs, enums, maps, format strings, messages and user-defined method
//! calls.

use super::decl::StaticPath;
use super::{
    Checker, MethodSym, NamedType, PlaceUse, const_eval, did_you_mean, int_to_float, unify_numeric,
    with_suggestion,
};
use crate::ast::{Expr, FormatPart, Ident, TypeExpr};
use crate::builtins::Builtin;
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use crate::symbols::SymbolKind;
use crate::tir::{TExpr, TExprKind};
use crate::types::{EnumType, StructType, Type};
use crate::value::Value;
use std::collections::HashSet;
use std::rc::Rc;

impl<'r, C> Checker<'r, C> {
    /// Folds `e` to a constant when possible (struct and enum literals of
    /// constants, format strings of constants).
    fn fold(e: TExpr) -> TExpr {
        match const_eval(&e) {
            Some(v) if !matches!(v, Value::Array(_) | Value::Map(_)) => TExpr {
                kind: TExprKind::Const(v),
                ..e
            },
            _ => e,
        }
    }

    // ------------------------------------------------------------------
    // Static paths: `util.MAX`, `State.Idle`, `util.f(...)`, `State.Hit(x)`
    // ------------------------------------------------------------------

    pub(super) fn check_static_member(
        &mut self,
        res: StaticPath,
        object: &Expr,
        field: &Ident,
        span: Span,
    ) -> TExpr {
        match res {
            StaticPath::Module(u) => {
                let module = expr_name(object);
                if let Some(c) = self.units[u].consts.get(&field.name).cloned() {
                    self.sym_const_use(u, &field.name, field.span);
                    return TExpr {
                        kind: TExprKind::Const(c.value),
                        ty: c.ty,
                        span,
                    };
                }
                if self.failed_units[u] {
                    // Already reported at the import.
                } else if self.units[u].funcs.contains_key(&field.name) {
                    self.error(
                        format!(
                            "`{module}.{0}` is a function; call it with `{module}.{0}(...)`",
                            field.name
                        ),
                        span,
                    );
                } else if self.units[u].types.contains_key(&field.name) {
                    self.error(
                        format!("`{module}.{}` is a type, not a value", field.name),
                        span,
                    );
                } else {
                    let unit = &self.units[u];
                    let cands: Vec<&str> = unit
                        .consts
                        .keys()
                        .chain(unit.funcs.keys())
                        .chain(unit.types.keys())
                        .map(String::as_str)
                        .collect();
                    let suggestion = did_you_mean(&field.name, cands);
                    self.push_diag(with_suggestion(
                        Diagnostic::error(
                            format!("module `{module}` has no constant named `{}`", field.name),
                            field.span,
                        ),
                        suggestion,
                    ));
                }
                TExpr::error(span)
            }
            StaticPath::Type(NamedType::Enum(e)) => {
                let Some(tag) = self.variant_tag(&e, field) else {
                    return TExpr::error(span);
                };
                let v = &e.variants[tag as usize];
                if !v.fields.is_empty() {
                    self.push_diag(Diagnostic::error(
                        format!(
                            "variant `{}.{}` holds {} and must be constructed with `{}.{}(...)`",
                            e.name,
                            v.name,
                            super::plural(v.fields.len(), "value"),
                            e.name,
                            v.name
                        ),
                        span,
                    ));
                    return TExpr::error(span);
                }
                TExpr {
                    kind: TExprKind::Const(e.make(tag, &[])),
                    ty: Type::Enum(e),
                    span,
                }
            }
            StaticPath::Type(NamedType::Struct(s)) => {
                self.push_diag(
                    Diagnostic::error(
                        format!("`{}` is a struct type, not a value", s.name),
                        span,
                    )
                    .with_note(format!(
                        "help: create a value with `{} {{ ... }}`; methods are called on values",
                        s.name
                    )),
                );
                TExpr::error(span)
            }
        }
    }

    pub(super) fn check_static_call(
        &mut self,
        res: StaticPath,
        receiver: &Expr,
        method: &Ident,
        type_args: &[TypeExpr],
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        if !matches!(res, StaticPath::Module(_)) {
            self.deny_type_args(&method.name, type_args);
        }
        match res {
            StaticPath::Module(u) => {
                let module = expr_name(receiver);
                let qualified = format!("{module}.{}", method.name);
                if let Some(id) = self.generic_fn_in(u, &method.name, args.len()) {
                    return self.call_generic_fn(
                        id,
                        &qualified,
                        type_args,
                        None,
                        args,
                        method.span,
                        span,
                    );
                }
                self.deny_type_args(&qualified, type_args);
                if let Some(&idx) = self.units[u].funcs.get(&method.name) {
                    self.sym_fn_use(idx, method.span);
                    if self.const_context {
                        return self.const_call_error(&qualified, span);
                    }
                    return self.call_script_fn(idx, &qualified, args, span);
                }
                if self.failed_units[u] {
                    for a in args {
                        let _ = self.check_expr(a, None);
                    }
                    return TExpr::error(span);
                }
                let unit = &self.units[u];
                let msg = if unit.types.contains_key(&method.name) {
                    format!("`{qualified}` is a type, not a function")
                } else {
                    format!("module `{module}` has no function named `{}`", method.name)
                };
                let cands: Vec<&str> = unit.funcs.keys().map(String::as_str).collect();
                let suggestion = did_you_mean(&method.name, cands);
                self.push_diag(with_suggestion(
                    Diagnostic::error(msg, method.span),
                    suggestion,
                ));
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                TExpr::error(span)
            }
            StaticPath::Type(NamedType::Enum(e)) => {
                let Some(tag) = self.variant_tag(&e, method) else {
                    for a in args {
                        let _ = self.check_expr(a, None);
                    }
                    return TExpr::error(span);
                };
                let fields = e.variants[tag as usize].fields.clone();
                let name = format!("{}.{}", e.name, method.name);
                if fields.is_empty() {
                    self.push_diag(
                        Diagnostic::error(format!("variant `{name}` holds no values"), span)
                            .with_note(format!("help: write `{name}` without parentheses")),
                    );
                    return TExpr::error(span);
                }
                let targs = self.check_args(args, &fields);
                if !self.arity_ok("variant", &name, fields.len(), args.len(), span)
                    || targs.iter().any(TExpr::is_error)
                    || fields.contains(&Type::Unit)
                {
                    return TExpr::error(span);
                }
                let ctor = self.ctor_index(&e, tag);
                Self::fold(TExpr {
                    kind: TExprKind::NewVariant(ctor, tag, targs),
                    ty: Type::Enum(e),
                    span,
                })
            }
            StaticPath::Type(NamedType::Struct(s)) => {
                let ty = Type::Struct(Rc::clone(&s));
                let example = s
                    .fields
                    .first()
                    .map_or_else(String::new, |f| format!(" {}: ... ", f.name));
                let help = if self.lookup_method(&ty, &method.name).is_some() {
                    format!(
                        "help: `{m}` is a method: create a value with `{n} {{{example}}}` and call `value.{m}(...)`",
                        n = s.name,
                        m = method.name
                    )
                } else if matches!(
                    &*method.name,
                    "new" | "create" | "make" | "init" | "default"
                ) {
                    format!(
                        "help: Spark has no constructors; create a value with a struct literal: `{} {{{example}}}` (omitted fields take their defaults)",
                        s.name
                    )
                } else {
                    format!(
                        "help: `{}` has no method `{}`; create values with `{} {{{example}}}`",
                        s.name, method.name, s.name
                    )
                };
                self.push_diag(
                    Diagnostic::error(
                        format!(
                            "`{}` is a struct type; methods are called on values",
                            s.name
                        ),
                        span,
                    )
                    .with_note(help),
                );
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                TExpr::error(span)
            }
        }
    }

    /// The tag of variant `name` of `e`, or an error with a suggestion.
    fn variant_tag(&mut self, e: &Rc<EnumType>, name: &Ident) -> Option<u32> {
        if let Some(i) = e.variant_index(&name.name) {
            if self.symbols.is_some() {
                let ty = Type::Enum(Rc::clone(e));
                self.sym_member_use(SymbolKind::Variant, &ty, &name.name, name.span);
            }
            return u32::try_from(i).ok();
        }
        let suggestion = did_you_mean(&name.name, e.variants.iter().map(|v| &*v.name));
        self.push_diag(with_suggestion(
            Diagnostic::error(
                format!("enum `{}` has no variant `{}`", e.name, name.name),
                name.span,
            ),
            suggestion,
        ));
        None
    }

    // ------------------------------------------------------------------
    // Struct literals
    // ------------------------------------------------------------------

    /// Resolves the type named by a struct literal path.
    fn resolve_struct_path(&mut self, path: &[Ident]) -> Option<Rc<StructType>> {
        let (named, display) = match path {
            [name] => (self.local_type(&name.name, name.span), name.name.clone()),
            [module, name] => {
                if let Some(&u) = self.unit().imports.get(&module.name) {
                    self.sym_module_use(u, module.span);
                }
                let Some(&u) = self.unit().imports.get(&module.name) else {
                    self.unknown_module(module);
                    return None;
                };
                (
                    self.units[u].types.get(&name.name).cloned(),
                    format!("{}.{}", module.name, name.name),
                )
            }
            _ => return None,
        };
        let last = path.last()?;
        if let Some(nt) = &named {
            self.sym_named_type(nt, last.span);
        }
        match named {
            Some(NamedType::Struct(s)) => Some(s),
            Some(NamedType::Enum(_)) => {
                self.push_diag(
                    Diagnostic::error(format!("`{display}` is an enum, not a struct"), last.span)
                        .with_note(format!("help: create a value with `{display}.Variant`")),
                );
                None
            }
            None if path.len() == 2
                && self
                    .unit()
                    .imports
                    .get(&path[0].name)
                    .is_some_and(|&u| self.failed_units[u]) =>
            {
                None
            }
            None => {
                let cands: Vec<String> = match path {
                    [_] => self
                        .unit()
                        .types
                        .iter()
                        .filter(|(_, t)| matches!(t, NamedType::Struct(_)))
                        .map(|(n, _)| n.clone())
                        .collect(),
                    _ => Vec::new(),
                };
                if path.len() == 1
                    && let Some(q) = self.imported_member(&last.name, super::decl::Member::Type)
                {
                    self.push_diag(
                        Diagnostic::error(format!("unknown struct `{display}`"), last.span)
                            .with_note(format!(
                                "help: did you mean `{q}`? Imported names need their module prefix"
                            ))
                            .with_replacement(q),
                    );
                    return None;
                }
                let suggestion = did_you_mean(&last.name, cands.iter().map(String::as_str));
                self.push_diag(with_suggestion(
                    Diagnostic::error(format!("unknown struct `{display}`"), last.span),
                    suggestion,
                ));
                None
            }
        }
    }

    pub(super) fn check_struct_lit(
        &mut self,
        path: &[Ident],
        type_args: &[TypeExpr],
        fields: &[(Ident, Option<Expr>)],
        expected: Option<&Type>,
        span: Span,
    ) -> TExpr {
        let st = match self.generic_struct_named(path) {
            Some(id) => {
                if let [module, _] = path
                    && let Some(&u) = self.unit().imports.get(&module.name)
                {
                    self.sym_module_use(u, module.span);
                }
                self.generic_struct_lit_type(id, path, type_args, expected)
            }
            None => {
                if let Some(first) = type_args.first() {
                    self.error(
                        "type arguments are only for generic structs (`struct Stack<T>`)",
                        first.span,
                    );
                }
                self.resolve_struct_path(path)
            }
        };
        let Some(st) = st else {
            for (_, e) in fields {
                if let Some(e) = e {
                    let _ = self.check_expr(e, None);
                }
            }
            return TExpr::error(span);
        };
        let mut values: Vec<Option<TExpr>> = vec![None; st.fields.len()];
        let mut seen = HashSet::new();
        let mut failed = false;
        for (name, value) in fields {
            let Some(idx) = st.field_index(&name.name) else {
                let suggestion = did_you_mean(&name.name, st.fields.iter().map(|f| &*f.name));
                self.push_diag(with_suggestion(
                    Diagnostic::error(
                        format!("struct `{}` has no field `{}`", st.name, name.name),
                        name.span,
                    ),
                    suggestion,
                ));
                if let Some(e) = value {
                    let _ = self.check_expr(e, None);
                }
                failed = true;
                continue;
            };
            if !seen.insert(idx) {
                self.error(
                    format!("field `{}` is initialized twice", name.name),
                    name.span,
                );
                failed = true;
                continue;
            }
            if self.symbols.is_some() {
                let ty = Type::Struct(Rc::clone(&st));
                self.sym_member_use(SymbolKind::Field, &ty, &name.name, name.span);
            }
            let fty = st.fields[idx].ty.clone();
            let t = match value {
                Some(e) => self.check_expr(e, Some(&fty)),
                None => self.check_ident(&name.name, name.span),
            };
            let t = self.coerce(t, &fty);
            failed |= t.is_error() || fty == Type::Unit;
            values[idx] = Some(t);
        }
        if failed {
            return TExpr::error(span);
        }
        let mut items = Vec::with_capacity(values.len());
        for (def, v) in st.fields.iter().zip(values) {
            items.push(match v {
                Some(v) => v,
                None if super::contains_container(&def.ty) => self.default_expr(&def.ty, span),
                None => TExpr {
                    kind: TExprKind::Const(def.default.clone()),
                    ty: def.ty.clone(),
                    span,
                },
            });
        }
        let idx = self.struct_type_index(&st);
        Self::fold(TExpr {
            kind: TExprKind::NewStruct(idx, items),
            ty: Type::Struct(st),
            span,
        })
    }

    // ------------------------------------------------------------------
    // Maps
    // ------------------------------------------------------------------

    pub(super) fn check_map_lit(
        &mut self,
        entries: &[(Expr, Expr)],
        expected: Option<&Type>,
        span: Span,
    ) -> TExpr {
        let expected = match expected {
            Some(Type::Map(kv)) => Some((**kv).clone()),
            _ => None,
        };
        if entries.is_empty() {
            return match expected {
                Some((k, v)) => TExpr {
                    kind: TExprKind::NewMap(Vec::new()),
                    ty: Type::map(k, v),
                    span,
                },
                None => {
                    self.error(
                        "cannot infer the type of an empty map; add a type annotation such as `var m: {str: int} = {}`",
                        span,
                    );
                    TExpr::error(span)
                }
            };
        }
        let (ek, ev) = match &expected {
            Some((k, v)) => (Some(k.clone()), Some(v.clone())),
            None => (None, None),
        };
        let keys: Vec<TExpr> = entries
            .iter()
            .map(|(k, _)| self.check_expr(k, ek.as_ref()))
            .collect();
        let vals: Vec<TExpr> = entries
            .iter()
            .map(|(_, v)| self.check_expr(v, ev.as_ref()))
            .collect();
        if keys.iter().chain(&vals).any(TExpr::is_error) {
            return TExpr::error(span);
        }
        let key_ty = ek.unwrap_or_else(|| keys[0].ty.clone());
        let val_ty = ev.unwrap_or_else(|| unify_numeric(&vals));
        if !key_ty.is_map_key() {
            self.push_diag(
                Diagnostic::error(format!("`{key_ty}` cannot be a map key"), keys[0].span)
                    .with_note("map keys must have type `int`, `str`, `bool` or `entity`"),
            );
            return TExpr::error(span);
        }
        if val_ty == Type::Unit {
            self.error("maps cannot contain `unit`", span);
            return TExpr::error(span);
        }
        let mut seen: Vec<&Value> = Vec::new();
        let mut pairs = Vec::with_capacity(keys.len());
        for (k, v) in keys.into_iter().zip(vals) {
            let k = self.coerce(k, &key_ty);
            let v = self.coerce(v, &val_ty);
            if k.is_error() || v.is_error() {
                return TExpr::error(span);
            }
            pairs.push((k, v));
        }
        for (k, _) in &pairs {
            if let TExprKind::Const(c) = &k.kind {
                if seen.contains(&c) {
                    self.error(format!("duplicate key {c} in map literal"), k.span);
                    return TExpr::error(span);
                }
                seen.push(c);
            }
        }
        TExpr {
            kind: TExprKind::NewMap(pairs),
            ty: Type::map(key_ty, val_ty),
            span,
        }
    }

    // ------------------------------------------------------------------
    // Format strings
    // ------------------------------------------------------------------

    pub(super) fn check_format(&mut self, parts: &[FormatPart], span: Span) -> TExpr {
        let mut out = Vec::with_capacity(parts.len());
        let mut failed = false;
        for p in parts {
            match p {
                FormatPart::Lit(s) => out.push(TExpr {
                    kind: TExprKind::Const(Value::str(s)),
                    ty: Type::Str,
                    span,
                }),
                FormatPart::Expr { expr, precision } => {
                    let t = self.check_expr(expr, None);
                    if t.is_error() {
                        failed = true;
                        continue;
                    }
                    let espan = t.span;
                    if t.ty.contains_func() {
                        self.error(
                            format!(
                                "cannot format a value of type `{}` (it holds a function)",
                                t.ty
                            ),
                            espan,
                        );
                        failed = true;
                        continue;
                    }
                    let part = match (precision, &t.ty) {
                        (_, Type::Unit) => {
                            self.error("cannot format a value of type `unit`", espan);
                            failed = true;
                            continue;
                        }
                        (
                            Some(p),
                            Type::Float | Type::Vec2 | Type::Vec3 | Type::Quat | Type::Int,
                        ) => {
                            let t = if t.ty == Type::Int {
                                int_to_float(t)
                            } else {
                                t
                            };
                            let digits = TExpr {
                                kind: TExprKind::Const(Value::Int(i64::from(*p))),
                                ty: Type::Int,
                                span: espan,
                            };
                            TExpr {
                                kind: TExprKind::CallBuiltin(Builtin::ToStrPrec, vec![t, digits]),
                                ty: Type::Str,
                                span: espan,
                            }
                        }
                        (Some(_), other) => {
                            self.error(
                                format!(
                                    "a precision can only be applied to numbers and vectors, not `{other}`"
                                ),
                                espan,
                            );
                            failed = true;
                            continue;
                        }
                        (None, Type::Str) => t,
                        (None, _) => TExpr {
                            kind: TExprKind::CallBuiltin(Builtin::ToStr, vec![t]),
                            ty: Type::Str,
                            span: espan,
                        },
                    };
                    out.push(Self::fold(part));
                }
            }
        }
        if failed {
            return TExpr::error(span);
        }
        if out.is_empty() {
            return TExpr {
                kind: TExprKind::Const(Value::str("")),
                ty: Type::Str,
                span,
            };
        }
        if out.len() == 1 {
            let only = out.pop().unwrap_or_else(|| TExpr::error(span));
            return TExpr { span, ..only };
        }
        Self::fold(TExpr {
            kind: TExprKind::Format(out),
            ty: Type::Str,
            span,
        })
    }

    // ------------------------------------------------------------------
    // Messages
    // ------------------------------------------------------------------

    fn messages_enabled(&mut self, what: &str, span: Span) -> bool {
        if self.reg.message_hook().is_some() {
            return true;
        }
        self.error(
            format!("`{what}` is not available: this host does not enable messages"),
            span,
        );
        false
    }

    fn message_value(&mut self, args: &[Expr], what: &str, span: Span) -> Option<TExpr> {
        let targs: Vec<TExpr> = args.iter().map(|a| self.check_expr(a, None)).collect();
        if !self.arity_ok("function", what, 1, args.len(), span) {
            return None;
        }
        let msg = targs.into_iter().next()?;
        if msg.is_error() {
            return None;
        }
        if msg.ty == Type::Unit {
            self.error("cannot send a value of type `unit`", msg.span);
            return None;
        }
        if self.const_context {
            let _ = self.const_call_error(what, span);
            return None;
        }
        Some(msg)
    }

    pub(super) fn check_send(&mut self, target: TExpr, args: &[Expr], span: Span) -> TExpr {
        if !self.messages_enabled("send", span) {
            return TExpr::error(span);
        }
        let Some(msg) = self.message_value(args, "send", span) else {
            return TExpr::error(span);
        };
        if !self.deny_fn_type(&msg.ty, "messages", msg.span) {
            return TExpr::error(span);
        }
        TExpr {
            kind: TExprKind::Send(Box::new(target), Box::new(msg)),
            ty: Type::Unit,
            span,
        }
    }

    pub(super) fn check_broadcast(&mut self, args: &[Expr], span: Span) -> TExpr {
        if !self.messages_enabled("broadcast", span) {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        }
        let Some(msg) = self.message_value(args, "broadcast", span) else {
            return TExpr::error(span);
        };
        if !self.deny_fn_type(&msg.ty, "messages", msg.span) {
            return TExpr::error(span);
        }
        TExpr {
            kind: TExprKind::Broadcast(Box::new(msg)),
            ty: Type::Unit,
            span,
        }
    }

    // ------------------------------------------------------------------
    // Methods of structs and enums
    // ------------------------------------------------------------------

    pub(super) fn check_user_method_call(
        &mut self,
        m: MethodSym,
        recv: TExpr,
        receiver: &Expr,
        method: &Ident,
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        let sig = self.funcs[m.func as usize].clone();
        let params: Vec<Type> = sig
            .params
            .iter()
            .skip(1)
            .map(|p| p.clone().unwrap_or(Type::Unit))
            .collect();
        if self.const_context {
            return self.const_call_error(&method.name, span);
        }
        let targs = self.check_args(args, &params);
        let poisoned = sig.params.iter().any(Option::is_none);
        if !self.arity_ok("method", &method.name, params.len(), args.len(), span) || poisoned {
            return TExpr::error(span);
        }
        if targs.iter().any(TExpr::is_error) {
            return TExpr::error(span);
        }
        if !m.mutating {
            let mut all = Vec::with_capacity(targs.len() + 1);
            all.push(recv);
            all.extend(targs);
            return TExpr {
                kind: TExprKind::Call(m.func, all),
                ty: sig.ret,
                span,
            };
        }
        let Some((place, _)) = self.check_place(receiver, PlaceUse::MutCall(&method.name)) else {
            return TExpr::error(span);
        };
        TExpr {
            kind: TExprKind::CallMut {
                func: m.func,
                place: Box::new(place),
                args: targs,
            },
            ty: sig.ret,
            span,
        }
    }
}

/// The source text of a simple path expression (`util`, `util.State`).
fn expr_name(e: &Expr) -> String {
    match &e.kind {
        crate::ast::ExprKind::Ident(n) => n.clone(),
        crate::ast::ExprKind::Field { object, field } => {
            format!("{}.{}", expr_name(object), field.name)
        }
        _ => "?".to_string(),
    }
}
