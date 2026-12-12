//! Declarations: import aliases, struct and enum types, constants and
//! function/method signatures, plus type resolution.
//!
//! Within a unit, types may refer to each other in any order: every type is
//! registered as *pending* first and built on demand when another
//! declaration needs it, which also detects recursive types (a type that
//! contains itself would make reference cycles — and leaks — possible, so it
//! is rejected). Constants and field defaults are evaluated in source order
//! and may use the constants declared before them.

use super::{
    Checker, ConstSym, MethodSym, NamedType, PendingFn, did_you_mean, type_key, with_suggestion,
};
use crate::ast::{
    EnumDecl, Expr, ExprKind, GlobalDecl, Ident, Item, Program, StructDecl, TypeDecl, TypeExpr,
    TypeExprKind,
};
use crate::builtins;
use crate::diagnostic::Diagnostic;
use crate::modules::UnitImport;
use crate::span::Span;
use crate::types::{EnumType, FieldDef, StructType, Type, VariantDef};
use crate::value::Value;
use std::collections::HashSet;
use std::rc::Rc;

/// Maximum number of fields of a struct.
pub(crate) const MAX_FIELDS: usize = 255;
/// Maximum number of variants of an enum (or payload values of a variant).
pub(crate) const MAX_VARIANTS: usize = 65_535;
/// Maximum nesting depth of a struct or enum type (fields, payloads, arrays
/// and maps all count), which bounds the recursion of every operation on
/// its values.
pub(crate) const MAX_TYPE_DEPTH: u32 = 64;

/// A declared type that has not been built yet.
#[derive(Clone, Debug)]
pub(crate) enum PendingType {
    Struct(StructDecl),
    Enum(EnumDecl),
}

/// Kinds of module members (for "did you mean `util.x`?").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Member {
    Func,
    Type,
    Const,
}

/// What a static path (`util`, `State`, `util.State`) names.
#[derive(Clone, Debug)]
pub(super) enum StaticPath {
    /// An imported module.
    Module(usize),
    /// A struct or enum type.
    Type(NamedType),
}

/// The name a unit's functions are shown with in stack traces (the file
/// stem: `scripts/util.spk` → `util`).
pub(crate) fn unit_display_name(path: &str) -> String {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    file.split('.').next().unwrap_or(file).to_string()
}

impl<'r, C> Checker<'r, C> {
    // ------------------------------------------------------------------
    // Names
    // ------------------------------------------------------------------

    /// Checks that a new top-level name of the current unit does not clash
    /// with an import alias, type or constant.
    pub(super) fn check_unique_name(&mut self, ident: &Ident, kind: &str) -> bool {
        let name = ident.name.as_str();
        let unit = self.unit();
        if unit.imports.is_empty()
            && unit.types.is_empty()
            && unit.consts.is_empty()
            && self.pending_types.is_empty()
        {
            return true;
        }
        let clash = if self.unit().imports.contains_key(name) {
            Some("an imported module")
        } else if self.unit().types.contains_key(name) || self.pending_types.contains_key(name) {
            Some("a type")
        } else if self.unit().consts.contains_key(name) {
            Some("a constant")
        } else {
            None
        };
        match clash {
            Some(what) => {
                self.error(
                    format!("{kind} `{name}` conflicts with {what} of the same name"),
                    ident.span,
                );
                false
            }
            None => true,
        }
    }

    /// Registers the import aliases of the current unit.
    pub(super) fn declare_imports(&mut self, imports: &[UnitImport]) {
        for imp in imports {
            let name = imp.alias.name.as_str();
            let reserved = builtins::BUILTIN_MODULES.contains(&name)
                || self.host_modules.contains(name)
                || Type::from_name(name).is_some()
                || builtins::BUILTIN_FUNCTIONS.contains(&name);
            if reserved {
                self.push_diag(
                    Diagnostic::error(
                        format!("cannot import a module as `{name}`: the name is reserved"),
                        imp.alias.span,
                    )
                    .with_note("help: choose another name with `import \"...\" as name`"),
                );
                continue;
            }
            if self.unit().imports.contains_key(name) {
                self.error(
                    format!("the module name `{name}` is imported twice"),
                    imp.alias.span,
                );
                continue;
            }
            let cur = self.cur;
            self.units[cur].imports.insert(name.to_string(), imp.target);
            self.sym_module_use(imp.target, imp.alias.span);
        }
    }

