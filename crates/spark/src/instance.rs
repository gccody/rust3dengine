//! Script instances: a module plus per-instance state.
//!
//! Every entity that has a script attached owns one [`Instance`]. All
//! instances of the same script share one [`Module`] (via `Rc`) and differ
//! only in their global variables and `self` entity.

use crate::bytecode::{ExportSlot, GlobalInit, Module};
use crate::coroutine::{CoOutcome, CoState, CoTable, CoroutineInfo, Wait};
use crate::debug::{CallOutcome, Resume, StackFrame, Variable};
use crate::host::HookId;
use crate::types::Type;
use crate::value::{EnumValue, StructValue, Value};
use crate::vm::{CoRun, CoStart, Message, RuntimeError, Vm};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Source of [`Instance`] identities (which instance a paused call belongs
/// to).
static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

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
    /// `var`s whose type changed in a compatible way and whose value was
    /// converted: structs (and arrays/maps of them) whose layout changed
    /// keep the fields that still exist with the same type, enums keep
    /// their variant if it still exists, `int` widens to `float`.
    pub migrated: Vec<String>,
    /// Human-readable details about migrated values: one note per global
    /// (``"`stats`: `Stats.armor` was added; `Stats.old` was removed"``),
    /// describing each change once per type.
    pub notes: Vec<String>,
    /// Coroutines of the old instance that were stopped: their suspended
    /// frames belong to the old code.
    pub stopped_coroutines: usize,
}

/// The outcome of [`Instance::deliver_message`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// The message handler ran.
    Delivered,
    /// The script defines no message handler.
    NoHandler,
    /// The script's handler accepts a different type of message.
    TypeMismatch,
}

/// A running script: shared module + per-instance globals + `self` entity.
pub struct Instance<C> {
    module: Rc<Module<C>>,
    globals: Vec<Value>,
    self_entity: u64,
    /// Unique identity (pairs a paused call with its instance).
    id: u64,
    /// The instance's coroutines (see [`crate::coroutine`]).
    co: CoTable,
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

/// The value an export slot refers to (a global, or a field of a struct
/// global).
fn slot_value<'a>(globals: &'a [Value], slot: &ExportSlot) -> Option<&'a Value> {
    let mut v = globals.get(slot.global as usize)?;
    for &i in &slot.path {
        match v {
            Value::Struct(s) => v = s.fields.get(usize::from(i))?,
            _ => return None,
        }
    }
    Some(v)
}

/// Stores `value` at `path` inside `target` (copy on write for shared
/// structs).
fn store_at(target: &mut Value, path: &[u16], value: Value) -> bool {
    match path.split_first() {
        None => {
            *target = value;
            true
        }
        Some((&i, rest)) => match target {
            Value::Struct(s) => match StructValue::make_mut(s).get_mut(usize::from(i)) {
                Some(field) => store_at(field, rest, value),
                None => false,
            },
            _ => false,
        },
    }
}

/// Converts values of a global to the type it has in a recompiled module
/// (see [`MigrationReport::migrated`]).
///
/// Shared sub-values (the same struct stored in several places) are
/// migrated once and stay shared, so the work is proportional to the number
/// of distinct values, and changes are described once per type rather than
/// once per element.
struct Migrator {
    memo: HashMap<(usize, usize), Option<Value>>,
    changes: BTreeSet<String>,
}

impl Migrator {
    fn new() -> Self {
        Self {
            memo: HashMap::new(),
            changes: BTreeSet::new(),
        }
    }

    /// The changes, as one note for global `name` (if anything changed).
    fn note(self, name: &str) -> Option<String> {
        if self.changes.is_empty() {
            return None;
        }
        let list: Vec<String> = self.changes.into_iter().collect();
        Some(format!("`{name}`: {}", list.join("; ")))
    }

