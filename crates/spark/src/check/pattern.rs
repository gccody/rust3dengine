//! The `match` statement: pattern checking and exhaustiveness.
//!
//! A match on an enum must cover every variant (or have a `_` arm); a match
//! on `bool` must cover `true` and `false`; matches on `int` and `str` need
//! a `_` arm. Missing cases are compile errors that name them, so adding a
//! variant to an enum points at every `match` that has to handle it.
//! Patterns that can never match (a variant already covered, anything after
//! `_`) are warned about.

use super::{BindingKind, Checker, NamedType, did_you_mean, with_suggestion};
use crate::ast::{Expr, Ident, MatchArm, PatternKind};
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use crate::symbols::SymbolKind;
use crate::tir::{LocalId, TEnumArm, TExpr, TStmt};
use crate::types::{EnumType, Type};
use crate::value::Value;
use std::rc::Rc;

impl<'r, C> Checker<'r, C> {
    pub(super) fn check_match(
        &mut self,
        value: &Expr,
        arms: &[MatchArm],
        span: Span,
    ) -> (TStmt, bool) {
        let scrutinee = self.check_expr(value, None);
        if scrutinee.is_error() {
            // Still check the arm bodies for errors.
            for arm in arms {
                let _ = self.check_block(&arm.body);
            }
            self.fn_poisoned = true;
            return (TStmt::Expr(TExpr::error(span)), false);
        }
        match scrutinee.ty.clone() {
            Type::Enum(e) => self.check_enum_match(scrutinee, &e, arms, span),
            Type::Int | Type::Str | Type::Bool => self.check_value_match(scrutinee, arms, span),
            other => {
                self.push_diag(
                    Diagnostic::error(
                        format!("cannot match on a value of type `{other}`"),
                        scrutinee.span,
                    )
                    .with_note("`match` works on enums, `int`, `str` and `bool`"),
                );
                for arm in arms {
                    let _ = self.check_block(&arm.body);
                }
                (TStmt::Expr(TExpr::error(span)), false)
            }
        }
    }

