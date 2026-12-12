//! Scripts as types: script imports, handles, `pub` members and signals.
//!
//! Importing a *script* (a file with variables, signals or `pub fn`s; see
//! [`crate::interface`]) makes its name a type: a handle to the instance
//! of that script attached to some entity. At run time a handle is the
//! entity; everything a handle does — `valid()`, reading and writing its
//! public variables, calling its `pub fn`s, connecting to its signals —
//! is checked here against the script's [`ScriptInterface`] and compiled
//! to a host call the host answers (`HostRegistry::enable_script_handles`),
//! one import per distinct operation.
//!
//! Signals are declared at the top level (`signal opened(by: entity)`),
//! emitted by their own script (`opened.emit(self)`) and connected to a
//! function of this script (`opened.connect(on_opened)`) or a `pub fn` of
//! another (`door.opened.connect(lamp.turn_on)`). A connected function
//! takes exactly the signal's values, or none.

use super::{Checker, ImportKey, ScriptImportKey, with_suggestion};
use crate::ast::{Expr, ExprKind, Ident, Program};
use crate::diagnostic::Diagnostic;
use crate::host::ScriptOp;
use crate::interface::{PublicFn, PublicVar, ScriptInterface, SignalInfo, connectable};
use crate::modules::ScriptImport;
use crate::span::Span;
use crate::suggest::did_you_mean;
use crate::symbols::SymbolKind;
use crate::tir::{TExpr, TExprKind, TPlace};
use crate::types::{ScriptType, Type};
use std::rc::Rc;

/// A signal declared by the root script.
#[derive(Clone, Debug)]
pub(super) struct SignalSym {
    pub(super) name: String,
    pub(super) params: Vec<(String, Option<Type>)>,
}

/// Where a signal lives: the script running this code (`None`) or the
/// script of a handle.
pub(super) struct SignalRef {
    /// The handle expression, or `None` for the script's own signal.
    pub(super) source: Option<TExpr>,
    pub(super) script: Rc<str>,
    pub(super) name: String,
    pub(super) params: Vec<Type>,
}

/// A function a signal can be connected to.
struct FnRef {
    /// The handle expression, or `None` for a function of this script.
    target: Option<TExpr>,
    script: Rc<str>,
    name: String,
    params: Vec<Type>,
}