    /// Converts `v` from `old` to `new`, or `None` if the types are
    /// unrelated.
    fn value(&mut self, v: &Value, old: &Type, new: &Type) -> Option<Value> {
        if old == new {
            return Some(v.deep_clone());
        }
        let key = match (v, new) {
            (Value::Struct(sv), Type::Struct(n)) => {
                Some((Rc::as_ptr(sv).addr(), Rc::as_ptr(n).addr()))
            }
            (Value::Enum(ev), Type::Enum(n)) => Some((Rc::as_ptr(ev).addr(), Rc::as_ptr(n).addr())),
            _ => None,
        };
        if let Some(k) = key
            && let Some(done) = self.memo.get(&k)
        {
            return done.clone();
        }
        let out = self.convert(v, old, new);
        if let Some(k) = key {
            self.memo.insert(k, out.clone());
        }
        out
    }

    fn convert(&mut self, v: &Value, old: &Type, new: &Type) -> Option<Value> {
        match (old, new, v) {
            #[allow(clippy::cast_precision_loss)]
            (Type::Int, Type::Float, Value::Int(i)) => Some(Value::Float(*i as f64)),
            (Type::Struct(o), Type::Struct(n), Value::Struct(sv)) if o.name == n.name => {
                let mut fields = Vec::with_capacity(n.fields.len());
                for nf in &n.fields {
                    let migrated = o
                        .field_index(&nf.name)
                        .and_then(|j| self.value(sv.fields.get(j)?, &o.fields[j].ty, &nf.ty));
                    fields.push(match migrated {
                        Some(v) => v,
                        None => {
                            if o.field_index(&nf.name).is_some() {
                                self.changes.insert(format!(
                                    "`{}.{}` was reset (its type changed to `{}`)",
                                    n.name, nf.name, nf.ty
                                ));
                            } else {
                                self.changes
                                    .insert(format!("`{}.{}` was added", n.name, nf.name));
                            }
                            match &nf.ty {
                                Type::Array(_) | Type::Map(..) => nf.ty.default_value(),
                                _ => nf.default.clone(),
                            }
                        }
                    });
                }
                for of in &o.fields {
                    if n.field_index(&of.name).is_none() {
                        self.changes
                            .insert(format!("`{}.{}` was removed", o.name, of.name));
                    }
                }
                Some(Value::Struct(StructValue::new(n, &fields)))
            }
            (Type::Enum(o), Type::Enum(n), Value::Enum(ev)) if o.name == n.name => {
                let ov = o.variants.get(ev.tag as usize)?;
                let tag = n.variant_index(&ov.name);
                let Some(tag) = tag.filter(|&t| n.variants[t].fields.len() == ov.fields.len())
                else {
                    self.changes.insert(format!(
                        "values `{}.{}` were reset (the variant was removed or changed)",
                        o.name, ov.name
                    ));
                    return None;
                };
                let nv = &n.variants[tag];
                let mut payload = Vec::with_capacity(nv.fields.len());
                for (v, (ot, nt)) in ev.payload.iter().zip(ov.fields.iter().zip(&nv.fields)) {
                    payload.push(self.value(v, ot, nt)?);
                }
                Some(Value::Enum(EnumValue::new(
                    n,
                    u32::try_from(tag).ok()?,
                    &payload,
                )))
            }
            (Type::Array(oe), Type::Array(ne), Value::Array(items)) => {
                let items = items.try_borrow().ok()?;
                let out = items
                    .iter()
                    .map(|v| self.value(&v, oe, ne).unwrap_or_else(|| ne.default_value()))
                    .collect();
                Some(Value::array(out))
            }
            (Type::Map(o), Type::Map(n), Value::Map(map)) if o.0 == n.0 => {
                let (ov, nv) = (&o.1, &n.1);
                let map = map.try_borrow().ok()?;
                let out: Vec<(Value, Value)> = map
                    .iter()
                    .map(|(k, v)| {
                        let value = self.value(v, ov, nv).unwrap_or_else(|| nv.default_value());
                        (k.to_value(), value)
                    })
                    .collect();
                Some(Value::map(out))
            }
            _ => None,
        }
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
        let id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            module,
            globals,
            self_entity,
            id,
            co: CoTable::new(id),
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
            id: _,
            co,
        } = self;
        // All initializers of one batch share a single instruction and
        // allocation budget, so many slow initializers cannot multiply it.
        let mut meter = vm.new_meter();
        lend(module, vm, co);
        let mut result = Ok(());
        for (i, init) in module.global_inits.iter().enumerate() {
            if skip.is_some_and(|s| s.get(i).copied().unwrap_or(false)) {
                continue;
            }
            if let GlobalInit::Func(f) = init
                && let Err(e) =
                    vm.execute_metered(module, globals, *self_entity, *f, &[], ctx, &mut meter)
            {
                result = Err(e);
                break;
            }
        }
        lend(module, vm, co);
        result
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

