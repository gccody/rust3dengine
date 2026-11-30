//! Script instances: a module plus per-instance state.
//!
//! Every entity that has a script attached owns one [`Instance`]. All
//! instances of the same script share one [`Module`] (via `Rc`) and differ
//! only in their global variables and `self` entity.

use crate::bytecode::{GlobalInit, Module};
use crate::host::HookId;
use crate::types::Type;
use crate::value::Value;
use crate::vm::{RuntimeError, Vm};
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

/// Errors from [`Instance::set_export`] / [`Instance::set_global`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportError {
    /// No exported (or global) variable has this name.
    Unknown(String),
    /// The value's type does not match the variable's type.
    TypeMismatch {
        /// Variable name.
        name: String,
        /// The variable's declared type.
        expected: Type,
        /// The runtime kind of the rejected value.
        found: &'static str,
    },
    /// The variable is a `let` constant.
    Immutable(String),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportError::Unknown(n) => write!(f, "no variable named `{n}`"),
            ExportError::TypeMismatch {
                name,
                expected,
                found,
            } => write!(
                f,
                "`{name}` has type `{expected}`, cannot assign a `{found}`"
            ),
            ExportError::Immutable(n) => write!(f, "`{n}` is immutable"),
        }
    }
}

impl std::error::Error for ExportError {}

/// What [`Instance::migrate`] did with each global variable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MigrationReport {
    /// `var`s whose value was carried over (same name, same type).
    pub preserved: Vec<String>,
    /// Globals that exist in both versions but were re-initialized because
    /// their type changed or either version declares them with `let`.
    pub reset: Vec<String>,
    /// Globals that are new in the new module (initialized normally).
    pub added: Vec<String>,
    /// Globals of the old module that no longer exist (values dropped).
    pub removed: Vec<String>,
}

/// A running script: shared module + per-instance globals + `self` entity.
pub struct Instance<C> {
    module: Rc<Module<C>>,
    globals: Vec<Value>,
    self_entity: u64,
}

impl<C> fmt::Debug for Instance<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Instance")
            .field("module", &self.module.path())
            .field("self_entity", &self.self_entity)
            .field("globals", &self.globals)
            .finish()
    }
}

/// Deep-copies arrays so that the copy shares no mutable state.
fn deep_clone(v: &Value) -> Value {
    match v {
        Value::Array(items) => match items.try_borrow() {
            Ok(items) => Value::Array(Rc::new(RefCell::new(
                items.iter().map(deep_clone).collect(),
            ))),
            Err(_) => v.clone(),
        },
        other => other.clone(),
    }
}

impl<C> Instance<C> {
    /// Creates an instance bound to `self_entity`.
    ///
    /// Globals with constant initializers (including every `export var`)
    /// already hold their initial values; all others hold their type's
    /// default until [`Instance::init_globals`] runs.
    #[must_use]
    pub fn new(module: Rc<Module<C>>, self_entity: u64) -> Self {
        let globals = module
            .globals
            .iter()
            .zip(&module.global_inits)
            .map(|(info, init)| match init {
                GlobalInit::Const(v) => v.clone(),
                GlobalInit::Default | GlobalInit::Func(_) => info.ty.default_value(),
            })
            .collect();
        Self {
            module,
            globals,
            self_entity,
        }
    }

    /// Runs the non-constant global initializers in declaration order. They
    /// share one instruction/allocation budget (see [`VmConfig`](crate::VmConfig)).
    ///
    /// Call this once after [`Instance::new`] (and before applying saved
    /// export values with [`Instance::set_export`]).
    ///
    /// # Errors
    /// Returns the first runtime error raised by an initializer.
    pub fn init_globals(&mut self, vm: &mut Vm, ctx: &mut C) -> Result<(), RuntimeError> {
        self.run_initializers(vm, ctx, None)
    }

    fn run_initializers(
        &mut self,
        vm: &mut Vm,
        ctx: &mut C,
        skip: Option<&[bool]>,
    ) -> Result<(), RuntimeError> {
        let Instance {
            module,
            globals,
            self_entity,
        } = self;
        // All initializers of one batch share a single instruction and
        // allocation budget, so many slow initializers cannot multiply it.
        let mut meter = vm.new_meter();
        for (i, init) in module.global_inits.iter().enumerate() {
            if skip.is_some_and(|s| s.get(i).copied().unwrap_or(false)) {
                continue;
            }
            if let GlobalInit::Func(f) = init {
                vm.execute_metered(module, globals, *self_entity, *f, &[], ctx, &mut meter)?;
            }
        }
        Ok(())
    }

