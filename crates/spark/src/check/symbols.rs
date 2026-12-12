//! The checker side of [`crate::symbols`]: recording declarations and
//! name occurrences while checking.
//!
//! The hooks sit where the checker resolves a name (`check_ident`,
//! `check_call`, `check_field`, `check_method_call`, `static_path`, type
//! resolution, patterns, declarations), so the index sees exactly the
//! resolution the compiler uses. Occurrences are only recorded in the root
//! unit; declarations in every unit, so definitions in imported modules
//! can be opened.

use super::{BindingKind, Checker, NamedType};
use crate::ast::{FnDecl, GlobalDecl, Ident, Program, TypeDecl};
use crate::host::HostRegistry;
use crate::modules::Graph;
use crate::span::Span;
use crate::symbols::{Occurrence, Symbol, SymbolIndex, SymbolKey, SymbolKind};
use crate::types::{ScriptType, Type};
use std::collections::HashMap;

/// Index under construction, carried by the checker.
#[derive(Debug, Default)]
pub(super) struct Recorder {
    index: SymbolIndex,
    /// Function index → key (calls resolve to indices).
    funcs: HashMap<u32, SymbolKey>,
}

/// Runs the checker over `graph` and returns the symbol index of its root
/// unit (occurrences not sorted yet).
pub(crate) fn index_symbols<C>(
    graph: &Graph,
    registry: &HostRegistry<C>,
    interfaces: crate::interface::Interfaces,
) -> SymbolIndex {
    let mut checker = Checker::new(registry, graph, interfaces);
    checker.symbols = Some(Box::default());
    let _ = checker.run(graph);
    checker.symbols.map(|r| r.index).unwrap_or_default()
}

/// The key of a value or type declared by a script, by its type. Every
/// instantiation of a generic struct (`Stack<int>`) is the symbol of its
/// declaration (`Stack`); type parameters have none.
fn type_symbol(ty: &Type) -> Option<(SymbolKind, String, String)> {
    match ty {
        Type::Struct(s) if s.module.starts_with(super::generic::OPAQUE_MODULE) => None,
        Type::Struct(s) => {
            let base = s.name.split('<').next().unwrap_or(&s.name);
            Some((SymbolKind::Struct, s.module.clone(), base.to_string()))
        }
        Type::Enum(e) => Some((SymbolKind::Enum, e.module.clone(), e.name.clone())),
        _ => None,
    }
}

