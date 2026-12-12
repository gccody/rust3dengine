//! The checker side of [`crate::probe`]: recording the members of the
//! receiver of the member access whose name starts at the probed offset.
//!
//! The hooks are called from the member-access paths of the checker
//! (`check_field`, `check_method_call`) right after the receiver resolved,
//! so the probe sees exactly what the checker sees: inferred local types,
//! imports, user types and the host registry.

use super::decl::StaticPath;
use super::{Checker, NamedType};
use crate::builtins::{self, Sig};
use crate::host::HostRegistry;
use crate::modules::Graph;
use crate::probe::{Member, MemberKind, MemberList};
use crate::span::Span;
use crate::types::Type;

/// Probe request and result carried by the checker.
#[derive(Debug)]
pub(super) struct Probe {
    /// Byte offset (in the root unit) where the probed member name starts.
    offset: u32,
    /// The members found, once the probed access was checked.
    result: Option<MemberList>,
}

/// Runs the checker over `graph` and returns the members of the receiver
/// of the member access whose name starts at `offset` in the root unit.
pub(crate) fn probe_members<C>(
    graph: &Graph,
    registry: &HostRegistry<C>,
    interfaces: crate::interface::Interfaces,
    offset: u32,
) -> Option<MemberList> {
    let mut checker = Checker::new(registry, graph, interfaces);
    checker.probe = Some(Probe {
        offset,
        result: None,
    });
    let _ = checker.run(graph);
    checker.probe.and_then(|p| p.result)
}

fn signature(params: &[Type], ret: &Type) -> String {
    let list = params
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if *ret == Type::Unit {
        format!("({list})")
    } else {
        format!("({list}) -> {ret}")
    }
}

fn member(name: &str, kind: MemberKind, detail: String) -> Member {
    Member {
        name: name.to_string(),
        kind,
        detail,
    }
}

