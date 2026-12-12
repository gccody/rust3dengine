//! Functions written in Spark that scripts call like builtins: the array
//! methods taking a function (`items.map(f)`, `items.sort_by(less)`) and
//! the module functions a host registers with
//! [`HostRegistry::script_functions`](crate::HostRegistry::script_functions)
//! (`timer.after(2.0, f)`).
//!
//! Why Spark and not native code: a builtin or host function cannot call
//! back into the script that called it (the interpreter, the JIT and the
//! ahead-of-time C each call functions their own way, and a callback may
//! wait), but Spark code calling a function value works the same in all
//! of them. So these functions are compiled into the calling script like
//! its own generic functions: each module's functions form an extra unit
//! (path [`BUILTIN_PATH`], created on first use), every function is
//! instantiated per set of argument types when called, and the result is
//! ordinary bytecode. The debugger never stops in them (its line events
//! skip [`BUILTIN_PATH`]), so Step Into goes from the call straight into
//! the callback.

use super::{Checker, UnitScope};
use crate::ast::{FnDecl, Item, TypeExpr, TypeExprKind};
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use crate::symbols::SymbolKind;
use crate::tir::TExpr;
use std::rc::Rc;

/// The path of the code of builtin script functions (never a file: it
/// starts with `<`, which no project path does).
pub(crate) const BUILTIN_PATH: &str = "<builtin>";

/// The key of the array functions among the prelude units (not a valid
/// module name, so no host module can take it).
pub(super) const ARRAY_MODULE: &str = "[]";

/// The array methods that take a function, written in Spark.
const ARRAY_FUNCTIONS: &str = include_str!("array_functions.spk");

/// The names of the functions in [`ARRAY_FUNCTIONS`] (checked by a test).
pub(crate) const ARRAY_FUNCTION_NAMES: &[&str] = &[
    "map", "filter", "find", "any", "all", "count", "reduce", "sort_by",
];

/// The key of a script function of a module with `argc` parameters
/// (functions may share a name if their parameter counts differ).
pub(super) fn overload_key(name: &str, argc: usize) -> String {
    format!("{name}#{argc}")
}

/// How a parameter type is written (for hover and completion).
fn type_text(t: &TypeExpr) -> String {
    match &t.kind {
        TypeExprKind::Named(n) => n.clone(),
        TypeExprKind::Qualified(q) => format!("{}.{}", q.0.name, q.1.name),
        TypeExprKind::Applied { base, args } => format!(
            "{}<{}>",
            type_text(base),
            args.iter().map(type_text).collect::<Vec<_>>().join(", ")
        ),
        TypeExprKind::Array(e) => format!("[{}]", type_text(e)),
        TypeExprKind::Map(k, v) => format!("{{{}: {}}}", type_text(k), type_text(v)),
        TypeExprKind::Func { params, ret } => {
            let ps = params.iter().map(type_text).collect::<Vec<_>>().join(", ");
            match ret {
                Some(r) => format!("fn({ps}) -> {}", type_text(r)),
                None => format!("fn({ps})"),
            }
        }
    }
}

/// `<T, U>(f: fn(T) -> U) -> [U]`: the signature of a script function as
/// completion and hover show it, without its first `skip` parameters
/// (the receiver of an array method).
pub(crate) fn signature_text(d: &FnDecl, skip: usize) -> String {
    let tps = if d.type_params.is_empty() {
        String::new()
    } else {
        let names: Vec<&str> = d.type_params.iter().map(|p| p.name.as_str()).collect();
        format!("<{}>", names.join(", "))
    };
    let ps: Vec<String> = d
        .params
        .iter()
        .skip(skip)
        .map(|p| format!("{}: {}", p.name.name, type_text(&p.ty)))
        .collect();
    match &d.ret {
        Some(r) => format!("{tps}({}) -> {}", ps.join(", "), type_text(r)),
        None => format!("{tps}({})", ps.join(", ")),
    }
}

/// The parsed array functions.
pub(crate) fn array_functions() -> Vec<Rc<FnDecl>> {
    let (program, _) = crate::parser::parse(ARRAY_FUNCTIONS);
    program
        .items
        .into_iter()
        .filter_map(|i| match i {
            Item::Fn(f) => Some(Rc::new(f)),
            Item::Global(_) => None,
        })
        .collect()
}