    /// The type of message the script's handler accepts, if it has one.
    #[must_use]
    pub fn message_type(&self) -> Option<&Type> {
        self.module.message_type()
    }

    /// Delivers a message to the script's message handler (see
    /// [`HostRegistry::enable_messages`](crate::HostRegistry::enable_messages)).
    ///
    /// The handler runs only if the message value has the handler's
    /// parameter type (`int` values are widened for `float` handlers);
    /// otherwise nothing runs and [`Delivery::NoHandler`] or
    /// [`Delivery::TypeMismatch`] is returned. The handler call has the
    /// usual instruction and allocation budgets.
    ///
    /// # Errors
    /// Returns the handler's runtime error.
    pub fn deliver_message(
        &mut self,
        vm: &mut Vm,
        message: &Message,
        ctx: &mut C,
    ) -> Result<Delivery, RuntimeError> {
        let (func, args) = match self.message_call(message) {
            Ok(call) => call,
            Err(d) => return Ok(d),
        };
        self.call_index(vm, func, &args, ctx)?;
        Ok(Delivery::Delivered)
    }

    /// Calls function `func`. A function that waits runs as a coroutine:
    /// until its first wait now, the rest in later coroutine passes; the
    /// call returns `unit` then.
    fn call_index(
        &mut self,
        vm: &mut Vm,
        func: u32,
        args: &[Value],
        ctx: &mut C,
    ) -> Result<Value, RuntimeError> {
        let args = validate_args(&self.module, func, args)?;
        if self.suspends(func) {
            let args = args.into_owned();
            self.start_now(vm, ctx, func, args, false)?;
            return Ok(Value::Unit);
        }
        let Instance {
            module,
            globals,
            self_entity,
            id: _,
            co,
        } = self;
        lend(module, vm, co);
        let r = vm.execute(module, globals, *self_entity, func, &args, ctx);
        lend(module, vm, co);
        r
    }

    fn call_index_debuggable(
        &mut self,
        vm: &mut Vm,
        func: u32,
        args: &[Value],
        ctx: &mut C,
    ) -> Result<CallOutcome<Value>, RuntimeError> {
        let args = validate_args(&self.module, func, args)?;
        if self.suspends(func) {
            let args = args.into_owned();
            return Ok(match self.start_now(vm, ctx, func, args, true)? {
                CallOutcome::Done(_) => CallOutcome::Done(Value::Unit),
                CallOutcome::Paused => CallOutcome::Paused,
            });
        }
        let Instance {
            module,
            globals,
            self_entity,
            id,
            co,
        } = self;
        lend(module, vm, co);
        let r = vm.execute_debuggable(module, globals, *self_entity, func, &args, ctx, *id);
        lend(module, vm, co);
        r
    }

    /// Does function `func` wait (so calls to it start a coroutine)?
    fn suspends(&self, func: u32) -> bool {
        self.module
            .functions
            .get(func as usize)
            .is_some_and(|f| f.suspends)
    }

    /// Starts `func` as a coroutine and runs it until its first wait.
    fn start_now(
        &mut self,
        vm: &mut Vm,
        ctx: &mut C,
        func: u32,
        args: Vec<Value>,
        debuggable: bool,
    ) -> Result<CallOutcome<CoOutcome>, RuntimeError> {
        self.co
            .start(func, args)
            .map_err(|e| RuntimeError::new(e, self.module.path()))?;
        let i = self.co.len() - 1;
        self.co.mark_ran(i);
        self.run_co(vm, ctx, i, debuggable)
    }