    /// The module this instance runs.
    #[must_use]
    pub fn module(&self) -> &Rc<Module<C>> {
        &self.module
    }

    /// The entity bound to `self`.
    #[must_use]
    pub fn self_entity(&self) -> u64 {
        self.self_entity
    }

    /// Rebinds `self` (e.g. when the host remaps entity handles).
    pub fn set_self_entity(&mut self, entity: u64) {
        self.self_entity = entity;
    }

    /// Returns `true` if the script defines the named hook.
    #[must_use]
    pub fn has_hook(&self, name: &str) -> bool {
        self.module.has_hook(name)
    }

    /// Returns `true` if the script defines the hook (no string lookup).
    #[must_use]
    pub fn has_hook_id(&self, hook: HookId) -> bool {
        self.module.has_hook_id(hook)
    }

    /// Calls a lifecycle hook by name.
    ///
    /// Returns `Ok(Value::Unit)` without doing anything if the script does
    /// not define the hook.
    ///
    /// # Errors
    /// Fails if `name` was never declared as a hook in the registry, if the
    /// arguments do not match the hook signature, or if the script faults.
    pub fn call_hook(
        &mut self,
        vm: &mut Vm,
        name: &str,
        args: &[Value],
        ctx: &mut C,
    ) -> Result<Value, RuntimeError> {
        match self.module.hook_id(name) {
            Some(id) => self.call_hook_id(vm, id, args, ctx),
            None => Err(RuntimeError::new(
                format!("`{name}` is not a declared hook"),
                self.module.path(),
            )),
        }
    }

    /// Calls a lifecycle hook by pre-resolved id (the fast path for per-frame
    /// hooks). Returns `Ok(Value::Unit)` if the script does not define it.
    ///
    /// # Errors
    /// Fails if the arguments do not match the hook signature or if the
    /// script faults.
    pub fn call_hook_id(
        &mut self,
        vm: &mut Vm,
        hook: HookId,
        args: &[Value],
        ctx: &mut C,
    ) -> Result<Value, RuntimeError> {
        match self.module.hook_table.get(hook.index()).copied().flatten() {
            Some(func) => self.call_index(vm, func, args, ctx),
            None => Ok(Value::Unit),
        }
    }

    /// Calls any script function by name.
    ///
    /// # Errors
    /// Fails if there is no such function, the arguments do not match its
    /// parameters, or the script faults.
    pub fn call(
        &mut self,
        vm: &mut Vm,
        function: &str,
        args: &[Value],
        ctx: &mut C,
    ) -> Result<Value, RuntimeError> {
        match self.module.fn_map.get(function).copied() {
            Some(func) => self.call_index(vm, func, args, ctx),
            None => Err(RuntimeError::new(
                format!("no function named `{function}`"),
                self.module.path(),
            )),
        }
    }

    fn call_index(
        &mut self,
        vm: &mut Vm,
        func: u32,
        args: &[Value],
        ctx: &mut C,
    ) -> Result<Value, RuntimeError> {
        let Instance {
            module,
            globals,
            self_entity,
        } = self;
        let args = validate_args(module, func, args)?;
        vm.execute(module, globals, *self_entity, func, &args, ctx)
    }

    /// Current value of an exported variable.
    #[must_use]
    pub fn get_export(&self, name: &str) -> Option<&Value> {
        let pos = self.module.exports.iter().position(|e| e.name == name)?;
        let g = *self.module.export_globals.get(pos)?;
        self.globals.get(g as usize)
    }

    /// Sets an exported variable. `int` values are accepted for `float`
    /// exports.
    ///
    /// # Errors
    /// Fails if there is no such export or the type does not match.
    pub fn set_export(&mut self, name: &str, value: Value) -> Result<(), ExportError> {
        let Some(pos) = self.module.exports.iter().position(|e| e.name == name) else {
            return Err(ExportError::Unknown(name.to_string()));
        };
        let g = self.module.export_globals[pos] as usize;
        self.store_global(g, value)
    }

    /// Iterates over `(name, current value)` of every exported variable.
    pub fn exports(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.module
            .exports
            .iter()
            .zip(&self.module.export_globals)
            .map(|(e, &g)| (e.name.as_str(), &self.globals[g as usize]))
    }