fn params_display(names: &[&Ident], types: &[Option<Type>]) -> String {
    names
        .iter()
        .zip(types)
        .map(|(n, t)| match t {
            Some(t) => format!("{}: {t}", n.name),
            None => n.name.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

impl<C> Checker<'_, C> {
    fn recording(&self) -> bool {
        self.symbols.is_some()
    }

    fn key_in(&self, kind: SymbolKind, unit: usize, name: impl Into<String>) -> SymbolKey {
        SymbolKey {
            kind,
            file: self.units[unit].path.to_string(),
            name: name.into(),
        }
    }

    fn put_symbol(&mut self, key: SymbolKey, name: &str, span: Option<Span>, detail: String) {
        let cur_root = self.cur == 0;
        if let Some(r) = &mut self.symbols {
            if let Some(span) = span
                && cur_root
            {
                r.index.occurrences.push(Occurrence {
                    span,
                    key: key.clone(),
                    declaration: true,
                });
            }
            r.index.symbols.insert(
                key.clone(),
                Symbol {
                    key,
                    name: name.to_string(),
                    span,
                    detail,
                },
            );
        }
    }

    /// Records a use of `key` at `span` (root unit only).
    pub(super) fn sym_use(&mut self, key: SymbolKey, span: Span) {
        if self.cur != 0 {
            return;
        }
        if let Some(r) = &mut self.symbols {
            r.index.occurrences.push(Occurrence {
                span,
                key,
                declaration: false,
            });
        }
    }

    /// Records a use of an engine or built-in symbol, describing it.
    pub(super) fn sym_engine(&mut self, kind: SymbolKind, name: &str, span: Span, detail: String) {
        if !self.recording() || self.cur != 0 {
            return;
        }
        let key = SymbolKey {
            kind,
            file: String::new(),
            name: name.to_string(),
        };
        let short = name.rsplit('.').next().unwrap_or(name).to_string();
        if let Some(r) = &mut self.symbols {
            r.index.symbols.entry(key.clone()).or_insert(Symbol {
                key: key.clone(),
                name: short,
                span: None,
                detail,
            });
        }
        self.sym_use(key, span);
    }

    /// Records a use of a host entry (function, method or property).
    pub(super) fn sym_host(&mut self, kind: SymbolKind, id: u32, span: Span) {
        if !self.recording() {
            return;
        }
        let Some(e) = self.reg.entry(id) else {
            return;
        };
        let skip = usize::from(kind != SymbolKind::HostFunction);
        let params = e
            .params
            .get(skip..)
            .unwrap_or_default()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let detail = match kind {
            SymbolKind::HostProperty => format!("{}: {}", e.name, e.ret),
            _ if e.ret == Type::Unit => format!("{}({params})", e.name),
            _ => format!("{}({params}) -> {}", e.name, e.ret),
        };
        let name = e.name.clone();
        self.sym_engine(kind, &name, span, detail);
    }

    // ------------------------------------------------------------------
    // Locals
    // ------------------------------------------------------------------

    fn local_key(&self, name: &str, decl: Span, kind: BindingKind) -> SymbolKey {
        let kind = if kind == BindingKind::Param {
            SymbolKind::Parameter
        } else {
            SymbolKind::Local
        };
        self.key_in(kind, self.cur, format!("{name}@{}", decl.start))
    }

    /// Records the declaration of a local (called by `declare`).
    pub(super) fn sym_local_decl(&mut self, name: &Ident, ty: Option<&Type>, kind: BindingKind) {
        if !self.recording() || self.cur != 0 || name.name == "this" {
            return;
        }
        let key = self.local_key(&name.name, name.span, kind);
        let word = match kind {
            BindingKind::Var => "var",
            BindingKind::Let => "let",
            BindingKind::Param => "param",
            BindingKind::LoopVar => "for",
            BindingKind::Capture => "let",
        };
        let detail = match ty {
            Some(t) => format!("{word} {}: {t}", name.name),
            None => format!("{word} {}", name.name),
        };
        self.put_symbol(key, &name.name, Some(name.span), detail);
    }

    /// Records a use of the local `id` named `name`.
    pub(super) fn sym_local_use(&mut self, name: &str, id: u32, span: Span) {
        if !self.recording() || name == "this" {
            return;
        }
        let Some(&(decl, kind)) = self.local_decls.get(id as usize) else {
            return;
        };
        let key = self.local_key(name, decl, kind);
        self.sym_use(key, span);
    }

    // ------------------------------------------------------------------
    // Declarations
    // ------------------------------------------------------------------

    /// Records a script variable's declaration (its type once known).
    pub(super) fn sym_global_decl(&mut self, g: &GlobalDecl, ty: Option<&Type>) {
        if !self.recording() {
            return;
        }
        let key = self.key_in(SymbolKind::Global, self.cur, g.name.name.clone());
        let word = match (g.export, g.mutable) {
            (true, _) => "export var",
            (false, true) => "var",
            (false, false) => "let",
        };
        let detail = match ty {
            Some(t) => format!("{word} {}: {t}", g.name.name),
            None => format!("{word} {}", g.name.name),
        };
        let name = g.name.name.clone();
        self.put_symbol(key, &name, Some(g.name.span), detail);
    }

    /// Records a use of a script variable.
    pub(super) fn sym_global_use(&mut self, name: &str, span: Span) {
        if self.recording() {
            let key = self.key_in(SymbolKind::Global, self.cur, name);
            self.sym_use(key, span);
        }
    }

    /// Records a constant's declaration.
    pub(super) fn sym_const_decl(&mut self, g: &GlobalDecl, ty: &Type) {
        if !self.recording() {
            return;
        }
        let key = self.key_in(SymbolKind::Constant, self.cur, g.name.name.clone());
        let detail = format!("const {}: {ty}", g.name.name);
        let name = g.name.name.clone();
        self.put_symbol(key, &name, Some(g.name.span), detail);
    }

    /// Records a use of a constant of `unit`.
    pub(super) fn sym_const_use(&mut self, unit: usize, name: &str, span: Span) {
        if self.recording() {
            let key = self.key_in(SymbolKind::Constant, unit, name);
            self.sym_use(key, span);
        }
    }

    /// Records a function or method declaration with its signature.
    pub(super) fn sym_fn_decl(
        &mut self,
        f: &FnDecl,
        idx: u32,
        method: Option<&Type>,
        params: &[Option<Type>],
        ret: &Type,
    ) {
        if !self.recording() {
            return;
        }
        let names: Vec<&Ident> = f.params.iter().map(|p| &p.name).collect();
        let own = params
            .get(usize::from(method.is_some())..)
            .unwrap_or_default();
        let list = params_display(&names, own);
        let arrow = if *ret == Type::Unit {
            String::new()
        } else {
            format!(" -> {ret}")
        };
        let (key, shown) = match method.and_then(type_symbol) {
            Some((_, module, ty)) => (
                SymbolKey {
                    kind: SymbolKind::Method,
                    file: module,
                    name: format!("{ty}.{}", f.name.name),
                },
                format!("fn {ty}.{}({list}){arrow}", f.name.name),
            ),
            None => (
                self.key_in(SymbolKind::Function, self.cur, f.name.name.clone()),
                format!("fn {}({list}){arrow}", f.name.name),
            ),
        };
        if let Some(r) = &mut self.symbols {
            r.funcs.insert(idx, key.clone());
        }
        self.put_symbol(key, &f.name.name, Some(f.name.span), shown);
    }

    /// Records a call of the function with index `idx`.
    pub(super) fn sym_fn_use(&mut self, idx: u32, span: Span) {
        if let Some(key) = self
            .symbols
            .as_ref()
            .and_then(|r| r.funcs.get(&idx).cloned())
        {
            self.sym_use(key, span);
        }
    }

    /// Records the types, fields and variants of a unit (after they were
    /// built, so their types are known).
    pub(super) fn sym_type_decls(&mut self, program: &Program) {
        if !self.recording() {
            return;
        }
        for decl in &program.types {
            let name = decl.name();
            let Some(nt) = self.unit().types.get(&name.name).cloned() else {
                continue;
            };
            match (decl, nt) {
                (TypeDecl::Struct(d), NamedType::Struct(st)) => {
                    let fields: Vec<String> = st
                        .fields
                        .iter()
                        .map(|f| format!("{}: {}", f.name, f.ty))
                        .collect();
                    let key = self.key_in(SymbolKind::Struct, self.cur, name.name.clone());
                    let detail = format!("struct {} {{ {} }}", name.name, fields.join(", "));
                    self.put_symbol(key, &name.name, Some(name.span), detail);
                    for f in &d.fields {
                        let Some(def) = st.fields.iter().find(|x| *x.name == *f.name.name) else {
                            continue;
                        };
                        let key = self.key_in(
                            SymbolKind::Field,
                            self.cur,
                            format!("{}.{}", name.name, f.name.name),
                        );
                        let detail = format!("field {}.{}: {}", name.name, f.name.name, def.ty);
                        self.put_symbol(key, &f.name.name, Some(f.name.span), detail);
                    }
                }
                (TypeDecl::Enum(d), NamedType::Enum(en)) => {
                    let variants: Vec<String> = en.variants.iter().map(variant_display).collect();
                    let key = self.key_in(SymbolKind::Enum, self.cur, name.name.clone());
                    let detail = format!("enum {} {{ {} }}", name.name, variants.join(", "));
                    self.put_symbol(key, &name.name, Some(name.span), detail);
                    for v in &d.variants {
                        let Some(def) = en.variants.iter().find(|x| *x.name == *v.name.name) else {
                            continue;
                        };
                        let key = self.key_in(
                            SymbolKind::Variant,
                            self.cur,
                            format!("{}.{}", name.name, v.name.name),
                        );
                        let detail = format!("variant {}.{}", name.name, variant_display(def));
                        self.put_symbol(key, &v.name.name, Some(v.name.span), detail);
                    }
                }
                _ => {}
            }
        }
    }

    /// Records an imported module (its alias names the file).
    pub(super) fn sym_module_use(&mut self, unit: usize, span: Span) {
        if !self.recording() {
            return;
        }
        let path = self.units[unit].path.to_string();
        let key = SymbolKey {
            kind: SymbolKind::Module,
            file: path.clone(),
            name: path.clone(),
        };
        if let Some(r) = &mut self.symbols {
            r.index.symbols.entry(key.clone()).or_insert(Symbol {
                key: key.clone(),
                name: path.clone(),
                span: None,
                detail: format!("module \"{path}\""),
            });
        }
        self.sym_use(key, span);
    }

    // ------------------------------------------------------------------
    // Signals and script handles
    // ------------------------------------------------------------------

    /// Records the declaration of one of the root script's signals.
    pub(super) fn sym_signal_decl(&mut self, name: &Ident, params: &[(String, Option<Type>)]) {
        if !self.recording() {
            return;
        }
        let list = params
            .iter()
            .map(|(n, t)| match t {
                Some(t) => format!("{n}: {t}"),
                None => n.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let key = self.key_in(SymbolKind::Signal, self.cur, name.name.clone());
        let detail = format!("signal {}({list})", name.name);
        self.put_symbol(key, &name.name, Some(name.span), detail);
    }

    /// Records a use of one of the root script's own signals
    /// (`died.emit(...)`, `died.connect(f)`).
    pub(super) fn sym_signal_use(&mut self, name: &str, span: Span) {
        if self.recording() {
            let key = self.key_in(SymbolKind::Signal, 0, name);
            self.sym_use(key, span);
        }
    }

    /// Records a use of a public member of another script through a
    /// handle (`h.health`, `h.take_hit(..)`, `h.died.connect(..)`): the
    /// key names the declaring script, so references and renames reach
    /// the uses in every script that holds a handle. The declaration's
    /// position is not known here (only the script's interface is), so
    /// the symbol is recorded without a span; tools find it by indexing
    /// the declaring file.
    pub(super) fn sym_handle_member(
        &mut self,
        kind: SymbolKind,
        st: &ScriptType,
        member: &str,
        span: Span,
    ) {
        if !self.recording() || self.cur != 0 {
            return;
        }
        let key = SymbolKey {
            kind,
            file: st.path().to_string(),
            name: member.to_string(),
        };
        let detail = self.interfaces.get(st.path()).and_then(|i| match kind {
            SymbolKind::Function => i
                .function(member)
                .map(|f| format!("pub fn {}.{}{}", st.name(), f.name, f.signature())),
            SymbolKind::Signal => i
                .signal(member)
                .map(|s| format!("signal {}.{}{}", st.name(), s.name, s.signature())),
            _ => i.variable(member).map(|v| {
                let word = match (v.exported, v.writable) {
                    (true, _) => "export var",
                    (false, true) => "pub var",
                    (false, false) => "pub let",
                };
                format!("{word} {}.{}: {}", st.name(), v.name, v.ty)
            }),
        });
        if let Some(r) = &mut self.symbols {
            r.index.symbols.entry(key.clone()).or_insert(Symbol {
                key: key.clone(),
                name: member.to_string(),
                span: None,
                detail: detail.unwrap_or_default(),
            });
        }
        self.sym_use(key, span);
    }

    // ------------------------------------------------------------------
    // Uses of user types
    // ------------------------------------------------------------------

    /// Records a use of a struct or enum type.
    pub(super) fn sym_type_use(&mut self, ty: &Type, span: Span) {
        if !self.recording() {
            return;
        }
        if let Some((kind, file, name)) = type_symbol(ty) {
            self.sym_use(SymbolKey { kind, file, name }, span);
        }
    }

    /// Records a use of a member (`Field`, `Variant` or `Method`) of a
    /// struct or enum type.
    pub(super) fn sym_member_use(&mut self, kind: SymbolKind, ty: &Type, member: &str, span: Span) {
        if !self.recording() {
            return;
        }
        if let Some((_, file, name)) = type_symbol(ty) {
            let key = SymbolKey {
                kind,
                file,
                name: format!("{name}.{member}"),
            };
            self.sym_use(key, span);
        }
    }

    /// Records the declaration of a generic function (by the signature of
    /// its template instantiation: parameters typed by type parameters).
    pub(super) fn sym_generic_fn_decl(&mut self, f: &FnDecl, params: &[Option<Type>], ret: &Type) {
        if !self.recording() {
            return;
        }
        let names: Vec<&Ident> = f.params.iter().map(|p| &p.name).collect();
        let list = params_display(&names, params);
        let arrow = if *ret == Type::Unit {
            String::new()
        } else {
            format!(" -> {ret}")
        };
        let tps = f
            .type_params
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let key = self.key_in(SymbolKind::Function, self.cur, f.name.name.clone());
        let shown = format!("fn {}<{tps}>({list}){arrow}", f.name.name);
        self.put_symbol(key, &f.name.name, Some(f.name.span), shown);
    }

    /// Records a call of generic function `name` of unit `unit`.
    pub(super) fn sym_generic_fn_use(&mut self, unit: usize, name: &str, span: Span) {
        if !self.recording() {
            return;
        }
        let key = self.key_in(SymbolKind::Function, unit, name);
        self.sym_use(key, span);
    }

    /// Records the declaration of a generic struct and its fields (from
    /// its template instantiation `st`).
    pub(super) fn sym_generic_struct_decl(
        &mut self,
        unit: usize,
        d: &crate::ast::StructDecl,
        st: &crate::types::StructType,
    ) {
        if !self.recording() {
            return;
        }
        let cur = std::mem::replace(&mut self.cur, unit);
        let name = &d.name;
        let fields: Vec<String> = st
            .fields
            .iter()
            .map(|f| format!("{}: {}", f.name, f.ty))
            .collect();
        let key = self.key_in(SymbolKind::Struct, unit, name.name.clone());
        let detail = format!("struct {} {{ {} }}", st.name, fields.join(", "));
        self.put_symbol(key, &name.name, Some(name.span), detail);
        for f in &d.fields {
            let Some(def) = st.fields.iter().find(|x| *x.name == *f.name.name) else {
                continue;
            };
            let key = self.key_in(
                SymbolKind::Field,
                unit,
                format!("{}.{}", name.name, f.name.name),
            );
            let detail = format!("field {}.{}: {}", name.name, f.name.name, def.ty);
            self.put_symbol(key, &f.name.name, Some(f.name.span), detail);
        }
        self.cur = cur;
    }

    /// Records the module and type names of a static path (`util`,
    /// `State`, `util.State`).
    pub(super) fn sym_named_type(&mut self, nt: &NamedType, span: Span) {
        if self.recording() {
            self.sym_type_use(&nt.ty(), span);
        }
    }
}

impl<C> Checker<'_, C> {
    /// Records an interface declaration.
    pub(super) fn sym_interface_decl(&mut self, name: &Ident, st: &ScriptType) {
        if !self.recording() {
            return;
        }
        let key = self.key_in(SymbolKind::Interface, self.cur, name.name.clone());
        let detail = format!("interface {}", st.name);
        self.put_symbol(key, &name.name, Some(name.span), detail);
    }

    /// Records a use of an interface.
    pub(super) fn sym_interface_use(&mut self, st: &ScriptType, span: Span) {
        if !self.recording() {
            return;
        }
        if let Some((file, name)) = st.path.split_once('#') {
            let key = SymbolKey {
                kind: SymbolKind::Interface,
                file: file.to_string(),
                name: name.to_string(),
            };
            self.sym_use(key, span);
        }
    }
}

fn variant_display(v: &crate::types::VariantDef) -> String {
    if v.fields.is_empty() {
        v.name.to_string()
    } else {
        let f: Vec<String> = v.fields.iter().map(ToString::to_string).collect();
        format!("{}({})", v.name, f.join(", "))
    }
}