    /// Runs coroutine `i` (its first part, or from its wait on) and
    /// records how it ended.
    fn run_co(
        &mut self,
        vm: &mut Vm,
        ctx: &mut C,
        i: usize,
        debuggable: bool,
    ) -> Result<CallOutcome<CoOutcome>, RuntimeError> {
        let Instance {
            module,
            globals,
            self_entity,
            id,
            co,
        } = self;
        let Some(c) = co.list.get_mut(i) else {
            return Err(RuntimeError::new(
                "internal error: no such coroutine",
                module.path(),
            ));
        };
        let start = match std::mem::replace(&mut c.state, CoState::Running) {
            CoState::New(args) => CoStart::New { func: c.func, args },
            CoState::Suspended(saved) => CoStart::Resume(saved),
            CoState::Running => {
                return Err(RuntimeError::new(
                    "internal error: the coroutine is already running",
                    module.path(),
                ));
            }
        };
        // Coroutines always need the table (a coroutine may start others).
        std::mem::swap(&mut vm.co, co);
        let r = vm.run_coroutine(
            module,
            globals,
            *self_entity,
            ctx,
            start,
            debuggable.then_some(*id),
        );
        std::mem::swap(&mut vm.co, co);
        finish_run(co, r, vm.frame())
    }

    /// Begins a coroutine pass (see [`crate::coroutine`]): counts `dt`
    /// seconds of game time, `unscaled` seconds of real time and one frame
    /// off what the coroutines wait for. Then run the coroutines that are
    /// due with [`Instance::resume_next_coroutine`]. A host that does not
    /// run a pass for an instance (the engine: while its entity is
    /// inactive) freezes its coroutines.
    ///
    /// Waits that began earlier in the current frame of `vm` (see
    /// [`Vm::begin_frame`]) are not counted down in this pass: the frame's
    /// time had passed before they began.
    pub fn advance_coroutines(&mut self, vm: &Vm, dt: f64, unscaled: f64) {
        self.co.advance(vm.frame(), dt, unscaled);
    }

    /// Resumes the next coroutine due in the current pass, in start order
    /// (`None` when none is left; each runs at most once per pass, those
    /// started during the pass included). The run has the usual
    /// instruction and allocation budgets; a coroutine that faults ends.
    ///
    /// # Errors
    /// The coroutine's runtime error.
    pub fn resume_next_coroutine(
        &mut self,
        vm: &mut Vm,
        ctx: &mut C,
    ) -> Option<Result<CoOutcome, RuntimeError>> {
        let i = self.co.next_due()?;
        Some(self.run_co(vm, ctx, i, false).map(|o| match o {
            CallOutcome::Done(o) => o,
            CallOutcome::Paused => CoOutcome::Finished,
        }))
    }

    /// Like [`Instance::resume_next_coroutine`], but the coroutine may
    /// pause in the debugger attached to `vm` (continue it with
    /// [`Instance::resume`]).
    ///
    /// # Errors
    /// The coroutine's runtime error (unless it pauses on it).
    pub fn resume_next_coroutine_debuggable(
        &mut self,
        vm: &mut Vm,
        ctx: &mut C,
    ) -> Option<Result<CallOutcome<CoOutcome>, RuntimeError>> {
        let i = self.co.next_due()?;
        Some(self.run_co(vm, ctx, i, true))
    }

    /// Wakes this instance's coroutines waiting (`wait_signal`) for the
    /// signal `signal` of script `script` emitted by `entity`; they run in
    /// the next pass (or later in the current one). Returns how many woke.
    pub fn signal_emitted(&mut self, entity: u64, script: &str, signal: &str) -> usize {
        self.co.signal(entity, script, signal)
    }

    /// Does any coroutine of this instance wait for a signal?
    #[must_use]
    pub fn waits_for_signals(&self) -> bool {
        self.co.waits_for_signals()
    }

    /// Does this instance have coroutines (running, waiting or about to
    /// start)?
    #[must_use]
    pub fn has_coroutines(&self) -> bool {
        self.co.len() > 0
    }

    /// Stops every coroutine of this instance (one running now ends at its
    /// next wait); returns how many were stopped.
    pub fn stop_coroutines(&mut self) -> usize {
        self.co.stop_all()
    }