    /// Resolves the variant named by a pattern path against the matched
    /// enum: `Idle`, `State.Idle` or `util.State.Idle`.
    fn pattern_variant(&mut self, e: &Rc<EnumType>, path: &[Ident], span: Span) -> Option<u32> {
        let (variant, type_path) = path.split_last()?;
        if !type_path.is_empty() {
            let named = match type_path {
                [t] => self.unit().types.get(&t.name).cloned(),
                [m, t] => {
                    let u = self.unit().imports.get(&m.name).copied();
                    if let Some(u) = u {
                        self.sym_module_use(u, m.span);
                    }
                    u.and_then(|u| self.units[u].types.get(&t.name).cloned())
                }
                _ => None,
            };
            if let (Some(nt), Some(t)) = (&named, type_path.last()) {
                self.sym_named_type(nt, t.span);
            }
            let same = matches!(&named, Some(NamedType::Enum(n)) if **n == **e);
            if !same {
                let written: Vec<&str> = type_path.iter().map(|i| i.name.as_str()).collect();
                self.error(
                    format!(
                        "pattern type `{}` does not match the matched value of type `{}`",
                        written.join("."),
                        e.name
                    ),
                    span,
                );
                return None;
            }
        }
        match e.variant_index(&variant.name) {
            Some(i) => {
                if self.symbols.is_some() {
                    let ty = Type::Enum(Rc::clone(e));
                    self.sym_member_use(SymbolKind::Variant, &ty, &variant.name, variant.span);
                }
                u32::try_from(i).ok()
            }
            None => {
                let suggestion = did_you_mean(&variant.name, e.variants.iter().map(|v| &*v.name));
                self.push_diag(with_suggestion(
                    Diagnostic::error(
                        format!("enum `{}` has no variant `{}`", e.name, variant.name),
                        variant.span,
                    ),
                    suggestion,
                ));
                None
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn check_enum_match(
        &mut self,
        scrutinee: TExpr,
        e: &Rc<EnumType>,
        arms: &[MatchArm],
        span: Span,
    ) -> (TStmt, bool) {
        let n = e.variants.len();
        let mut covered = vec![false; n];
        let mut has_wildcard = false;
        let mut all_diverge = true;
        let mut tarms = Vec::new();
        let mut default = None;
        let mut failed = false;
        for arm in arms {
            let mut tags = Vec::new();
            // Per alternative: the tag and the names it binds (`None`
            // without parentheses).
            let mut alternatives: Vec<(u32, Option<&[Ident]>)> = Vec::new();
            let mut is_wildcard = false;
            for p in &arm.patterns {
                if has_wildcard || is_wildcard {
                    self.push_diag(Diagnostic::warning(
                        "unreachable pattern: `_` above already matches everything",
                        p.span,
                    ));
                }
                match &p.kind {
                    PatternKind::Wildcard => is_wildcard = true,
                    PatternKind::Variant { path, bindings: b } => {
                        let Some(tag) = self.pattern_variant(e, path, p.span) else {
                            failed = true;
                            continue;
                        };
                        let fields = &e.variants[tag as usize].fields;
                        if let Some(b) = b
                            && b.len() != fields.len()
                        {
                            self.error(
                                format!(
                                    "variant `{}` holds {}, but the pattern has {}",
                                    e.variants[tag as usize].name,
                                    super::plural(fields.len(), "value"),
                                    b.len()
                                ),
                                p.span,
                            );
                            failed = true;
                            continue;
                        }
                        alternatives.push((tag, b.as_deref()));
                        // Without parentheses (`Hit`) a variant pattern
                        // matches any payload.
                        if covered[tag as usize] && !has_wildcard {
                            self.push_diag(Diagnostic::warning(
                                format!(
                                    "unreachable pattern: variant `{}` is already covered",
                                    e.variants[tag as usize].name
                                ),
                                p.span,
                            ));
                        }
                        covered[tag as usize] = true;
                        tags.push(tag);
                    }
                    other => {
                        self.error(
                            format!(
                                "expected a variant of `{}` in this pattern, found {}",
                                e.name,
                                describe(other)
                            ),
                            p.span,
                        );
                        failed = true;
                    }
                }
            }
            self.push_scope();
            let tbind = self.bind_alternatives(e, arm, &alternatives, is_wildcard, &mut failed);
            let (body, d) = self.check_stmts(&arm.body.stmts);
            self.pop_scope();
            all_diverge &= d;
            if is_wildcard {
                if !has_wildcard {
                    default = Some(body);
                }
                has_wildcard = true;
            } else if !tags.is_empty() {
                tarms.push(TEnumArm {
                    tags,
                    bindings: tbind,
                    body,
                });
            }
        }
        if failed {
            self.fn_poisoned = true;
            return (TStmt::Expr(TExpr::error(span)), false);
        }
        let missing: Vec<&str> = e
            .variants
            .iter()
            .zip(&covered)
            .filter(|(_, c)| !**c)
            .map(|(v, _)| &*v.name)
            .collect();
        if !has_wildcard && !missing.is_empty() {
            let list: Vec<String> = missing.iter().take(5).map(|m| format!("`{m}`")).collect();
            let more = if missing.len() > 5 {
                format!(" and {} more", missing.len() - 5)
            } else {
                String::new()
            };
            let example = &e.variants[e.variant_index(missing[0]).unwrap_or(0)];
            let arm = if example.fields.is_empty() {
                format!("{}.{} => {{ }}", e.name, example.name)
            } else {
                let blanks = vec!["_"; example.fields.len()].join(", ");
                format!("{}.{}({blanks}) => {{ }}", e.name, example.name)
            };
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "non-exhaustive match on `{}`: {} not covered",
                        e.name,
                        if missing.len() == 1 {
                            format!("variant {}", list[0])
                        } else {
                            format!("variants {}{more}", list.join(", "))
                        }
                    ),
                    span,
                )
                .with_note(format!(
                    "help: add an arm such as `{arm}`, or `_ => {{ }}` to ignore the rest"
                )),
            );
            self.fn_poisoned = true;
            return (TStmt::Expr(TExpr::error(span)), false);
        }
        let diverges = all_diverge && !arms.is_empty();
        (
            TStmt::MatchEnum {
                value: scrutinee,
                arms: tarms,
                default,
                variants: u32::try_from(n).unwrap_or(u32::MAX),
                span,
            },
            diverges,
        )
    }

    fn check_value_match(
        &mut self,
        scrutinee: TExpr,
        arms: &[MatchArm],
        span: Span,
    ) -> (TStmt, bool) {
        let ty = scrutinee.ty.clone();
        let mut has_wildcard = false;
        let mut seen: Vec<Value> = Vec::new();
        let mut all_diverge = true;
        let mut tarms = Vec::new();
        let mut default = None;
        let mut failed = false;
        for arm in arms {
            let mut lits = Vec::new();
            let mut is_wildcard = false;
            for p in &arm.patterns {
                if has_wildcard || is_wildcard {
                    self.push_diag(Diagnostic::warning(
                        "unreachable pattern: `_` above already matches everything",
                        p.span,
                    ));
                }
                let lit = match (&p.kind, &ty) {
                    (PatternKind::Wildcard, _) => {
                        is_wildcard = true;
                        continue;
                    }
                    (PatternKind::Int(v), Type::Int) => Value::Int(*v),
                    (PatternKind::Str(s), Type::Str) => Value::str(s),
                    (PatternKind::Bool(b), Type::Bool) => Value::Bool(*b),
                    (other, _) => {
                        self.error(
                            format!(
                                "expected a `{ty}` literal or `_` in this pattern, found {}",
                                describe(other)
                            ),
                            p.span,
                        );
                        failed = true;
                        continue;
                    }
                };
                if seen.contains(&lit) {
                    self.push_diag(Diagnostic::warning(
                        format!(
                            "unreachable pattern: `{}` is already covered",
                            literal(&lit)
                        ),
                        p.span,
                    ));
                } else {
                    seen.push(lit.clone());
                }
                lits.push(lit);
            }
            let (body, d) = self.check_block(&arm.body);
            all_diverge &= d;
            if is_wildcard {
                if !has_wildcard {
                    default = Some(body);
                }
                has_wildcard = true;
            } else if !lits.is_empty() {
                tarms.push((lits, body));
            }
        }
        if failed {
            self.fn_poisoned = true;
            return (TStmt::Expr(TExpr::error(span)), false);
        }
        let exhaustive = has_wildcard
            || (ty == Type::Bool
                && seen.contains(&Value::Bool(true))
                && seen.contains(&Value::Bool(false)));
        if !exhaustive {
            let what = if ty == Type::Bool {
                let missing = if seen.contains(&Value::Bool(true)) {
                    "false"
                } else {
                    "true"
                };
                format!("`{missing}` not covered")
            } else {
                format!("a `{ty}` can have any value")
            };
            self.push_diag(
                Diagnostic::error(format!("non-exhaustive match: {what}"), span)
                    .with_note("help: add a `_ => { }` arm"),
            );
            self.fn_poisoned = true;
            return (TStmt::Expr(TExpr::error(span)), false);
        }
        let diverges = all_diverge && !arms.is_empty();
        (
            TStmt::MatchValue {
                value: scrutinee,
                arms: tarms,
                default,
                span,
            },
            diverges,
        )
    }
}