    /// Current value of any global variable (exported or not).
    #[must_use]
    pub fn get_global(&self, name: &str) -> Option<&Value> {
        self.globals.get(self.module.global_index(name)?)
    }

    /// Sets any mutable global variable (e.g. from an editor inspector).
    ///
    /// # Errors
    /// Fails if there is no such global, it is a `let` constant, or the type
    /// does not match.
    pub fn set_global(&mut self, name: &str, value: Value) -> Result<(), ExportError> {
        let Some(g) = self.module.global_index(name) else {
            return Err(ExportError::Unknown(name.to_string()));
        };
        if !self.module.globals[g].mutable {
            return Err(ExportError::Immutable(name.to_string()));
        }
        self.store_global(g, value)
    }

    fn store_global(&mut self, g: usize, value: Value) -> Result<(), ExportError> {
        let info = &self.module.globals[g];
        let found = value.kind_name();
        match value.coerce_to(&info.ty) {
            Some(v) => {
                self.globals[g] = v;
                Ok(())
            }
            None => Err(ExportError::TypeMismatch {
                name: info.name.clone(),
                expected: info.ty.clone(),
                found,
            }),
        }
    }

    /// Creates an instance of `new_module` (a recompiled version of this
    /// instance's script) that carries over this instance's state.
    ///
    /// Rules: a global is preserved if both versions declare a `var` with the
    /// same name and identical type (arrays are deep-copied). Every other
    /// global of the new module is initialized from its initializer exactly
    /// as by [`Instance::init_globals`] (initializers can read preserved
    /// values). `let` constants always take the new value. `self` is kept.
    /// Hooks such as `on_start` are **not** called.
    ///
    /// # Errors
    /// Returns a runtime error if a re-run initializer faults.
    pub fn migrate(
        &self,
        new_module: Rc<Module<C>>,
        vm: &mut Vm,
        ctx: &mut C,
    ) -> Result<(Instance<C>, MigrationReport), RuntimeError> {
        let old = &self.module;
        let mut inst = Instance::new(new_module, self.self_entity);
        let mut report = MigrationReport::default();
        let mut preserved = vec![false; inst.globals.len()];
        for (i, g) in inst.module.globals.iter().enumerate() {
            match old.global_index(&g.name) {
                Some(j) => {
                    let og = &old.globals[j];
                    if g.mutable && og.mutable && og.ty == g.ty {
                        inst.globals[i] = deep_clone(&self.globals[j]);
                        preserved[i] = true;
                        report.preserved.push(g.name.clone());
                    } else {
                        report.reset.push(g.name.clone());
                    }
                }
                None => report.added.push(g.name.clone()),
            }
        }
        for g in &old.globals {
            if inst.module.global_index(&g.name).is_none() {
                report.removed.push(g.name.clone());
            }
        }
        inst.run_initializers(vm, ctx, Some(&preserved))?;
        Ok((inst, report))
    }
}

/// Checks host-provided arguments against the function signature, widening
/// `int` to `float` where needed. Borrows when no conversion is required.
fn validate_args<'a, C>(
    module: &Module<C>,
    func: u32,
    args: &'a [Value],
) -> Result<Cow<'a, [Value]>, RuntimeError> {
    let Some(f) = module.functions.get(func as usize) else {
        return Err(RuntimeError::new(
            "internal error: invalid function",
            module.path(),
        ));
    };
    if f.params.len() != args.len() {
        return Err(RuntimeError::new(
            format!(
                "`{}` expects {} argument(s), but {} were passed",
                f.name,
                f.params.len(),
                args.len()
            ),
            module.path(),
        ));
    }
    if args.iter().zip(&f.params).all(|(a, p)| a.matches_type(p)) {
        return Ok(Cow::Borrowed(args));
    }
    let mut out = Vec::with_capacity(args.len());
    for (i, (a, p)) in args.iter().zip(&f.params).enumerate() {
        match a.clone().coerce_to(p) {
            Some(v) => out.push(v),
            None => {
                return Err(RuntimeError::new(
                    format!(
                        "argument {} of `{}` must be `{p}`, but a `{}` was passed",
                        i + 1,
                        f.name,
                        a.kind_name()
                    ),
                    module.path(),
                ));
            }
        }
    }
    Ok(Cow::Owned(out))
}