    /// The instance's coroutines in start order, for tools (the debugger
    /// lists them).
    #[must_use]
    pub fn coroutines(&self) -> Vec<CoroutineInfo> {
        self.co
            .list
            .iter()
            .map(|c| {
                let f = self.module.functions.get(c.func as usize);
                let function = f.map_or_else(String::new, |f| f.name.to_string());
                let (at, line) = match &c.state {
                    CoState::Suspended(saved) => {
                        let at = self.module.functions.get(saved.pos.cur as usize);
                        let line = at
                            .and_then(|f| f.spans.get(saved.pos.pc.saturating_sub(1)))
                            .map_or(0, |s| s.line);
                        (at, line)
                    }
                    _ => (f, 0),
                };
                CoroutineInfo {
                    id: c.id,
                    function,
                    at_function: at.map_or_else(String::new, |f| f.name.to_string()),
                    path: at.map_or_else(String::new, |f| f.path.to_string()),
                    line,
                    wait: if c.stopped {
                        Wait::Start
                    } else {
                        c.wait.clone()
                    },
                    running: matches!(c.state, CoState::Running),
                }
            })
            .collect()
    }

    /// Like [`Instance::call_hook_id`], but the call may pause in the
    /// debugger attached to `vm` (see [`crate::debug`]): at a breakpoint,
    /// after a step, on a pause request or (with pause-on-error) at a
    /// runtime error. A paused call returns [`CallOutcome::Paused`]; keep
    /// this instance and continue the call with [`Instance::resume`]. While
    /// it is paused, other calls on `vm` run normally but cannot pause.
    ///
    /// # Errors
    /// Fails if the arguments do not match the hook signature or if the
    /// script faults (and does not pause on the fault).
    pub fn call_hook_debuggable(
        &mut self,
        vm: &mut Vm,
        hook: HookId,
        args: &[Value],
        ctx: &mut C,
    ) -> Result<CallOutcome<Value>, RuntimeError> {
        match self.module.hook_table.get(hook.index()).copied().flatten() {
            Some(func) => self.call_index_debuggable(vm, func, args, ctx),
            None => Ok(CallOutcome::Done(Value::Unit)),
        }
    }

    /// Like [`Instance::call`], but the function may pause in the debugger
    /// (see [`Instance::call_hook_debuggable`]). Hosts use it for calls
    /// they dispatch like hooks (a signal's connected functions).
    ///
    /// # Errors
    /// Fails if there is no such function, the arguments do not match its
    /// parameters, or the script faults (and does not pause on the fault).
    pub fn call_debuggable(
        &mut self,
        vm: &mut Vm,
        function: &str,
        args: &[Value],
        ctx: &mut C,
    ) -> Result<CallOutcome<Value>, RuntimeError> {
        match self.module.fn_map.get(function).copied() {
            Some(func) => self.call_index_debuggable(vm, func, args, ctx),
            None => Err(RuntimeError::new(
                format!("no function named `{function}`"),
                self.module.path(),
            )),
        }
    }

    /// Like [`Instance::deliver_message`], but the handler may pause in the
    /// debugger (see [`Instance::call_hook_debuggable`]). `Delivery` tells
    /// whether the handler runs; a paused handler returns
    /// [`CallOutcome::Paused`] (its delivery counts as
    /// [`Delivery::Delivered`]).
    ///
    /// # Errors
    /// Returns the handler's runtime error.
    pub fn deliver_message_debuggable(
        &mut self,
        vm: &mut Vm,
        message: &Message,
        ctx: &mut C,
    ) -> Result<CallOutcome<Delivery>, RuntimeError> {
        let (func, args) = match self.message_call(message) {
            Ok(call) => call,
            Err(d) => return Ok(CallOutcome::Done(d)),
        };
        Ok(match self.call_index_debuggable(vm, func, &args, ctx)? {
            CallOutcome::Done(_) => CallOutcome::Done(Delivery::Delivered),
            CallOutcome::Paused => CallOutcome::Paused,
        })
    }