impl<C> Checker<'_, C> {
    /// Registers the script imports of the current unit (their names are
    /// script types).
    pub(super) fn declare_script_imports(&mut self, imports: &[ScriptImport]) {
        for imp in imports {
            let name = imp.alias.name.as_str();
            let reserved = crate::builtins::BUILTIN_MODULES.contains(&name)
                || self.host_modules.contains(name)
                || Type::from_name(name).is_some()
                || crate::builtins::BUILTIN_FUNCTIONS.contains(&name);
            if reserved {
                self.push_diag(
                    Diagnostic::error(
                        format!("cannot import a script as `{name}`: the name is reserved"),
                        imp.alias.span,
                    )
                    .with_note("help: choose another name with `import \"...\" as name`"),
                );
                continue;
            }
            if self.unit().imports.contains_key(name) || self.unit().scripts.contains_key(name) {
                self.error(
                    format!("the name `{name}` is imported twice"),
                    imp.alias.span,
                );
                continue;
            }
            if self.reg.script_host().is_none() {
                self.push_diag(
                    Diagnostic::error(
                        format!(
                            "`{}` is a script (it declares variables, signals or `pub fn`s) and this host does not support script handles",
                            imp.path
                        ),
                        imp.span,
                    )
                    .with_note("only modules of functions, constants and types can be imported here"),
                );
                continue;
            }
            let cur = self.cur;
            self.units[cur]
                .scripts
                .insert(name.to_string(), Rc::new(ScriptType::new(&imp.path)));
        }
    }

    /// The script type named `name` in the current unit.
    pub(super) fn script_named(&self, name: &str) -> Option<Rc<ScriptType>> {
        let unit = self.unit();
        if unit.scripts.is_empty() {
            return None;
        }
        unit.scripts.get(name).cloned()
    }

    /// Reports `module` (the left side of `module.Name` in a type or a
    /// struct literal) as not an imported module. An imported *script*
    /// gets its own message: scripts are entity components, so their types
    /// cannot be shared; that is what modules are for.
    pub(super) fn unknown_module(&mut self, module: &Ident) {
        let name = &module.name;
        if self.script_named(name).is_some() {
            self.push_diag(
                Diagnostic::error(
                    format!("`{name}` is a script; put shared types in a module"),
                    module.span,
                )
                .with_note(format!(
                    "help: `{name}.spk` declares variables, signals or `pub fn`s, so importing it gives the handle type `{name}`, not its contents; move the types into a file without them (for example `{name}_types.spk`) and import that from both scripts"
                )),
            );
            return;
        }
        let suggestion = did_you_mean(name, self.unit().imports.keys().map(String::as_str));
        self.push_diag(with_suggestion(
            Diagnostic::error(format!("unknown module `{name}`"), module.span),
            suggestion,
        ));
    }

    /// Declares the root script's signals.
    pub(super) fn declare_signals(&mut self, program: &Program) {
        for decl in &program.signals {
            let name = &decl.name.name;
            if self.signal_map.contains_key(name) {
                self.error(format!("duplicate signal `{name}`"), decl.name.span);
                continue;
            }
            if self.global_map.contains_key(name)
                || self.unit().funcs.contains_key(name)
                || !self.check_unique_name(&decl.name, "signal")
            {
                if self.global_map.contains_key(name) || self.unit().funcs.contains_key(name) {
                    self.error(
                        format!(
                            "signal `{name}` conflicts with a variable or function of the same name"
                        ),
                        decl.name.span,
                    );
                }
                continue;
            }
            if !self.check_var_name(&decl.name) {
                continue;
            }
            let mut params = Vec::with_capacity(decl.params.len());
            let mut seen = std::collections::HashSet::new();
            for p in &decl.params {
                if !seen.insert(p.name.name.as_str()) {
                    self.error(
                        format!("duplicate parameter `{}`", p.name.name),
                        p.name.span,
                    );
                }
                let ty = self.resolve_value_type(&p.ty);
                let ty = ty.filter(|t| self.deny_fn_type(t, "signal parameters", p.ty.span));
                params.push((p.name.name.clone(), ty));
            }
            self.sym_signal_decl(&decl.name, &params);
            let idx = u32::try_from(self.signals.len()).unwrap_or(u32::MAX);
            self.signal_map.insert(name.clone(), idx);
            self.signals.push(SignalSym {
                name: name.clone(),
                params,
            });
        }
    }

    /// Records an import of a script-handle operation.
    fn script_import(
        &mut self,
        script: &Rc<str>,
        op: ScriptOp,
        params: Vec<Type>,
        ret: Type,
    ) -> u32 {
        self.import_key(ImportKey::Script(ScriptImportKey {
            script: Rc::clone(script),
            op,
            params,
            ret,
        }))
    }

    /// The interface of the script type `st`, or `None` after reporting
    /// why it is unknown (nothing is reported for a script whose interface
    /// failed: its import already has the errors).
    fn interface_of(&mut self, st: &ScriptType, span: Span) -> Option<Rc<ScriptInterface>> {
        if let Some(i) = self.interfaces.get(&st.path) {
            return Some(Rc::clone(i));
        }
        if self.interface_only || self.interfaces.has_failed(&st.path) {
            return None;
        }
        self.push_diag(
            Diagnostic::error(
                format!("the members of `{}` are not known here", st.name),
                span,
            )
            .with_note(format!(
                "help: import the script to use them: `import \"{}\"`",
                st.path
            )),
        );
        None
    }

    /// `e.script(name)`: the handle of script `name` on entity `e` (or on
    /// the entity of another handle).
    pub(super) fn check_script_of(&mut self, recv: TExpr, args: &[Expr], span: Span) -> TExpr {
        let [arg] = args else {
            self.push_diag(
                Diagnostic::error(
                    format!(
                        "`script` takes 1 argument (a script name), found {}",
                        args.len()
                    ),
                    span,
                )
                .with_note("example: `other.script(health).hp`"),
            );
            return TExpr::error(span);
        };
        if let ExprKind::Field { .. } = &arg.kind
            && let Some(st) = self.qualified_interface(arg)
        {
            if !recv.ty.is_entity_like() {
                self.error(
                    format!("`script` is a method of entities, not of `{}`", recv.ty),
                    span,
                );
                return TExpr::error(span);
            }
            return TExpr {
                kind: recv.kind,
                ty: Type::Script(st),
                span,
            };
        }
        let ExprKind::Ident(name) = &arg.kind else {
            self.push_diag(
                Diagnostic::error(
                    "the argument of `script` must be the name of an imported script",
                    arg.span,
                )
                .with_note("example: `import \"scripts/health.spk\"` then `other.script(health)`"),
            );
            return TExpr::error(span);
        };
        let Some(st) = self.script_named(name) else {
            let d = Diagnostic::error(format!("`{name}` is not an imported script"), arg.span);
            let own = std::path::Path::new(&*self.unit().path)
                .file_stem()
                .is_some_and(|stem| stem.to_string_lossy() == name.as_str());
            let d = if own {
                d.with_note(format!(
                    "help: a script names its own type after importing itself: `import \"{}\"`",
                    self.unit().path
                ))
            } else if self.unit().imports.contains_key(name.as_str()) {
                d.with_note(format!(
                    "`{name}` is a module (it declares no variables, signals or `pub fn`s), so it is never attached to an entity"
                ))
            } else {
                let cands: Vec<&str> = self.unit().scripts.keys().map(String::as_str).collect();
                match did_you_mean(name, cands) {
                    Some(s) => d
                        .with_note(format!("help: did you mean `{s}`?"))
                        .with_replacement(s),
                    None => d.with_note(format!(
                        "help: import the script first: `import \"scripts/{name}.spk\"`"
                    )),
                }
            };
            self.push_diag(d);
            return TExpr::error(span);
        };
        if !recv.ty.is_entity_like() {
            self.error(
                format!("`script` is a method of entities, not of `{}`", recv.ty),
                span,
            );
            return TExpr::error(span);
        }
        if st.is_interface() {
            self.sym_interface_use(&st, arg.span);
        }
        TExpr {
            kind: recv.kind,
            ty: Type::Script(st),
            span,
        }
    }

    /// `h.name` on a script handle.
    pub(super) fn check_handle_field(
        &mut self,
        obj: TExpr,
        st: &Rc<ScriptType>,
        field: &Ident,
        span: Span,
    ) -> TExpr {
        if field.name == "entity" {
            return TExpr {
                kind: obj.kind,
                ty: Type::Entity,
                span,
            };
        }
        if self.allow_signal_ref {
            self.allow_signal_ref = false;
            if let Some(iface) = self.interfaces.get(&st.path).cloned()
                && let Some(sig) = iface.signal(&field.name)
            {
                self.sym_handle_member(SymbolKind::Signal, st, &field.name, field.span);
                return self.signal_expr(
                    SignalRef {
                        source: Some(obj),
                        script: Rc::clone(&st.path),
                        name: sig.name.clone(),
                        params: sig.param_types(),
                    },
                    span,
                );
            }
        }
        if self.allow_fn_ref {
            self.allow_fn_ref = false;
            if let Some(iface) = self.interfaces.get(&st.path).cloned()
                && let Some(f) = iface.function(&field.name)
            {
                self.sym_handle_member(SymbolKind::Function, st, &field.name, field.span);
                let r = FnRef {
                    target: Some(obj),
                    script: Rc::clone(&st.path),
                    name: f.name.clone(),
                    params: f.param_types(),
                };
                return self.fn_ref_expr(r, span);
            }
        }
        let Some(iface) = self.interface_of(st, field.span) else {
            return TExpr::error(span);
        };
        if let Some(v) = iface.variable(&field.name) {
            self.sym_handle_member(SymbolKind::Global, st, &field.name, field.span);
            let get = self.script_import(
                &st.path,
                ScriptOp::Get(Rc::from(v.name.as_str())),
                Vec::new(),
                v.ty.clone(),
            );
            return TExpr {
                kind: TExprKind::CallHost(get, vec![obj]),
                ty: v.ty.clone(),
                span,
            };
        }
        if iface.function(&field.name).is_some() {
            self.error(
                format!(
                    "`{}` is a function of `{}`; call it with `{}(...)`",
                    field.name, st.name, field.name
                ),
                field.span,
            );
            return TExpr::error(span);
        }
        if iface.signal(&field.name).is_some() {
            self.push_diag(
                Diagnostic::error(
                    format!("`{}` is a signal of `{}`", field.name, st.name),
                    field.span,
                )
                .with_note(format!(
                    "help: connect a function to it: `h.{}.connect(f)`",
                    field.name
                )),
            );
            return TExpr::error(span);
        }
        self.unknown_handle_member(&iface, st, field, false);
        TExpr::error(span)
    }

    fn unknown_handle_member(
        &mut self,
        iface: &ScriptInterface,
        st: &ScriptType,
        member: &Ident,
        call: bool,
    ) {
        let mut cands: Vec<&str> = vec!["entity", "valid"];
        cands.extend(iface.variables.iter().map(|v| v.name.as_str()));
        cands.extend(iface.functions.iter().map(|f| f.name.as_str()));
        cands.extend(iface.signals.iter().map(|s| s.name.as_str()));
        let what = if call { "function" } else { "member" };
        let mut d = Diagnostic::error(
            format!("`{}` has no public {what} `{}`", st.name, member.name),
            member.span,
        );
        d = match did_you_mean(&member.name, cands) {
            Some(s) => d.with_note(format!("help: did you mean `{s}`?")).with_replacement(s),
            None => d.with_note(format!(
                "other scripts see only the `export var`, `pub var`, `pub let`, `pub fn` and `signal` declarations of `{}`",
                st.path
            )),
        };
        self.push_diag(d);
    }

    /// `h.name = value` (and compound assignments) on a script handle.
    pub(super) fn check_handle_place(
        &mut self,
        obj: TExpr,
        st: &Rc<ScriptType>,
        field: &Ident,
    ) -> Option<(TPlace, Type)> {
        let iface = self.interface_of(st, field.span)?;
        let Some(v) = iface.variable(&field.name) else {
            if field.name == "entity" {
                self.error("cannot assign to the entity of a handle", field.span);
            } else {
                self.unknown_handle_member(&iface, st, field, false);
            }
            return None;
        };
        self.sym_handle_member(SymbolKind::Global, st, &field.name, field.span);
        if !v.writable {
            self.push_diag(
                Diagnostic::error(
                    format!("`{}.{}` is read-only (`pub let`)", st.name, v.name),
                    field.span,
                )
                .with_note(
                    "declare it with `pub var` in the script to let other scripts change it",
                ),
            );
            return None;
        }
        let name: Rc<str> = Rc::from(v.name.as_str());
        let getter = self.script_import(
            &st.path,
            ScriptOp::Get(Rc::clone(&name)),
            Vec::new(),
            v.ty.clone(),
        );
        let setter = self.script_import(
            &st.path,
            ScriptOp::Set(name),
            vec![v.ty.clone()],
            Type::Unit,
        );
        Some((
            TPlace::Prop {
                object: obj,
                getter,
                setter,
            },
            v.ty.clone(),
        ))
    }

    /// `h.method(args)` on a script handle: `valid()` or a `pub fn`.
    pub(super) fn check_handle_call(
        &mut self,
        recv: TExpr,
        st: &Rc<ScriptType>,
        method: &Ident,
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        if method.name == "valid" {
            if !self.arity_ok("method", "valid", 0, args.len(), span) {
                return TExpr::error(span);
            }
            let imp = self.script_import(&st.path, ScriptOp::Valid, Vec::new(), Type::Bool);
            return TExpr {
                kind: TExprKind::CallHost(imp, vec![recv]),
                ty: Type::Bool,
                span,
            };
        }
        let Some(iface) = self.interface_of(st, method.span) else {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            return TExpr::error(span);
        };
        let Some(f) = iface.function(&method.name).cloned() else {
            for a in args {
                let _ = self.check_expr(a, None);
            }
            if iface.variable(&method.name).is_some() {
                self.error(
                    format!(
                        "`{}` is a variable of `{}`, not a function; remove the parentheses",
                        method.name, st.name
                    ),
                    method.span,
                );
            } else {
                self.unknown_handle_member(&iface, st, method, true);
            }
            return TExpr::error(span);
        };
        self.sym_handle_member(SymbolKind::Function, st, &method.name, method.span);
        if self.const_context {
            return self.const_call_error(&method.name, span);
        }
        let params = f.param_types();
        let targs = self.check_args(args, &params);
        if !self.arity_ok(
            "function",
            &format!("{}.{}", st.name, f.name),
            params.len(),
            args.len(),
            span,
        ) || targs.iter().any(TExpr::is_error)
        {
            return TExpr::error(span);
        }
        let imp = self.script_import(
            &st.path,
            ScriptOp::Call(Rc::from(f.name.as_str())),
            params,
            f.ret.clone(),
        );
        let mut all = Vec::with_capacity(targs.len() + 1);
        all.push(recv);
        all.extend(targs);
        TExpr {
            kind: TExprKind::CallHost(imp, all),
            ty: f.ret,
            span,
        }
    }

    /// The root script's signal `name`, if it declares one (and no local
    /// shadows it).
    pub(super) fn own_signal(&self, name: &str) -> Option<SignalRef> {
        if !self.is_root() || self.signals.is_empty() || self.lookup_local(name).is_some() {
            return None;
        }
        let sig = &self.signals[*self.signal_map.get(name)? as usize];
        Some(SignalRef {
            source: None,
            script: Rc::clone(&self.units[0].path),
            name: sig.name.clone(),
            params: sig
                .params
                .iter()
                .map(|(_, t)| t.clone().unwrap_or(Type::Unit))
                .collect(),
        })
    }

    /// A bare signal name used as a value.
    pub(super) fn signal_value_error(&mut self, name: &str, span: Span) {
        self.push_diag(
            Diagnostic::error(format!("`{name}` is a signal, not a value"), span).with_note(format!(
                "help: emit it with `{name}.emit(...)` or connect a function with `{name}.connect(f)`"
            )),
        );
    }

    /// Packs a signal reference (the receiver of `emit`/`connect`) into
    /// an expression the method call unpacks.
    fn signal_expr(&mut self, r: SignalRef, span: Span) -> TExpr {
        let idx = u32::try_from(self.pending_signals.len()).unwrap_or(u32::MAX);
        self.pending_signals.push(Some(r));
        TExpr {
            kind: TExprKind::SignalRef(idx),
            ty: Type::Unit,
            span,
        }
    }

    fn fn_ref_expr(&mut self, r: FnRef, span: Span) -> TExpr {
        let idx = u32::try_from(self.pending_fn_refs.len()).unwrap_or(u32::MAX);
        self.pending_fn_refs
            .push(Some((r.target, r.script, r.name, r.params)));
        TExpr {
            kind: TExprKind::FnRef(idx),
            ty: Type::Unit,
            span,
        }
    }

    /// `signal.emit(args)`, `signal.connect(f)` and `signal.disconnect(f)`.
    pub(super) fn check_signal_method(
        &mut self,
        sig: SignalRef,
        method: &Ident,
        args: &[Expr],
        span: Span,
    ) -> TExpr {
        let display = match &sig.source {
            None => sig.name.clone(),
            Some(_) => format!("{}.{}", ScriptType::new(&sig.script).name, sig.name),
        };
        if self.const_context {
            return self.const_call_error(&format!("{display}.{}", method.name), span);
        }
        match method.name.as_str() {
            "emit" => {
                if let Some(src) = &sig.source {
                    self.push_diag(
                        Diagnostic::error(format!("only `{}` can emit its signal `{}`", sig.script, sig.name), src.span)
                            .with_note("other scripts connect functions to a signal; to make the script emit it, call one of its `pub fn`s"),
                    );
                    for a in args {
                        let _ = self.check_expr(a, None);
                    }
                    return TExpr::error(span);
                }
                let targs = self.check_args(args, &sig.params);
                if !self.arity_ok("signal", &display, sig.params.len(), args.len(), span)
                    || targs.iter().any(TExpr::is_error)
                    || sig.params.contains(&Type::Unit)
                {
                    return TExpr::error(span);
                }
                let imp = self.script_import(
                    &sig.script,
                    ScriptOp::Emit(Rc::from(sig.name.as_str())),
                    sig.params.clone(),
                    Type::Unit,
                );
                let mut all = vec![TExpr {
                    kind: TExprKind::SelfEntity,
                    ty: Type::Entity,
                    span,
                }];
                all.extend(targs);
                TExpr {
                    kind: TExprKind::CallHost(imp, all),
                    ty: Type::Unit,
                    span,
                }
            }
            "connect" | "disconnect" => {
                let connect = method.name == "connect";
                let [arg] = args else {
                    self.push_diag(
                        Diagnostic::error(
                            format!("`{}` takes 1 argument (a function), found {}", method.name, args.len()),
                            span,
                        )
                        .with_note(format!("example: `{display}.{}(on_{})` or `{display}.{}(other.script(lamp).turn_on)`", method.name, sig.name, method.name)),
                    );
                    return TExpr::error(span);
                };
                if self.is_fn_value_arg(arg) {
                    return self.connect_fn_value(sig, connect, arg, &display, span);
                }
                let Some(target) = self.check_fn_ref(arg) else {
                    return TExpr::error(span);
                };
                if !connectable(&sig.params, &[], &target.params) {
                    let want = sig
                        .params
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let have = target
                        .params
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.push_diag(
                        Diagnostic::error(
                            format!("`{}` cannot be connected to `{display}`: it takes ({have}) but the signal passes ({want})", target.name),
                            arg.span,
                        )
                        .with_note("a connected function takes exactly the signal's values, or nothing"),
                    );
                    return TExpr::error(span);
                }
                let self_entity = || TExpr {
                    kind: TExprKind::SelfEntity,
                    ty: Type::Entity,
                    span,
                };
                let source = sig.source.unwrap_or_else(self_entity);
                let target_entity = target.target.unwrap_or_else(self_entity);
                let (signal, tscript, function) = (
                    Rc::from(sig.name.as_str()),
                    target.script,
                    Rc::from(target.name.as_str()),
                );
                let op = if connect {
                    ScriptOp::Connect {
                        signal,
                        target: tscript,
                        function,
                    }
                } else {
                    ScriptOp::Disconnect {
                        signal,
                        target: tscript,
                        function,
                    }
                };
                let imp = self.script_import(&sig.script, op, sig.params, Type::Unit);
                TExpr {
                    kind: TExprKind::CallHost(imp, vec![source, target_entity]),
                    ty: Type::Unit,
                    span,
                }
            }
            other => {
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                let mut d = Diagnostic::error(
                    format!("unknown method `{other}` on signal `{display}`"),
                    method.span,
                )
                .with_note("signals have `emit(...)`, `connect(f)` and `disconnect(f)`");
                if let Some(s) = did_you_mean(other, ["emit", "connect", "disconnect"]) {
                    d = d
                        .with_note(format!("help: did you mean `{s}`?"))
                        .with_replacement(s);
                }
                self.push_diag(d);
                TExpr::error(span)
            }
        }
    }

    /// Is the argument of `connect`/`disconnect` a function value (a lambda
    /// or a variable of function type) rather than a function's name?
    fn is_fn_value_arg(&self, arg: &Expr) -> bool {
        match &arg.kind {
            ExprKind::Lambda(_) | ExprKind::CallValue { .. } | ExprKind::Index { .. } => true,
            ExprKind::Ident(name) => match self.lookup_local(name) {
                Some(b) => matches!(b.ty, Some(Type::Func(_))),
                None => self
                    .lookup_global(name)
                    .is_some_and(|(_, g)| matches!(g.ty, Some(Type::Func(_)))),
            },
            _ => false,
        }
    }

    /// `signal.connect(f)` with a function value `f`.
    fn connect_fn_value(
        &mut self,
        sig: SignalRef,
        connect: bool,
        arg: &Expr,
        display: &str,
        span: Span,
    ) -> TExpr {
        let want = Type::Func(Rc::new(crate::types::FuncType::new(
            sig.params.clone(),
            Type::Unit,
        )));
        let f = self.check_expr(arg, Some(&want));
        if f.is_error() {
            return TExpr::error(span);
        }
        if !connect {
            self.push_diag(
                Diagnostic::error("a function value cannot be disconnected", arg.span)
                    .with_note("every lambda is a new function, so there is nothing to compare it with; connect a named function (`on_opened`) to disconnect it later, or check a flag in the lambda"),
            );
            return TExpr::error(span);
        }
        if f.ty != want {
            self.push_diag(
                Diagnostic::error(
                    format!("`{display}` passes ({}), so a connected function value must be a `{want}`, found `{}`", sig.params.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "), f.ty),
                    arg.span,
                )
                .with_note("help: take exactly the signal's values: `fn(...) { ... }` with one parameter per value"),
            );
            return TExpr::error(span);
        }
        let Some(function) = self.connect_dispatcher(&want) else {
            return TExpr::error(span);
        };
        let self_entity = || TExpr {
            kind: TExprKind::SelfEntity,
            ty: Type::Entity,
            span,
        };
        let source = sig.source.unwrap_or_else(self_entity);
        let op = ScriptOp::ConnectValue {
            signal: Rc::from(sig.name.as_str()),
            target: Rc::clone(&self.units[0].path),
            function: Rc::from(function.as_str()),
        };
        let imp = self.script_import(&sig.script, op, sig.params, Type::Unit);
        TExpr {
            kind: TExprKind::CallHost(imp, vec![source, self_entity(), f]),
            ty: Type::Unit,
            span,
        }
    }

    /// The function named by the argument of `connect`: `name` (a function
    /// of this script) or `h.name` (a `pub fn` of a handle's script).
    fn check_fn_ref(&mut self, arg: &Expr) -> Option<FnRef> {
        match &arg.kind {
            ExprKind::Ident(name) if self.lookup_local(name).is_none() => {
                let Some(&idx) = self.unit().funcs.get(name.as_str()) else {
                    let _ = self.check_expr(arg, None);
                    return None;
                };
                if !self.is_root() {
                    self.error(
                        "only a script's own functions or `pub fn`s of handles can be connected",
                        arg.span,
                    );
                    return None;
                }
                self.sym_fn_use(idx, arg.span);
                let sig = self.funcs[idx as usize].clone();
                if sig.params.iter().any(Option::is_none) {
                    return None;
                }
                Some(FnRef {
                    target: None,
                    script: Rc::clone(&self.units[0].path),
                    name: name.clone(),
                    params: sig.params.into_iter().flatten().collect(),
                })
            }
            ExprKind::Field { .. } => {
                self.allow_fn_ref = true;
                let e = self.check_expr(arg, None);
                self.allow_fn_ref = false;
                match e.kind {
                    TExprKind::FnRef(i) => {
                        let (target, script, name, params) = self
                            .pending_fn_refs
                            .get_mut(i as usize)
                            .and_then(Option::take)?;
                        Some(FnRef {
                            target,
                            script,
                            name,
                            params,
                        })
                    }
                    TExprKind::Error => None,
                    _ => {
                        self.push_diag(
                            Diagnostic::error("expected a function to connect", arg.span)
                                .with_note("name a function of this script (`on_opened`) or a `pub fn` of a handle (`other.script(lamp).turn_on`)"),
                        );
                        None
                    }
                }
            }
            _ => {
                let _ = self.check_expr(arg, None);
                self.push_diag(
                    Diagnostic::error("expected a function to connect", arg.span)
                        .with_note("name a function of this script (`on_opened`) or a `pub fn` of a handle (`other.script(lamp).turn_on`)"),
                );
                None
            }
        }
    }

    /// The root script's own interface, from its declarations.
    pub(super) fn root_interface(
        &self,
        program: &Program,
        global_types: &[Option<Type>],
    ) -> ScriptInterface {
        let mut variables = Vec::new();
        let mut gi = 0usize;
        for item in &program.items {
            match item {
                crate::ast::Item::Global(g) if !g.constant => {
                    let ty = global_types.get(gi).cloned().flatten();
                    gi += 1;
                    if (g.export || g.public)
                        && let Some(ty) = ty
                    {
                        variables.push(PublicVar {
                            name: g.name.name.clone(),
                            ty,
                            writable: g.mutable,
                            exported: g.export,
                        });
                    }
                }
                _ => {}
            }
        }
        let functions = program
            .items
            .iter()
            .filter_map(|i| match i {
                crate::ast::Item::Fn(f) if f.public => Some(f),
                _ => None,
            })
            .filter_map(|f| {
                let idx = *self.units[0].funcs.get(&f.name.name)?;
                let sig = self.funcs.get(idx as usize)?;
                let params: Option<Vec<(String, Type)>> = f
                    .params
                    .iter()
                    .zip(&sig.params)
                    .map(|(p, t)| t.clone().map(|t| (p.name.name.clone(), t)))
                    .collect();
                Some(PublicFn {
                    name: f.name.name.clone(),
                    params: params?,
                    ret: sig.ret.clone(),
                })
            })
            .collect();
        let signals = self
            .signals
            .iter()
            .filter_map(|s| {
                let params: Option<Vec<(String, Type)>> = s
                    .params
                    .iter()
                    .map(|(n, t)| t.clone().map(|t| (n.clone(), t)))
                    .collect();
                Some(SignalInfo {
                    name: s.name.clone(),
                    params: params?,
                })
            })
            .collect();
        ScriptInterface {
            path: self.units[0].path.to_string(),
            variables,
            functions,
            signals,
            implements: self
                .root_implements
                .iter()
                .map(ToString::to_string)
                .collect(),
        }
    }
}