impl<'r, C> Checker<'r, C> {
    /// Declares the names bound by the alternatives of one arm and returns,
    /// per alternative, `(local, payload index)` pairs. All alternatives
    /// must bind the same names with the same types (`A(x) | B(x)`).
    fn bind_alternatives(
        &mut self,
        e: &Rc<EnumType>,
        arm: &MatchArm,
        alternatives: &[(u32, Option<&[Ident]>)],
        wildcard: bool,
        failed: &mut bool,
    ) -> Vec<Vec<(LocalId, u16)>> {
        // name -> (type, binding of the first alternative)
        let mut names: Vec<(String, Type, Ident)> = Vec::new();
        let mut per_alt: Vec<Vec<(String, u16)>> = Vec::with_capacity(alternatives.len());
        let mut mismatch = false;
        for (k, (tag, binds)) in alternatives.iter().enumerate() {
            let fields = &e.variants[*tag as usize].fields;
            let mut mine: Vec<(String, u16)> = Vec::new();
            for (i, name) in binds.unwrap_or(&[]).iter().enumerate() {
                if name.name == "_" {
                    continue;
                }
                let ty = fields.get(i).cloned().unwrap_or(Type::Unit);
                if mine.iter().any(|(n, _)| *n == name.name) {
                    self.error(
                        format!("`{}` is bound twice in this pattern", name.name),
                        name.span,
                    );
                    *failed = true;
                    continue;
                }
                match names.iter().find(|(n, _, _)| *n == name.name) {
                    Some((_, t, _)) => mismatch |= *t != ty,
                    None if k == 0 => names.push((name.name.clone(), ty, name.clone())),
                    None => mismatch = true,
                }
                mine.push((name.name.clone(), u16::try_from(i).unwrap_or(u16::MAX)));
            }
            mismatch |= mine.len() != names.len();
            per_alt.push(mine);
        }
        // `_ | A(x)`: `_` binds nothing.
        mismatch |= wildcard && !names.is_empty();
        if mismatch {
            self.push_diag(
                Diagnostic::error(
                    "all alternatives of a `|` pattern must bind the same names with the same types",
                    arm.patterns[0].span,
                )
                .with_note("help: bind the values in separate arms, or ignore them with `_`"),
            );
            *failed = true;
        }
        let mut locals: Vec<(String, LocalId)> = Vec::with_capacity(names.len());
        for (name, ty, ident) in &names {
            self.check_var_name(ident);
            let ty = (!mismatch).then(|| ty.clone());
            let local = self.declare(ident, ty, BindingKind::Let);
            locals.push((name.clone(), local));
        }
        per_alt
            .into_iter()
            .map(|mine| {
                mine.into_iter()
                    .filter_map(|(n, field)| {
                        locals
                            .iter()
                            .find(|(name, _)| *name == n)
                            .map(|(_, l)| (*l, field))
                    })
                    .collect()
            })
            .collect()
    }
}

/// A literal pattern as written in source (`1`, `"a"`, `true`).
fn literal(v: &Value) -> String {
    match v {
        Value::Str(s) => format!("{:?}", &**s),
        other => other.to_string(),
    }
}

fn describe(p: &PatternKind) -> String {
    match p {
        PatternKind::Wildcard => "`_`".to_string(),
        PatternKind::Int(v) => format!("integer `{v}`"),
        PatternKind::Str(s) => format!("string {s:?}"),
        PatternKind::Bool(b) => format!("`{b}`"),
        PatternKind::Variant { path, .. } => {
            let names: Vec<&str> = path.iter().map(|i| i.name.as_str()).collect();
            format!("`{}`", names.join("."))
        }
    }
}