    /// The handler function and arguments for a message, or why it is not
    /// delivered.
    fn message_call(&self, message: &Message) -> Result<(u32, Vec<Value>), Delivery> {
        if self.module.message_handlers.is_empty() {
            return Err(Delivery::NoHandler);
        }
        let Some(handler) = self.module.message_handler_for(&message.value) else {
            return Err(Delivery::TypeMismatch);
        };
        let Some(value) = message.value.clone().coerce_to(&handler.ty) else {
            return Err(Delivery::TypeMismatch);
        };
        // Every receiver gets its own copy (a broadcast delivers the same
        // message to many instances).
        let value = value.deep_clone();
        Ok(if handler.with_sender {
            (handler.func, vec![value, Value::Entity(message.sender)])
        } else {
            (handler.func, vec![value])
        })
    }

    /// Continues this instance's paused call (see
    /// [`Instance::call_hook_debuggable`]): to completion or the next
    /// breakpoint ([`Resume::Continue`]), or by one step. A call that
    /// paused on a runtime error fails with that error.
    ///
    /// # Errors
    /// Fails if this instance has no paused call, or with the call's
    /// runtime error.
    pub fn resume(
        &mut self,
        vm: &mut Vm,
        ctx: &mut C,
        how: Resume,
    ) -> Result<CallOutcome<Value>, RuntimeError> {
        self.resume_inner(vm, ctx, how, None)
    }

    /// Continues this instance's paused call that waits for a function it
    /// called through a script handle ([`Vm::is_awaiting_call`]; see
    /// [`crate::PAUSED_IN_CALL`]) with that function's `result`: its value,
    /// or the error message the handle call fails with. `how` is how the
    /// called function's call was resumed when it finished: a step
    /// (Step Into, Over or Out ran past its end) stops at the next line of
    /// this call, [`Resume::Continue`] runs on, [`Resume::Skip`] keeps the
    /// step this call had when it made the handle call.
    ///
    /// # Errors
    /// Fails if this instance has no paused call waiting for a handle
    /// call, with `result`'s error (as a runtime error at the call), or
    /// with the call's runtime error.
    pub fn resume_with_result(
        &mut self,
        vm: &mut Vm,
        ctx: &mut C,
        how: Resume,
        result: Result<Value, String>,
    ) -> Result<CallOutcome<Value>, RuntimeError> {
        self.resume_inner(vm, ctx, how, Some(result))
    }

    fn resume_inner(
        &mut self,
        vm: &mut Vm,
        ctx: &mut C,
        how: Resume,
        result: Option<Result<Value, String>>,
    ) -> Result<CallOutcome<Value>, RuntimeError> {
        let Instance {
            module,
            globals,
            self_entity,
            id,
            co,
        } = self;
        let coroutine = vm.is_paused_on(*id) && vm.paused_coroutine();
        if coroutine {
            std::mem::swap(&mut vm.co, co);
        } else {
            lend(module, vm, co);
        }
        let r = vm.resume_paused_with(module, globals, *self_entity, ctx, *id, how, result);
        if coroutine {
            std::mem::swap(&mut vm.co, co);
        } else {
            lend(module, vm, co);
        }
        if !coroutine {
            return r;
        }
        let run = match r {
            Ok(CallOutcome::Paused) => Ok(CoRun::Paused),
            Ok(CallOutcome::Done(_)) => Ok(match vm.take_yielded() {
                Some((wait, saved)) => CoRun::Waiting(wait, saved),
                None => CoRun::Finished,
            }),
            Err(e) => Err(e),
        };
        finish_run(co, run, vm.frame()).map(|o| match o {
            CallOutcome::Done(_) => CallOutcome::Done(Value::Unit),
            CallOutcome::Paused => CallOutcome::Paused,
        })
    }

    /// Does `vm` hold a paused call of this instance?
    #[must_use]
    pub fn is_paused(&self, vm: &Vm) -> bool {
        vm.is_paused_on(self.id)
    }

    /// The stack of this instance's paused call, innermost frame first
    /// (empty if it has none).
    #[must_use]
    pub fn paused_stack(&self, vm: &Vm) -> Vec<StackFrame> {
        if self.is_paused(vm) {
            vm.paused_stack(&self.module)
        } else {
            Vec::new()
        }
    }

    /// The locals in scope in frame `frame` (0 = innermost) of this
    /// instance's paused call: parameters (and `this` in methods) and the
    /// `let`/`var`/loop/match variables declared so far, in declaration
    /// order. `None` if there is no such paused frame.
    #[must_use]
    pub fn paused_locals(&self, vm: &Vm, frame: usize) -> Option<Vec<Variable>> {
        if !self.is_paused(vm) {
            return None;
        }
        vm.paused_locals(&self.module, frame)
    }

