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
use crate::tir::{TEnumArm, TExpr, TStmt};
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
                [m, t] => self
                    .unit()
                    .imports
                    .get(&m.name)
                    .and_then(|&u| self.units[u].types.get(&t.name).cloned()),
                _ => None,
            };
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
            Some(i) => u32::try_from(i).ok(),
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
            let mut bindings: Option<(u32, &[Ident])> = None;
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
                        if let Some(b) = b {
                            if b.len() != fields.len() {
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
                            if arm.patterns.len() > 1 && b.iter().any(|i| i.name != "_") {
                                self.error("patterns combined with `|` cannot bind values", p.span);
                                failed = true;
                                continue;
                            }
                            bindings = Some((tag, b.as_slice()));
                        }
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
            let mut tbind = Vec::new();
            if let Some((tag, names)) = bindings {
                let fields = e.variants[tag as usize].fields.clone();
                for (i, (name, ty)) in names.iter().zip(fields).enumerate() {
                    if name.name == "_" {
                        continue;
                    }
                    self.check_var_name(name);
                    let local = self.declare(name, Some(ty), BindingKind::Let);
                    tbind.push((local, u16::try_from(i).unwrap_or(u16::MAX)));
                }
            }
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
                        format!("unreachable pattern: {lit:?} is already covered"),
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
