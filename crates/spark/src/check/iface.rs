//! Interfaces: `interface Damageable { fn hurt(amount: float) }` and
//! `implements Damageable`.
//!
//! An interface names a set of `pub fn`s. A script that declares
//! `implements Damageable` must have each of them with exactly the listed
//! signature (checked here), and code holding any entity can then reach
//! "whichever script on it implements `Damageable`" through a statically
//! typed handle: `e.script(Damageable).hurt(5.0)`, without knowing the
//! concrete script and without duck typing.
//!
//! An interface handle is an ordinary script handle ([`Type::Script`])
//! whose path is the *interface path* `module.spk#Name` (see
//! [`ScriptType::interface`]): the handle machinery — member checks, the
//! `ScriptOp`s the host receives, `valid()` — works unchanged, and a host
//! resolves the path to the first script on the entity whose module lists
//! the interface in [`Module::implements`](crate::Module::implements).

use super::Checker;
use crate::ast::{Expr, ExprKind, Ident, Program};
use crate::diagnostic::Diagnostic;
use crate::interface::{PublicFn, ScriptInterface};
use crate::span::Span;
use crate::suggest::did_you_mean;
use crate::types::{ScriptType, Type};
use std::collections::HashSet;
use std::rc::Rc;

impl<C> Checker<'_, C> {
    /// Declares the interfaces of the current unit.
    pub(super) fn declare_interfaces(&mut self, program: &Program) {
        for decl in &program.interfaces {
            let name = decl.name.name.as_str();
            if self.unit().scripts.contains_key(name) {
                self.error(
                    format!("interface `{name}` conflicts with an imported script or interface of the same name"),
                    decl.name.span,
                );
                continue;
            }
            if !self.check_unique_name(&decl.name, "interface") {
                continue;
            }
            let mut functions = Vec::with_capacity(decl.methods.len());
            let mut seen = HashSet::new();
            let mut ok = true;
            for m in &decl.methods {
                if !seen.insert(m.name.name.as_str()) {
                    self.error(
                        format!("duplicate function `{}` in interface `{name}`", m.name.name),
                        m.name.span,
                    );
                    ok = false;
                    continue;
                }
                let mut params = Vec::with_capacity(m.params.len());
                for p in &m.params {
                    match self.resolve_value_type(&p.ty) {
                        Some(t) if self.deny_fn_type(&t, "interfaces", p.ty.span) => {
                            params.push((p.name.name.clone(), t));
                        }
                        _ => ok = false,
                    }
                }
                let ret = match &m.ret {
                    Some(t) => match self.resolve_type(t) {
                        Some(r) if self.deny_fn_type(&r, "interfaces", t.span) => r,
                        _ => {
                            ok = false;
                            Type::Unit
                        }
                    },
                    None => Type::Unit,
                };
                functions.push(PublicFn {
                    name: m.name.name.clone(),
                    params,
                    ret,
                });
            }
            if !ok {
                continue;
            }
            let st = Rc::new(ScriptType::interface(&self.unit().path, name));
            self.sym_interface_decl(&decl.name, &st);
            self.interfaces.map.insert(
                Rc::clone(&st.path),
                Rc::new(ScriptInterface {
                    path: st.path.to_string(),
                    functions,
                    ..ScriptInterface::default()
                }),
            );
            let cur = self.cur;
            self.units[cur].scripts.insert(name.to_string(), st);
        }
    }

    /// The interface named by `path` (`Damageable` or `util.Damageable`),
    /// reporting why when there is none.
    pub(super) fn resolve_interface(
        &mut self,
        path: &[Ident],
        span: Span,
    ) -> Option<Rc<ScriptType>> {
        let (unit, name) = match path {
            [name] => (self.cur, name),
            [module, name] => {
                let Some(&u) = self.unit().imports.get(&module.name) else {
                    self.error(format!("unknown module `{}`", module.name), module.span);
                    return None;
                };
                (u, name)
            }
            _ => {
                self.error("expected an interface name", span);
                return None;
            }
        };
        let found = self.units[unit]
            .scripts
            .get(&name.name)
            .filter(|st| st.is_interface())
            .cloned();
        if found.is_none() {
            let cands: Vec<&str> = self.units[unit]
                .scripts
                .iter()
                .filter(|(_, st)| st.is_interface())
                .map(|(n, _)| n.as_str())
                .collect();
            let mut d = Diagnostic::error(format!("unknown interface `{}`", name.name), name.span);
            if let Some(s) = did_you_mean(&name.name, cands) {
                d = d
                    .with_note(format!("help: did you mean `{s}`?"))
                    .with_replacement(s);
            } else {
                d = d.with_note("declare it with `interface Name { fn ... }` in this file or in a module you import");
            }
            self.push_diag(d);
        }
        found
    }

    /// Checks the root script's `implements` declarations against its
    /// `pub fn`s and returns the interface paths it implements.
    pub(super) fn check_implements(&mut self, program: &Program) -> Vec<Rc<str>> {
        let mut out: Vec<Rc<str>> = Vec::new();
        for decl in &program.implements {
            if !self.is_root() {
                self.push_diag(
                    Diagnostic::error("only scripts can implement interfaces", decl.span)
                        .with_note("a module has no instances for handles to reach; put `implements` in the script attached to entities"),
                );
                continue;
            }
            let Some(st) = self.resolve_interface(&decl.path, decl.span) else {
                continue;
            };
            if let Some(last) = decl.path.last() {
                self.sym_interface_use(&st, last.span);
            }
            if out.contains(&st.path) {
                self.error(format!("`{}` is implemented twice", st.name), decl.span);
                continue;
            }
            let Some(iface) = self.interfaces.get(&st.path).cloned() else {
                continue;
            };
            for f in &iface.functions {
                self.check_implemented_fn(program, &st, f, decl.span);
            }
            out.push(Rc::clone(&st.path));
        }
        out
    }

    fn check_implemented_fn(
        &mut self,
        program: &Program,
        st: &ScriptType,
        f: &PublicFn,
        span: Span,
    ) {
        let want = format!("pub fn {}{}", f.name, f.signature());
        let decl = program.items.iter().find_map(|i| match i {
            crate::ast::Item::Fn(d) if d.name.name == f.name => Some(d),
            _ => None,
        });
        let Some(decl) = decl else {
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "this script implements `{}` but has no `{}`",
                        st.name, f.name
                    ),
                    span,
                )
                .with_note(format!("help: add `{want} {{ ... }}`")),
            );
            return;
        };
        if !decl.public {
            self.push_diag(
                Diagnostic::error(
                    format!("`{}` must be a `pub fn` to implement `{}`", f.name, st.name),
                    decl.name.span,
                )
                .with_note(format!("the interface requires `{want}`")),
            );
            return;
        }
        let Some(&idx) = self.unit().funcs.get(&f.name) else {
            return;
        };
        let sig = self.funcs[idx as usize].clone();
        if sig.params.iter().any(Option::is_none) {
            return;
        }
        let params: Vec<Type> = sig.params.into_iter().flatten().collect();
        if params != f.param_types() || sig.ret != f.ret {
            let have = PublicFn {
                name: f.name.clone(),
                params: decl
                    .params
                    .iter()
                    .map(|p| p.name.name.clone())
                    .zip(params)
                    .collect(),
                ret: sig.ret,
            };
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "`{}` does not match the interface `{}`: it is `pub fn {}{}`",
                        f.name,
                        st.name,
                        f.name,
                        have.signature()
                    ),
                    decl.name.span,
                )
                .with_note(format!("the interface requires `{want}`")),
            );
        }
    }

    /// `e.script(util.Damageable)`: the interface named by a qualified
    /// argument of `script`.
    pub(super) fn qualified_interface(&mut self, arg: &Expr) -> Option<Rc<ScriptType>> {
        let ExprKind::Field { object, field } = &arg.kind else {
            return None;
        };
        let ExprKind::Ident(module) = &object.kind else {
            return None;
        };
        let path = [
            Ident {
                name: module.clone(),
                span: object.span,
            },
            field.clone(),
        ];
        let st = self.resolve_interface(&path, arg.span)?;
        self.sym_interface_use(&st, field.span);
        Some(st)
    }

    /// Does the script (or interface) type `from` implement the interface
    /// type `to`? (A concrete handle may then be used where an interface
    /// handle is expected.)
    pub(super) fn implements(&self, from: &ScriptType, to: &ScriptType) -> bool {
        to.is_interface()
            && self
                .interfaces
                .get(&from.path)
                .is_some_and(|i| i.implements.iter().any(|p| p.as_str() == &*to.path))
    }
}