    // ------------------------------------------------------------------
    // Types and constants
    // ------------------------------------------------------------------

    /// Declares the types and constants of the current unit in source order
    /// and rejects per-instance state in imported modules.
    pub(super) fn declare_items(&mut self, program: &Program) {
        self.pending_types.clear();
        // Function and variable names are known before they are declared,
        // for the "cannot be used in a constant" messages. Only needed when
        // the file has constants or types (the only constant contexts).
        self.consts_ahead.clear();
        let has_const_context = !program.types.is_empty()
            || program
                .items
                .iter()
                .any(|i| matches!(i, Item::Global(g) if g.constant || !self.is_root()));
        self.fn_names_ahead.clear();
        self.vars_ahead.clear();
        if has_const_context {
            self.fn_names_ahead = program
                .items
                .iter()
                .filter_map(|i| match i {
                    Item::Fn(f) => Some(f.name.name.clone()),
                    Item::Global(_) => None,
                })
                .collect();
            self.vars_ahead = program
                .items
                .iter()
                .filter_map(|i| match i {
                    Item::Global(g) if !g.constant && self.is_root() => Some(g.name.name.clone()),
                    _ => None,
                })
                .collect();
            self.consts_ahead = program
                .items
                .iter()
                .filter_map(|i| match i {
                    Item::Global(g) if g.constant || !self.is_root() => Some(g.name.name.clone()),
                    _ => None,
                })
                .collect();
        }
        for decl in &program.types {
            let name = decl.name();
            let pending = match decl {
                TypeDecl::Struct(d) => PendingType::Struct(d.clone()),
                TypeDecl::Enum(d) => PendingType::Enum(d.clone()),
            };
            if !self.check_type_name(name) {
                continue;
            }
            if let TypeDecl::Struct(d) = decl
                && !d.type_params.is_empty()
            {
                if self.pending_types.contains_key(&name.name) {
                    self.error(format!("duplicate type `{}`", name.name), name.span);
                } else {
                    self.declare_generic_struct(d);
                }
                continue;
            }
            if self.pending_types.contains_key(&name.name)
                || self.unit().generic_types.contains_key(&name.name)
            {
                self.error(format!("duplicate type `{}`", name.name), name.span);
                continue;
            }
            self.pending_types.insert(name.name.clone(), pending);
        }
        // Types and constants in source order: constants may be used by the
        // field defaults of later types and vice versa.
        enum Decl<'a> {
            Type(&'a Ident),
            Global(&'a GlobalDecl),
        }
        let mut decls: Vec<(u32, Decl<'_>)> = program
            .types
            .iter()
            .map(|t| (t.span().start, Decl::Type(t.name())))
            .chain(program.items.iter().filter_map(|i| match i {
                Item::Global(g) => Some((g.span.start, Decl::Global(g))),
                Item::Fn(_) => None,
            }))
            .collect();
        decls.sort_by_key(|(start, _)| *start);
        for (_, decl) in decls {
            match decl {
                Decl::Type(name) => {
                    let _ = self.build_type(&name.name, name.span);
                }
                Decl::Global(g) if g.constant => self.declare_const_tracked(g),
                Decl::Global(g) if !self.is_root() => {
                    if g.mutable || g.export {
                        self.push_diag(
                            Diagnostic::error(
                                format!(
                                    "imported modules cannot declare variables (`{}`)",
                                    g.name.name
                                ),
                                g.name.span,
                            )
                            .with_note(
                                "modules used with `import` may only contain functions, constants and types; per-entity state belongs in the script attached to the entity",
                            ),
                        );
                    } else {
                        self.declare_const_tracked(g);
                    }
                }
                _ => {}
            }
        }
        self.sym_type_decls(program);
        self.pending_types.clear();
    }

    fn check_type_name(&mut self, name: &Ident) -> bool {
        let n = name.name.as_str();
        if Type::from_name(n).is_some() {
            self.error(
                format!("`{n}` is a built-in type and cannot be redefined"),
                name.span,
            );
            return false;
        }
        if self.is_module(n) {
            self.error(
                format!("type `{n}` conflicts with a module of the same name"),
                name.span,
            );
            return false;
        }
        if self.unit().consts.contains_key(n) {
            self.error(
                format!("type `{n}` conflicts with a constant of the same name"),
                name.span,
            );
            return false;
        }
        true
    }

    /// Builds a pending type of the current unit (and, recursively, the
    /// types it uses).
    pub(super) fn build_type(&mut self, name: &str, use_span: Span) -> Option<NamedType> {
        if let Some(t) = self.unit().types.get(name) {
            return Some(t.clone());
        }
        if self.building.iter().any(|b| b == name) {
            let chain = self.building.join(" -> ");
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "recursive type `{name}`: a type cannot contain itself (directly or through arrays, maps or other types)"
                    ),
                    use_span,
                )
                .with_note(format!("cycle: {chain} -> {name}"))
                .with_note(
                    "help: store an index into an array (or an entity handle) instead of the value itself",
                ),
            );
            return None;
        }
        if self.building.len() >= MAX_TYPE_DEPTH as usize {
            self.error(
                format!("types are nested too deeply (the limit is {MAX_TYPE_DEPTH} levels)"),
                use_span,
            );
            return None;
        }
        let pending = self.pending_types.remove(name)?;
        self.building.push(name.to_string());
        let mut built = match &pending {
            PendingType::Struct(d) => NamedType::Struct(self.build_struct(d)),
            PendingType::Enum(d) => NamedType::Enum(self.build_enum(d)),
        };
        self.building.pop();
        let depth = crate::types::type_depth(&built.ty());
        if depth > MAX_TYPE_DEPTH {
            let span = match &pending {
                PendingType::Struct(d) => d.name.span,
                PendingType::Enum(d) => d.name.span,
            };
            self.error(
                format!(
                    "type `{name}` is nested too deeply ({depth} levels; the limit is {MAX_TYPE_DEPTH})"
                ),
                span,
            );
            // Keep an empty placeholder so that types using this one do not
            // nest any deeper (compilation fails anyway).
            let module = self.unit().path.to_string();
            built = match built {
                NamedType::Struct(_) => NamedType::Struct(Rc::new(StructType::new(
                    name.to_string(),
                    module,
                    Vec::new(),
                ))),
                NamedType::Enum(_) => NamedType::Enum(Rc::new(EnumType::new(
                    name.to_string(),
                    module,
                    vec![VariantDef {
                        name: Rc::from("<none>"),
                        fields: Vec::new(),
                    }],
                ))),
            };
        }
        let cur = self.cur;
        self.units[cur]
            .types
            .insert(name.to_string(), built.clone());
        Some(built)
    }

    fn build_struct(&mut self, d: &StructDecl) -> Rc<StructType> {
        self.build_struct_named(d, d.name.name.clone())
    }

    /// Builds struct `d` under the type name `name` (`Stack<int>` for an
    /// instantiation of a generic struct).
    pub(super) fn build_struct_named(&mut self, d: &StructDecl, name: String) -> Rc<StructType> {
        let mut fields = Vec::with_capacity(d.fields.len());
        let mut seen = HashSet::new();
        if d.fields.len() > MAX_FIELDS {
            self.error(
                format!(
                    "struct `{}` has too many fields (the limit is {MAX_FIELDS})",
                    d.name.name
                ),
                d.name.span,
            );
        }
        for f in d.fields.iter().take(MAX_FIELDS) {
            if !seen.insert(f.name.name.as_str()) {
                self.error(format!("duplicate field `{}`", f.name.name), f.name.span);
                continue;
            }
            // A field whose type failed to resolve is kept with type `unit`
            // so that uses of it do not cascade into more errors.
            let ty = self.resolve_value_type(&f.ty).unwrap_or(Type::Unit);
            let default = match &f.default {
                Some(e) if ty != Type::Unit => self.field_default(&f.name, &ty, e),
                _ => ty.default_value(),
            };
            let asset = self.asset_type_of(&f.ty).map(|a| Rc::from(a.as_str()));
            fields.push(FieldDef {
                name: Rc::from(f.name.name.as_str()),
                ty,
                default,
                asset,
            });
        }
        Rc::new(StructType::new(name, self.unit().path.to_string(), fields))
    }

    /// Checks a field default: a constant of the field's type. Arrays and
    /// maps always start empty.
    fn field_default(&mut self, name: &Ident, ty: &Type, e: &Expr) -> Value {
        if matches!(ty, Type::Array(_) | Type::Map(..)) {
            let empty = matches!(&e.kind, ExprKind::Array(v) if v.is_empty())
                || matches!(&e.kind, ExprKind::Map(v) if v.is_empty());
            if !empty {
                self.error(
                    format!(
                        "field `{}` of type `{ty}` cannot have a default value (arrays and maps start empty)",
                        name.name
                    ),
                    e.span,
                );
            }
            return ty.default_value();
        }
        match self.const_value(e, Some(ty)) {
            Ok(v) => v,
            Err(true) => ty.default_value(),
            Err(false) => {
                self.push_diag(
                    Diagnostic::error(
                        format!(
                            "the default value of field `{}` must be a constant expression",
                            name.name
                        ),
                        e.span,
                    )
                    .with_note(
                        "field defaults may use literals, operators, `const`s and pure builtins",
                    ),
                );
                ty.default_value()
            }
        }
    }

    /// Checks `e` as a compile-time constant (optionally of type `ty`) and
    /// returns its value. `Err(true)` means an error was already reported,
    /// `Err(false)` that the expression is valid but not constant.
    fn const_value(&mut self, e: &Expr, ty: Option<&Type>) -> Result<Value, bool> {
        let saved_ctx = std::mem::replace(&mut self.const_context, true);
        self.reset_fn_state(Type::Unit, "<constant>");
        let errors_before = self.diags.iter().filter(|d| d.is_error()).count();
        let t = self.check_expr(e, ty);
        let t = match ty {
            Some(ty) => self.coerce(t, ty),
            None => t,
        };
        self.const_context = saved_ctx;
        let reported = self.diags.iter().filter(|d| d.is_error()).count() > errors_before;
        if t.is_error() {
            return Err(true);
        }
        super::const_eval(&t).ok_or(reported)
    }

    fn build_enum(&mut self, d: &EnumDecl) -> Rc<EnumType> {
        let mut variants = Vec::with_capacity(d.variants.len());
        let mut seen = HashSet::new();
        if d.variants.is_empty() {
            self.error(
                format!("enum `{}` must have at least one variant", d.name.name),
                d.name.span,
            );
        }
        if d.variants.len() > MAX_VARIANTS {
            self.error(
                format!(
                    "enum `{}` has too many variants (the limit is {MAX_VARIANTS})",
                    d.name.name
                ),
                d.name.span,
            );
        }
        for v in d.variants.iter().take(MAX_VARIANTS) {
            if !seen.insert(v.name.name.as_str()) {
                self.error(format!("duplicate variant `{}`", v.name.name), v.name.span);
                continue;
            }
            if v.fields.len() > MAX_FIELDS {
                self.error(
                    format!(
                        "variant `{}` holds too many values (the limit is {MAX_FIELDS})",
                        v.name.name
                    ),
                    v.span,
                );
            }
            let fields = v
                .fields
                .iter()
                .take(MAX_FIELDS)
                .map(|t| self.resolve_value_type(t).unwrap_or(Type::Unit))
                .collect();
            variants.push(VariantDef {
                name: Rc::from(v.name.name.as_str()),
                fields,
            });
        }
        if variants.is_empty() {
            // Keep the type usable (one placeholder variant) so that uses of
            // it do not cascade; compilation fails anyway.
            variants.push(VariantDef {
                name: Rc::from("<none>"),
                fields: Vec::new(),
            });
        }
        Rc::new(EnumType::new(
            d.name.name.clone(),
            self.unit().path.to_string(),
            variants,
        ))
    }

    /// Declares a constant and remembers it as failed if its declaration
    /// had an error, so that its uses are not reported again.
    fn declare_const_tracked(&mut self, g: &GlobalDecl) {
        let name = &g.name.name;
        let existed = self.unit().consts.contains_key(name);
        self.declare_const(g);
        self.consts_ahead.remove(name);
        if !existed && !self.unit().consts.contains_key(name) {
            let cur = self.cur;
            self.units[cur].failed_consts.insert(name.clone());
        }
    }

    /// `alias.name` if an imported module declares a member `name` of the
    /// given kind (the first such import, by alias).
    pub(super) fn imported_member(&self, name: &str, kind: Member) -> Option<String> {
        let unit = self.unit();
        if unit.imports.is_empty() {
            return None;
        }
        let mut aliases: Vec<(&String, &usize)> = unit.imports.iter().collect();
        aliases.sort();
        aliases.into_iter().find_map(|(alias, &u)| {
            let target = &self.units[u];
            let found = match kind {
                Member::Func => target.funcs.contains_key(name),
                Member::Type => target.types.contains_key(name),
                Member::Const => target.consts.contains_key(name),
            };
            found.then(|| format!("{alias}.{name}"))
        })
    }

    /// "add the import" help when `name` is the default alias of a module
    /// that the program loads (through another import) but the current
    /// unit does not import.
    pub(super) fn missing_import_help(&self, name: &str) -> Option<String> {
        let unit = self.unit();
        if unit.imports.contains_key(name) {
            return None;
        }
        let mut paths: Vec<&str> = self
            .units
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != self.cur)
            .map(|(_, u)| &*u.path)
            .filter(|p| {
                let file = p.rsplit('/').next().unwrap_or(p);
                file.split('.').next() == Some(name)
            })
            .collect();
        paths.sort_unstable();
        let path = paths.first()?;
        Some(format!(
            "help: module `{name}` is not imported by this script; add `import \"{path}\"`"
        ))
    }

    /// `Enum.Variant` if an enum of the current unit has a variant `name`
    /// (for a variant written without its enum).
    pub(super) fn variant_named(&self, name: &str) -> Option<String> {
        let mut found: Vec<String> = self
            .unit()
            .types
            .iter()
            .filter_map(|(tname, t)| match t {
                NamedType::Enum(e) if e.variant_index(name).is_some() => {
                    Some(format!("{tname}.{name}"))
                }
                _ => None,
            })
            .collect();
        found.sort();
        found.into_iter().next()
    }

    /// Declares a `const` (or a `let` of an imported module).
    fn declare_const(&mut self, g: &GlobalDecl) {
        if self.unit().consts.contains_key(&g.name.name) {
            self.error(format!("duplicate constant `{}`", g.name.name), g.name.span);
            return;
        }
        let valid = self.check_var_name(&g.name) && self.check_unique_name(&g.name, "constant");
        let annotated = match &g.ty {
            Some(t) => match self.resolve_value_type(t) {
                Some(t) => Some(t),
                None => return,
            },
            None => None,
        };
        let Some(init) = &g.init else {
            self.error(
                format!("constant `{}` must be initialized", g.name.name),
                g.name.span,
            );
            return;
        };
        if matches!(&init.kind, ExprKind::Array(_) | ExprKind::Map(_)) {
            self.push_diag(
                Diagnostic::error(
                    format!("constant `{}` cannot be an array or a map", g.name.name),
                    init.span,
                )
                .with_note(if self.is_root() {
                    "use `let` for a per-instance array or map"
                } else {
                    "imported modules may only declare compile-time constants"
                }),
            );
            return;
        }
        let value = match self.const_value(init, annotated.as_ref()) {
            Ok(v) => v,
            Err(true) => return,
            Err(false) => {
                self.push_diag(
                    Diagnostic::error(
                        format!(
                            "the value of constant `{}` must be a compile-time constant",
                            g.name.name
                        ),
                        init.span,
                    )
                    .with_note(if self.is_root() {
                        "use `let` for a value computed when the script starts"
                    } else {
                        "imported modules may only declare compile-time constants"
                    }),
                );
                return;
            }
        };
        let ty = annotated.unwrap_or_else(|| value_type(&value));
        self.sym_const_decl(g, &ty);
        if valid {
            let cur = self.cur;
            self.units[cur]
                .consts
                .insert(g.name.name.clone(), ConstSym { value, ty });
        }
    }

    // ------------------------------------------------------------------
    // Functions and methods
    // ------------------------------------------------------------------

    /// Declares the functions and methods of the current unit.
    pub(super) fn declare_functions<'a>(&mut self, program: &'a Program) -> Vec<PendingFn<'a>> {
        let mut pending = Vec::new();
        for item in &program.items {
            if let Item::Fn(f) = item
                && !f.type_params.is_empty()
            {
                self.declare_generic_fn(f);
            }
        }
        for item in &program.items {
            if let Item::Fn(f) = item
                && f.type_params.is_empty()
            {
                let (sig, ok) = self.declare_fn(f, None);
                pending.push(PendingFn {
                    unit: self.cur,
                    decl: f,
                    idx: ok.then_some(sig),
                    sig,
                    method: None,
                });
            }
        }
        for decl in &program.types {
            let (name, methods) = (decl.name(), decl.methods());
            let fields: Vec<&str> = match decl {
                TypeDecl::Struct(d) => d.fields.iter().map(|f| f.name.name.as_str()).collect(),
                TypeDecl::Enum(_) => Vec::new(),
            };
            let Some(ty) = self.unit().types.get(&name.name).map(NamedType::ty) else {
                continue;
            };
            let Some(key) = type_key(&ty) else {
                continue;
            };
            let mut seen = HashSet::new();
            for m in methods {
                if !m.func.type_params.is_empty() {
                    self.deny_method_type_params(&m.func);
                    continue;
                }
                let mname = &m.func.name;
                let mut ok = true;
                if !seen.insert(mname.name.as_str()) {
                    self.error(format!("duplicate method `{}`", mname.name), mname.span);
                    ok = false;
                } else if fields.contains(&mname.name.as_str()) {
                    self.error(
                        format!(
                            "method `{}` has the same name as a field of `{}`",
                            mname.name, name.name
                        ),
                        mname.span,
                    );
                    ok = false;
                }
                let recv = (ty.clone(), m.mutating);
                let (sig, declared) = self.declare_fn(&m.func, Some(&recv));
                let idx = (ok && declared).then_some(sig);
                if let Some(func) = idx {
                    self.methods.entry(key).or_default().insert(
                        mname.name.clone(),
                        MethodSym {
                            func,
                            mutating: m.mutating,
                        },
                    );
                }
                pending.push(PendingFn {
                    unit: self.cur,
                    decl: &m.func,
                    idx,
                    sig,
                    method: Some(recv),
                });
            }
        }
        pending
    }

    /// Looks up a method of a struct or enum type.
    pub(super) fn lookup_method(&self, ty: &Type, name: &str) -> Option<MethodSym> {
        self.methods.get(&type_key(ty)?)?.get(name).copied()
    }

    /// Names of the methods of a type (for suggestions).
    pub(super) fn method_names(&self, ty: &Type) -> Vec<String> {
        type_key(ty)
            .and_then(|k| self.methods.get(&k))
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Reports an unknown struct field with a suggestion.
    pub(super) fn unknown_field(&mut self, ty: &Type, field: &Ident) {
        let mut cands: Vec<String> = match ty {
            Type::Struct(s) => s.fields.iter().map(|f| f.name.to_string()).collect(),
            _ => Vec::new(),
        };
        cands.extend(self.method_names(ty));
        let suggestion = did_you_mean(&field.name, cands.iter().map(String::as_str));
        self.push_diag(with_suggestion(
            Diagnostic::error(
                format!("unknown field `{}` on struct `{ty}`", field.name),
                field.span,
            ),
            suggestion,
        ));
    }

    // ------------------------------------------------------------------
    // Type resolution
    // ------------------------------------------------------------------

    /// The host asset or value type `t` names (`prefab`, `color`), if it
    /// resolves to one (a script type, struct or enum of the same name
    /// wins, as in [`Self::resolve_type`]).
    pub(super) fn asset_type_of(&self, t: &TypeExpr) -> Option<String> {
        let TypeExprKind::Named(name) = &t.kind else {
            return None;
        };
        let shadowed = Type::from_name(name).is_some()
            || self.unit().types.contains_key(name)
            || self.pending_types.contains_key(name)
            || self.script_named(name).is_some();
        (!shadowed
            && (self.reg.asset_type_extensions(name).is_some()
                || self.reg.value_type_base(name).is_some()))
        .then(|| name.clone())
    }

    pub(super) fn resolve_type(&mut self, t: &TypeExpr) -> Option<Type> {
        match &t.kind {
            TypeExprKind::Named(name) => {
                // Type parameters of the generic being instantiated.
                if let Some(ty) = self.subst.get(name) {
                    return Some(ty.clone());
                }
                if let Some(ty) = Type::from_name(name) {
                    return Some(ty);
                }
                if self.unit().generic_types.contains_key(name) {
                    self.missing_type_args(name, t.span);
                    return None;
                }
                if let Some(nt) = self.unit().types.get(name).cloned() {
                    self.sym_named_type(&nt, t.span);
                    return Some(nt.ty());
                }
                if self.pending_types.contains_key(name) || self.building.iter().any(|b| b == name)
                {
                    let nt = self.build_type(name, t.span)?;
                    self.sym_named_type(&nt, t.span);
                    return Some(nt.ty());
                }
                if let Some(st) = self.script_named(name) {
                    if st.is_interface() {
                        self.sym_interface_use(&st, t.span);
                    }
                    return Some(Type::Script(st));
                }
                // Host asset types (`prefab`, `sound`) are paths: `str`.
                if self.reg.asset_type_extensions(name).is_some() {
                    return Some(Type::Str);
                }
                // Host value types (`color`) are the type they stand for.
                if let Some(base) = self.reg.value_type_base(name) {
                    return Some(base.clone());
                }
                self.unknown_type(name, None, t.span);
                None
            }
            TypeExprKind::Qualified(path) => {
                let (module, name) = &**path;
                let Some(&u) = self.unit().imports.get(&module.name) else {
                    self.unknown_module(module);
                    return None;
                };
                self.sym_module_use(u, module.span);
                if let Some(st) = self.units[u]
                    .scripts
                    .get(&name.name)
                    .filter(|st| st.is_interface())
                    .cloned()
                {
                    self.sym_interface_use(&st, name.span);
                    return Some(Type::Script(st));
                }
                match self.units[u].types.get(&name.name).cloned() {
                    Some(nt) => {
                        self.sym_named_type(&nt, name.span);
                        Some(nt.ty())
                    }
                    None if self.failed_units[u] => None,
                    None if self.units[u].generic_types.contains_key(&name.name) => {
                        self.push_diag(
                            Diagnostic::error(
                                format!(
                                    "`{}.{}` is generic: write its type arguments",
                                    module.name, name.name
                                ),
                                name.span,
                            )
                            .with_note(format!(
                                "help: for example `{}.{}<int>`",
                                module.name, name.name
                            )),
                        );
                        None
                    }
                    None => {
                        self.unknown_type(&name.name, Some((&module.name, u)), name.span);
                        None
                    }
                }
            }
            TypeExprKind::Func { params, ret } => self.resolve_fn_type(params, ret.as_deref()),
            TypeExprKind::Applied { base, args } => self.resolve_applied(base, args),
            TypeExprKind::Array(inner) => {
                let elem = self.resolve_type(inner)?;
                if elem == Type::Unit {
                    self.error("arrays cannot contain `unit`", inner.span);
                    return None;
                }
                Some(Type::array(elem))
            }
            TypeExprKind::Map(key, value) => {
                let k = self.resolve_type(key);
                let v = self.resolve_type(value);
                let k = k?;
                if !k.is_map_key() {
                    self.push_diag(
                        Diagnostic::error(format!("`{k}` cannot be a map key"), key.span)
                            .with_note("map keys must have type `int`, `str`, `bool` or `entity`"),
                    );
                    return None;
                }
                let v = v?;
                if v == Type::Unit {
                    self.error("maps cannot contain `unit`", value.span);
                    return None;
                }
                Some(Type::map(k, v))
            }
        }
    }

    fn unknown_type(&mut self, name: &str, module: Option<(&str, usize)>, span: Span) {
        let (msg, cands): (String, Vec<String>) = match module {
            Some((m, u)) => (
                format!("unknown type `{name}` in module `{m}`"),
                self.units[u].types.keys().cloned().collect(),
            ),
            None => {
                if let Some(q) = self.imported_member(name, Member::Type) {
                    self.push_diag(
                        Diagnostic::error(format!("unknown type `{name}`"), span)
                            .with_note(format!(
                                "help: did you mean `{q}`? Imported names need their module prefix"
                            ))
                            .with_replacement(q),
                    );
                    return;
                }
                let mut c: Vec<String> = Type::BUILTIN_NAMES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect();
                c.extend(self.unit().types.keys().cloned());
                c.extend(self.pending_types.keys().cloned());
                c.extend(self.reg.asset_types().map(|(n, _)| n.to_string()));
                c.extend(self.reg.value_types().map(|(n, _)| n.to_string()));
                (format!("unknown type `{name}`"), c)
            }
        };
        let suggestion = match crate::suggest::type_alias_hint(name) {
            Some(alias) if module.is_none() => Some(alias.to_string()),
            _ => did_you_mean(name, cands.iter().map(String::as_str)),
        };
        self.push_diag(with_suggestion(Diagnostic::error(msg, span), suggestion));
    }

    /// A type declared in the current unit, building it first if it is
    /// still pending (constants and field defaults may use types declared
    /// later in the file).
    pub(super) fn local_type(&mut self, name: &str, span: Span) -> Option<NamedType> {
        if let Some(t) = self.unit().types.get(name) {
            return Some(t.clone());
        }
        if self.pending_types.contains_key(name) {
            return self.build_type(name, span);
        }
        None
    }

    /// Resolves a type for a variable/parameter (which cannot be `unit`).
    pub(super) fn resolve_value_type(&mut self, t: &TypeExpr) -> Option<Type> {
        let ty = self.resolve_type(t)?;
        if ty == Type::Unit {
            self.error("variables and parameters cannot have type `unit`", t.span);
            return None;
        }
        Some(ty)
    }

    /// Resolves an expression that names a module or a type: `util`,
    /// `State`, `util.State`. Variables shadow modules and types.
    pub(super) fn static_path(&mut self, e: &Expr) -> Option<StaticPath> {
        match &e.kind {
            ExprKind::Ident(name) => {
                let unit = self.unit();
                // Most scripts import nothing and declare no types.
                if unit.imports.is_empty() && unit.types.is_empty() && self.pending_types.is_empty()
                {
                    return None;
                }
                if self.is_variable(name) {
                    return None;
                }
                if let Some(&u) = self.unit().imports.get(name) {
                    self.sym_module_use(u, e.span);
                    return Some(StaticPath::Module(u));
                }
                let nt = self.local_type(name, e.span)?;
                self.sym_named_type(&nt, e.span);
                Some(StaticPath::Type(nt))
            }
            ExprKind::Field { object, field } => match self.static_path(object)? {
                StaticPath::Module(u) => {
                    let nt = self.units[u].types.get(&field.name).cloned()?;
                    self.sym_named_type(&nt, field.span);
                    Some(StaticPath::Type(nt))
                }
                StaticPath::Type(_) => None,
            },
            _ => None,
        }
    }
}

/// The static type of a constant value.
fn value_type(v: &Value) -> Type {
    match v {
        Value::Unit => Type::Unit,
        Value::Bool(_) => Type::Bool,
        Value::Int(_) => Type::Int,
        Value::Float(_) => Type::Float,
        Value::Vec2(_) => Type::Vec2,
        Value::Vec3(_) => Type::Vec3,
        Value::Quat(_) => Type::Quat,
        Value::Entity(_) => Type::Entity,
        Value::Str(_) => Type::Str,
        Value::Struct(s) => Type::Struct(Rc::clone(&s.ty)),
        Value::Enum(e) => Type::Enum(Rc::clone(&e.ty)),
        // Arrays and maps are never constants.
        Value::Array(_) | Value::Map(_) => Type::Unit,
    }
}