impl<C> Checker<'_, C> {
    /// The unit of the script functions of `module` ([`ARRAY_MODULE`] for
    /// the array methods), created on first use; `None` if it has none.
    pub(super) fn prelude_unit(&mut self, module: &str) -> Option<usize> {
        if let Some(&u) = self.preludes.get(module) {
            return u;
        }
        let decls = if module == ARRAY_MODULE {
            array_functions()
        } else {
            self.reg.script_fns(module).to_vec()
        };
        let unit = (!decls.is_empty()).then(|| {
            let u = self.units.len();
            self.units.push(UnitScope {
                path: Rc::from(BUILTIN_PATH),
                prefix: if module == ARRAY_MODULE {
                    "array.".to_string()
                } else {
                    format!("{module}.")
                },
                prelude: true,
                ..UnitScope::default()
            });
            self.unit_diags.push(Vec::new());
            self.failed_units.push(false);
            for d in decls {
                self.add_prelude_fn(u, d);
            }
            u
        });
        self.preludes.insert(module.to_string(), unit);
        unit
    }

    /// A call of script function `name` of `module` (`timer.after(...)`,
    /// or `items.map(f)` with `receiver`), or `None` if the module has no
    /// script function of that name.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_prelude_fn(
        &mut self,
        module: &str,
        shown: &str,
        name: &crate::ast::Ident,
        type_args: &[TypeExpr],
        receiver: Option<TExpr>,
        args: &[crate::ast::Expr],
        span: Span,
    ) -> Result<TExpr, Option<TExpr>> {
        let Some(unit) = self.prelude_unit(module) else {
            return Err(receiver);
        };
        let argc = args.len() + usize::from(receiver.is_some());
        let Some(id) = self.generic_fn_in(unit, &name.name, argc) else {
            return Err(receiver);
        };
        Ok(self.call_generic_fn(id, shown, type_args, receiver, args, name.span, span))
    }

    /// Records a call of script function `id` for hover and navigation.
    pub(super) fn sym_prelude_fn_use(&mut self, id: usize, shown: &str, span: Span) {
        if self.symbols.is_none() {
            return;
        }
        let decl = self.generic_fn_decl(id);
        let array = shown.starts_with("array.");
        let detail = format!("{shown}{}", signature_text(&decl, usize::from(array)));
        self.sym_engine(SymbolKind::Builtin, shown, span, detail);
    }

    /// The names of the script functions of `module` (for suggestions and
    /// completion), with their signatures.
    pub(super) fn prelude_fn_names(&self, module: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .reg
            .script_fns(module)
            .iter()
            .map(|d| (d.name.name.clone(), signature_text(d, 0)))
            .collect();
        out.dedup_by(|a, b| a.0 == b.0);
        out
    }

    /// Reports the errors checking an instantiation of a script function
    /// produced since `before` at the user's call that required it: they
    /// are bugs of the engine (or of the host's script functions), and
    /// their spans point into code the user cannot see.
    pub(super) fn prelude_errors(
        &mut self,
        before: usize,
        label: &str,
        site: Option<(usize, Span)>,
    ) {
        let new = self.diags.split_off(before.min(self.diags.len()));
        let prefix = self.units[self.cur].prefix.clone();
        let errors: Vec<Diagnostic> = new
            .into_iter()
            .filter(Diagnostic::is_error)
            .map(|d| {
                let span = site.map_or(Span::default(), |(_, s)| s);
                Diagnostic::error(
                    format!(
                        "internal error in `{prefix}{label}`: {} (at {BUILTIN_PATH}:{}:{})",
                        d.message, d.span.line, d.span.col
                    ),
                    span,
                )
            })
            .collect();
        let target = site.map_or(0, |(u, _)| u);
        for d in errors {
            if let Some(slot) = self.unit_diags.get_mut(target)
                && slot.len() <= crate::MAX_DIAGNOSTICS
                && !slot
                    .iter()
                    .any(|e| e.span == d.span && e.message == d.message)
            {
                slot.push(d);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_array_functions_parse_and_are_all_listed() {
        let (_, diags) = crate::parser::parse(ARRAY_FUNCTIONS);
        assert!(diags.is_empty(), "{diags:?}");
        let names: Vec<String> = array_functions()
            .iter()
            .map(|d| d.name.name.clone())
            .collect();
        assert_eq!(names, ARRAY_FUNCTION_NAMES);
    }

    #[test]
    fn signatures_skip_the_receiver_of_array_methods() {
        let map = array_functions()
            .into_iter()
            .find(|d| d.name.name == "map")
            .unwrap();
        assert_eq!(signature_text(&map, 1), "<T, U>(f: fn(T) -> U) -> [U]");
        assert_eq!(
            signature_text(&map, 0),
            "<T, U>(items: [T], f: fn(T) -> U) -> [U]"
        );
    }
}