    /// The script's variables: `self` (the entity) followed by every
    /// global variable in declaration order, with its declared type.
    #[must_use]
    pub fn debug_globals(&self) -> Vec<Variable> {
        let mut out = Vec::with_capacity(self.globals.len() + 1);
        out.push(Variable {
            name: "self".to_string(),
            ty: "entity".to_string(),
            value: Value::Entity(self.self_entity),
        });
        for (info, value) in self.module.globals.iter().zip(&self.globals) {
            out.push(Variable {
                name: info.name.clone(),
                ty: info.ty.to_string(),
                value: value.clone(),
            });
        }
        out
    }

    /// Evaluates a watch expression ([`crate::debug::eval_watch`]) in frame
    /// `frame` of this instance's paused call, or against the script's
    /// variables only when `frame` is `None` or nothing is paused. Names
    /// resolve to the innermost local, then a global, then `self`, then a
    /// constant of the script; its enums give variants (`State.Idle`). Host
    /// properties are not read (see [`Instance::eval_watch_with`]).
    ///
    /// # Errors
    /// Returns a message when the expression is invalid or names something
    /// that does not exist.
    pub fn eval_watch(&self, vm: &Vm, frame: Option<usize>, expr: &str) -> Result<Value, String> {
        self.eval_watch_with(vm, frame, expr, &mut |_, _| None)
    }

    /// [`Instance::eval_watch`] that also reads host properties
    /// (`other.name`) through `property`, typically
    /// [`HostRegistry::read_property`](crate::HostRegistry::read_property)
    /// with the host context.
    ///
    /// # Errors
    /// As [`Instance::eval_watch`], plus the errors of property getters.
    pub fn eval_watch_with(
        &self,
        vm: &Vm,
        frame: Option<usize>,
        expr: &str,
        property: &mut crate::watch::PropertyReader<'_>,
    ) -> Result<Value, String> {
        let locals = frame
            .and_then(|f| self.paused_locals(vm, f))
            .unwrap_or_default();
        let lookup = |name: &str| -> Option<Value> {
            if let Some(v) = locals.iter().rev().find(|v| v.name == name) {
                return Some(v.value.clone());
            }
            if let Some(v) = self.get_global(name) {
                return Some(v.clone());
            }
            if name == "self" {
                return Some(Value::Entity(self.self_entity));
            }
            let consts = &self.module.consts;
            consts
                .binary_search_by(|(n, _)| n.as_str().cmp(name))
                .ok()
                .and_then(|i| consts.get(i))
                .map(|(_, v)| v.clone())
        };
        crate::watch::eval_in(expr, &lookup, property, &self.module.enums)
    }

    /// Current value of an exported variable (for fields of exported
    /// structs: `"stats.hp"`).
    #[must_use]
    pub fn get_export(&self, name: &str) -> Option<&Value> {
        let pos = self.module.exports.iter().position(|e| e.name == name)?;
        slot_value(&self.globals, self.module.export_slots.get(pos)?)
    }

    /// Sets an exported variable (for fields of exported structs:
    /// `"stats.hp"`). `int` values are accepted for `float` exports, and a
    /// `str` naming a variant for enum exports (see
    /// [`Value::coerce_export`]).
    ///
    /// # Errors
    /// Fails if there is no such export or the type does not match.
    pub fn set_export(&mut self, name: &str, value: Value) -> Result<(), ExportError> {
        let Some(pos) = self.module.exports.iter().position(|e| e.name == name) else {
            return Err(ExportError::Unknown(name.to_string()));
        };
        let info = &self.module.exports[pos];
        let found = value.kind_name();
        let Some(value) = value.coerce_export(&info.ty) else {
            return Err(ExportError::TypeMismatch {
                name: info.name.clone(),
                expected: info.ty.clone(),
                found,
            });
        };
        let slot = &self.module.export_slots[pos];
        let ok = match self.globals.get_mut(slot.global as usize) {
            Some(g) => store_at(g, &slot.path, value),
            None => false,
        };
        if ok {
            Ok(())
        } else {
            Err(ExportError::Unknown(name.to_string()))
        }
    }