impl<C> Checker<'_, C> {
    /// Is `name_span` the probed member name?
    fn probing(&self, name_span: Span) -> bool {
        self.cur == 0
            && self
                .probe
                .as_ref()
                .is_some_and(|p| p.result.is_none() && p.offset == name_span.start)
    }

    fn record(&mut self, receiver: Option<Type>, receiver_name: String, mut members: Vec<Member>) {
        members.sort_by(|a, b| a.name.cmp(&b.name).then(a.kind.cmp(&b.kind)));
        members.dedup_by(|a, b| a.name == b.name);
        if let Some(p) = &mut self.probe {
            p.result = Some(MemberList {
                receiver,
                receiver_name,
                members,
            });
        }
    }

    /// Records the members of a value of type `ty` if `name_span` is probed.
    pub(super) fn probe_value(&mut self, ty: &Type, name_span: Span) {
        if !self.probing(name_span) {
            return;
        }
        let mut out = Vec::new();
        for c in ["x", "y", "z", "w"] {
            if builtins::component_index(ty, c).is_some() {
                out.push(member(c, MemberKind::Field, ": float".into()));
            }
        }
        if let Type::Struct(st) = ty {
            for f in &st.fields {
                out.push(member(&f.name, MemberKind::Field, format!(": {}", f.ty)));
            }
        }
        for name in self.method_names(ty) {
            if let Some(m) = self.lookup_method(ty, &name)
                && let Some(sig) = self.funcs.get(m.func as usize)
            {
                // The first parameter is `this`.
                let params: Vec<Type> = sig
                    .params
                    .iter()
                    .skip(1)
                    .map(|p| p.clone().unwrap_or(Type::Unit))
                    .collect();
                out.push(member(
                    &name,
                    MemberKind::Method,
                    signature(&params, &sig.ret),
                ));
            }
        }
        for name in self.reg.member_names(ty) {
            if let Some(prop) = self.reg.lookup_property(ty, name) {
                let ro = if prop.setter.is_none() {
                    " (read-only)"
                } else {
                    ""
                };
                out.push(member(
                    name,
                    MemberKind::Property,
                    format!(": {}{ro}", prop.ty),
                ));
            } else if let Some(entry) = self
                .reg
                .lookup_method(ty, name)
                .and_then(|id| self.reg.entry(id))
            {
                // Host method parameters include the receiver.
                let params = entry.params.get(1..).unwrap_or_default();
                out.push(member(
                    name,
                    MemberKind::Method,
                    signature(params, &entry.ret),
                ));
            }
        }
        for &name in builtins::method_names(ty) {
            if let Some(Sig::Call { params, ret, .. }) = builtins::method(ty, name) {
                out.push(member(name, MemberKind::Method, signature(&params, &ret)));
            }
        }
        if matches!(ty, Type::Array(_)) {
            for d in super::prelude::array_functions() {
                let detail = super::prelude::signature_text(&d, 1);
                out.push(member(&d.name.name, MemberKind::Method, detail));
            }
        }
        if *ty == Type::Entity {
            out.push(member("send", MemberKind::Method, "(message)".into()));
        }
        if *ty == Type::Coroutine {
            out.push(member("running", MemberKind::Method, "() -> bool".into()));
            out.push(member("stop", MemberKind::Method, "()".into()));
        }
        if let Type::Script(st) = ty {
            // A handle: its entity, `valid()` and the script's public
            // variables, functions and signals.
            out.push(member("entity", MemberKind::Field, ": entity".into()));
            out.push(member("valid", MemberKind::Method, "() -> bool".into()));
            if let Some(i) = self.interfaces.get(&st.path).cloned() {
                for v in &i.variables {
                    let ro = if v.writable { "" } else { " (read-only)" };
                    out.push(member(
                        &v.name,
                        MemberKind::Field,
                        format!(": {}{ro}", v.ty),
                    ));
                }
                for f in &i.functions {
                    out.push(member(&f.name, MemberKind::Method, f.signature()));
                }
                for s in &i.signals {
                    out.push(member(&s.name, MemberKind::Signal, s.signature()));
                }
            }
        }
        self.record(Some(ty.clone()), ty.to_string(), out);
    }

    /// Records the functions of the builtin or host module `module`.
    pub(super) fn probe_module(&mut self, module: &str, name_span: Span) {
        if !self.probing(name_span) {
            return;
        }
        let mut out = Vec::new();
        for &name in builtins::module_fn_names(module) {
            out.push(member(name, MemberKind::Function, "built-in".into()));
        }
        for name in self.reg.module_function_names(module) {
            if let Some(entry) = self
                .reg
                .lookup_module_fn(module, name)
                .and_then(|id| self.reg.entry(id))
            {
                out.push(member(name, MemberKind::Function, entry.signature_text()));
            }
        }
        for (name, detail) in self.prelude_fn_names(module) {
            out.push(member(&name, MemberKind::Function, detail));
        }
        self.record(None, format!("module {module}"), out);
    }

    /// Records the members of an imported module or a user type name.
    pub(super) fn probe_static(&mut self, res: &StaticPath, display: &str, name_span: Span) {
        if !self.probing(name_span) {
            return;
        }
        let mut out = Vec::new();
        let receiver_name = match res {
            StaticPath::Module(u) => {
                let unit = &self.units[*u];
                for (name, &idx) in &unit.funcs {
                    let detail = self.funcs.get(idx as usize).map_or_else(String::new, |s| {
                        let params: Vec<Type> = s
                            .params
                            .iter()
                            .map(|p| p.clone().unwrap_or(Type::Unit))
                            .collect();
                        signature(&params, &s.ret)
                    });
                    out.push(member(name, MemberKind::Function, detail));
                }
                for (name, &id) in &unit.generic_fns {
                    out.push(member(
                        name,
                        MemberKind::Function,
                        self.generic_fn_detail(id),
                    ));
                }
                for name in unit.generic_types.keys() {
                    out.push(member(name, MemberKind::Type, "generic struct".into()));
                }
                for (name, c) in &unit.consts {
                    out.push(member(name, MemberKind::Constant, format!(": {}", c.ty)));
                }
                for (name, t) in &unit.types {
                    let what = match t {
                        NamedType::Struct(_) => "struct",
                        NamedType::Enum(_) => "enum",
                    };
                    out.push(member(name, MemberKind::Type, what.into()));
                }
                format!("module {display}")
            }
            StaticPath::Type(NamedType::Enum(e)) => {
                for v in &e.variants {
                    let detail = if v.fields.is_empty() {
                        "variant".to_string()
                    } else {
                        signature(&v.fields, &Type::Unit)
                    };
                    out.push(member(&v.name, MemberKind::Variant, detail));
                }
                format!("enum {}", e.name)
            }
            StaticPath::Type(NamedType::Struct(s)) => format!("struct {}", s.name),
        };
        self.record(None, receiver_name, out);
    }
}