    /// Iterates over `(name, current value)` of every exported variable
    /// (struct exports are listed field by field).
    pub fn exports(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.module
            .exports
            .iter()
            .zip(&self.module.export_slots)
            .filter_map(|(e, slot)| Some((e.name.as_str(), slot_value(&self.globals, slot)?)))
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
    /// same name and identical type (arrays and maps are deep-copied). A
    /// `var` whose type changed compatibly is *migrated* (see
    /// [`MigrationReport::migrated`]): a struct whose layout changed keeps
    /// its fields that still exist with the same type, and new fields take
    /// their defaults. Every other global of the new module is initialized
    /// from its initializer exactly as by [`Instance::init_globals`]
    /// (initializers can read preserved values). `let` constants always take
    /// the new value. `self` is kept. Hooks such as `on_start` are **not**
    /// called.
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
                    let current = &self.globals[j];
                    // A value that does not have its declared type (which
                    // only a host violating its signatures can cause) is
                    // never carried over.
                    let intact = current.shallow_matches(&og.ty);
                    if g.ty.contains_func() || og.ty.contains_func() {
                        // Function values name functions of the old code.
                        report.reset.push(g.name.clone());
                        if g.mutable {
                            report.notes.push(format!(
                                "`{}` was reset: it holds function values, which belong to the code that made them (assign it again, e.g. in `on_start`)",
                                g.name
                            ));
                        }
                    } else if g.mutable && og.mutable && og.ty == g.ty && intact {
                        inst.globals[i] = current.deep_clone();
                        preserved[i] = true;
                        report.preserved.push(g.name.clone());
                    } else if g.mutable && og.mutable && intact {
                        let mut m = Migrator::new();
                        match m.value(current, &og.ty, &g.ty) {
                            Some(v) => {
                                inst.globals[i] = v;
                                preserved[i] = true;
                                report.migrated.push(g.name.clone());
                            }
                            None => report.reset.push(g.name.clone()),
                        }
                        report.notes.extend(m.note(&g.name));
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
        // Suspended frames belong to the old code: they cannot continue in
        // the new one.
        let stopped = self.co.len();
        if stopped > 0 {
            report.stopped_coroutines = stopped;
            report.notes.push(format!(
                "{stopped} running coroutine(s) stopped: code changed under them (start them again, e.g. from `on_start` by re-adding the script, or from the function that started them)"
            ));
        }
        inst.run_initializers(vm, ctx, Some(&preserved))?;
        Ok((inst, report))
    }
}

/// Lends the instance's coroutine table to the VM for a call, or takes it
/// back (a swap; only modules that use coroutines need it).
fn lend<C>(module: &Module<C>, vm: &mut Vm, co: &mut CoTable) {
    if module.uses_coroutines {
        std::mem::swap(&mut vm.co, co);
    }
}

/// Records how the running coroutine's run ended in its table.
fn finish_run(
    co: &mut CoTable,
    run: Result<CoRun, RuntimeError>,
    frame: u64,
) -> Result<CallOutcome<CoOutcome>, RuntimeError> {
    let Some(i) = co.running_index() else {
        // Removed while it ran (the table was cleared): nothing to keep.
        return run.map(|r| match r {
            CoRun::Paused => CallOutcome::Paused,
            _ => CallOutcome::Done(CoOutcome::Finished),
        });
    };
    match run {
        Ok(CoRun::Finished) => {
            co.finish(i);
            Ok(CallOutcome::Done(CoOutcome::Finished))
        }
        Ok(CoRun::Waiting(wait, saved)) => {
            let stopped = co.list.get(i).is_some_and(|c| c.stopped);
            co.suspend(i, wait.clone(), saved, frame);
            Ok(CallOutcome::Done(if stopped {
                CoOutcome::Finished
            } else {
                CoOutcome::Waiting(wait)
            }))
        }
        Ok(CoRun::Paused) => Ok(CallOutcome::Paused),
        Err(e) => {
            co.finish(i);
            Err(e)
        }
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
