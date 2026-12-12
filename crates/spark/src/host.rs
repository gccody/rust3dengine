//! The host binding registry: how the engine exposes functions, entity
//! properties/methods and lifecycle hooks to scripts.
//!
//! All bindings are registered with **static signatures**. The compiler
//! type-checks script calls against them and lowers every call to an index
//! into the compiled module's import table, so there is no name lookup or
//! dynamic type dispatch at runtime.
//!
//! The registry is generic over the host context type `C`, a value the host
//! passes (as `&mut C`) to every script invocation and which is forwarded to
//! every host function.
//!
//! A host signature cannot name a type a script declares (`struct`, `enum`),
//! so functions that take or return *any* script value (a save game storing a
//! struct, a serializer) are registered as **generic functions**
//! ([`HostRegistry::generic_function`]): one parameter has the type variable
//! `T`, the return type may be `T`, and the compiler instantiates the call at
//! the argument's static type. Each instantiation is still a plain import
//! with a concrete signature (the VM and JIT never see `T`); the host
//! function receives the instantiated type so it can build values of it.

use crate::ast::{FnDecl, Item};
use crate::builtins;
use crate::lexer::TokenKind;
use crate::span::Span;
use crate::types::Type;
use crate::value::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

/// A host function callable from scripts.
///
/// Receives the host context and the arguments (for methods and property
/// accessors the receiver comes first). Returning `Err(message)` aborts the
/// script with a [`RuntimeError`](crate::RuntimeError) located at the call.
pub type HostFn<C> = Rc<dyn Fn(&mut C, &[Value]) -> Result<Value, String>>;

/// A generic host function (see [`HostRegistry::generic_function`]):
/// receives the host context, the arguments and the type `T` the call was
/// instantiated at.
pub type GenericHostFn<C> = Rc<dyn Fn(&mut C, &[Value], &Type) -> Result<Value, String>>;

/// Decides at compile time whether a generic host function accepts a type
/// for `T`; `Err` holds the reason, reported at the call.
pub type GenericFilter = fn(&Type) -> Result<(), String>;

/// What a script-handle operation does (see
/// [`HostRegistry::enable_script_handles`]). The compiler creates one
/// import per distinct operation a module uses, so at run time a handle
/// access is an ordinary indexed host call.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ScriptOp {
    /// `h.valid()`: does entity `args[0]` run the script? Returns `bool`.
    Valid,
    /// Reads the public variable: `args = [entity]`, returns its value.
    Get(Rc<str>),
    /// Assigns the public variable: `args = [entity, value]`.
    Set(Rc<str>),
    /// Calls the `pub fn`: `args = [entity, arguments...]`, returns its
    /// result.
    Call(Rc<str>),
    /// `signal.emit(...)` in the script itself: `args = [the emitting
    /// entity, values...]`.
    Emit(Rc<str>),
    /// `source.signal.connect(target.function)`: `args = [source entity,
    /// target entity]`. `target` is the target function's script.
    Connect {
        /// The signal.
        signal: Rc<str>,
        /// Path of the script declaring `function`.
        target: Rc<str>,
        /// The connected function.
        function: Rc<str>,
    },
    /// `source.signal.connect(f)` where `f` is a function value (a lambda
    /// or a function used as a value): `args = [source entity, the
    /// connecting entity, f]`. `target` is the connecting script; calling
    /// its function `function` with `f` followed by the signal's values
    /// calls `f`. Function values belong to the code that made them, so a
    /// host drops these connections when that script is reloaded.
    ConnectValue {
        /// The signal.
        signal: Rc<str>,
        /// Path of the connecting script.
        target: Rc<str>,
        /// The function that calls the value (its function type's
        /// dispatcher).
        function: Rc<str>,
    },
    /// `source.signal.disconnect(target.function)` (as for `Connect`).
    Disconnect {
        /// The signal.
        signal: Rc<str>,
        /// Path of the script declaring `function`.
        target: Rc<str>,
        /// The disconnected function.
        function: Rc<str>,
    },
}

/// One script-handle operation as the host receives it.
#[derive(Clone, Copy, Debug)]
pub struct ScriptCall<'a> {
    /// Path of the script the operation is about: the handle's script, or
    /// for `Emit` the emitting script and for `Connect`/`Disconnect` the
    /// script declaring the signal.
    pub script: &'a str,
    /// The operation.
    pub op: &'a ScriptOp,
    /// For `Call` the function's parameter types, for `Emit`, `Connect`
    /// and `Disconnect` the signal's, for `Set` the variable's type.
    pub params: &'a [Type],
    /// The result type (`unit` except for `Valid`, `Get` and `Call`).
    pub ret: &'a Type,
    /// For `Emit`: the call stack of the emitting code, innermost frame
    /// first, so a host can show where a signal came from (a debugger
    /// stopped in a connected function). Recorded while the VM's debugger
    /// is armed (breakpoints set or a step pending); empty otherwise and
    /// for other operations.
    pub site: &'a [crate::vm::TraceFrame],
    /// For `Call`: set when the calling code runs in a debuggable call of
    /// the interpreter that can wait at this operation (a debugger is
    /// attached and armed, see [`Vm::set_debugger`](crate::Vm::set_debugger)). The
    /// host may then run the function as a debuggable call on its own VM
    /// with [`Debugger::for_nested_call`](crate::Debugger::for_nested_call)
    /// of this debugger, so breakpoints inside it stop and Step Into
    /// enters it. If that call pauses, the host keeps it and returns
    /// `Err(`[`PAUSED_IN_CALL`](crate::PAUSED_IN_CALL)`)`: the calling call
    /// pauses at the operation and is continued with the function's result
    /// by [`Instance::resume_with_result`](crate::Instance::resume_with_result).
    /// `None` everywhere else (native code, calls that cannot pause).
    pub debugger: Option<&'a crate::Debugger>,
}

/// The host side of script handles: receives the host context, the
/// operation and its arguments.
pub type ScriptHostFn<C> = Rc<dyn Fn(&mut C, &ScriptCall<'_>, &[Value]) -> Result<Value, String>>;

/// Identifies a registered host function (or property accessor).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HostFnId(pub(crate) u32);

impl HostFnId {
    /// The dense index of this function within its registry.
    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// Identifies a declared lifecycle hook. Modules compiled against the same
/// registry share hook ids, so the host can resolve hook names once and
/// call [`Instance::call_hook_id`](crate::Instance::call_hook_id) every
/// frame without any string lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HookId(pub(crate) u32);

impl HookId {
    /// The dense index of this hook within its registry.
    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// Errors reported when registering an invalid binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    /// The name is not a valid Spark identifier (or is a keyword).
    InvalidName(String),
    /// The name collides with a builtin function, module, method or field.
    Reserved(String),
    /// A binding with this name already exists.
    Duplicate(String),
    /// A parameter or property type is not allowed (e.g. `unit` parameter).
    InvalidType(String),
    /// No function or method of this name is registered, or it has no such
    /// `str` argument (see [`HostRegistry::name_arg`]).
    Unknown(String),
    /// Source given to [`HostRegistry::script_functions`] does not parse,
    /// or declares something other than plain functions.
    InvalidSource(String),
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegistryError::InvalidName(n) => write!(f, "`{n}` is not a valid identifier"),
            RegistryError::Reserved(n) => write!(f, "`{n}` is reserved by a Spark builtin"),
            RegistryError::Duplicate(n) => write!(f, "`{n}` is already registered"),
            RegistryError::InvalidType(m) => write!(f, "invalid type: {m}"),
            RegistryError::Unknown(m) => write!(f, "{m}"),
            RegistryError::InvalidSource(m) => write!(f, "invalid script functions: {m}"),
        }
    }
}

impl std::error::Error for RegistryError {}

/// A string literal a script passes where a host function expects a name
/// (see [`HostRegistry::name_arg`]): `input.action_pressed("jump")`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedLiteral {
    /// The kind of name the host declared for the argument.
    pub kind: Rc<str>,
    /// The string's value.
    pub text: String,
    /// Where the argument is (the string literal, or the name of a
    /// constant holding it).
    pub span: Span,
    /// The function called (`input.action_pressed`, `entity.play_anim_state`).
    pub function: String,
}

/// A registered host callable.
pub(crate) struct HostEntry<C> {
    /// Qualified display name, e.g. `input.key_down` or `entity.position`.
    pub(crate) name: String,
    /// Parameter types including the receiver for methods/accessors.
    pub(crate) params: Vec<Type>,
    /// Return type.
    pub(crate) ret: Type,
    /// The implementation (a stub that fails for generic functions, which
    /// are instantiated through `generic`).
    pub(crate) func: HostFn<C>,
    /// Set for generic functions.
    pub(crate) generic: Option<GenericEntry<C>>,
}

/// The generic part of a [`HostEntry`]: `params[param]` is `T` (stored as
/// `unit`, which no other parameter can have).
pub(crate) struct GenericEntry<C> {
    /// Index of the `T` parameter (receiver included); `None` when only
    /// the result has type `T`, which the call then names
    /// (`data.load<Item>(path)`).
    pub(crate) param: Option<usize>,
    /// The function returns `T` (`ret` is then `unit`).
    pub(crate) returns_param: bool,
    /// The types `T` may be.
    pub(crate) accepts: GenericFilter,
    /// The implementation.
    pub(crate) func: GenericHostFn<C>,
}

impl<C> HostEntry<C> {
    /// The parameter and return types of a call instantiated at `ty` (`ty`
    /// is ignored for non-generic functions).
    pub(crate) fn instantiate(&self, ty: Option<&Type>) -> (Vec<Type>, Type) {
        match (&self.generic, ty) {
            (Some(g), Some(ty)) => {
                let mut params = self.params.clone();
                if let Some(p) = g.param.and_then(|i| params.get_mut(i)) {
                    *p = ty.clone();
                }
                let ret = if g.returns_param {
                    ty.clone()
                } else {
                    self.ret.clone()
                };
                (params, ret)
            }
            _ => (self.params.clone(), self.ret.clone()),
        }
    }

    /// `(T, str) -> T`-style display of the signature (`T` for the type
    /// variable of a generic function).
    pub(crate) fn signature_text(&self) -> String {
        let generic = self.generic.as_ref();
        let list = self
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                if generic.is_some_and(|g| g.param == Some(i)) {
                    "T".to_string()
                } else {
                    p.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        if generic.is_some_and(|g| g.returns_param) {
            format!("({list}) -> T")
        } else if self.ret == Type::Unit {
            format!("({list})")
        } else {
            format!("({list}) -> {}", self.ret)
        }
    }
}

/// A registered property.
#[derive(Clone, Debug)]
pub(crate) struct PropertyEntry {
    pub(crate) ty: Type,
    pub(crate) getter: u32,
    pub(crate) setter: Option<u32>,
}

/// A declared lifecycle hook signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookDecl {
    /// Hook function name, e.g. `on_update`.
    pub name: String,
    /// Required parameter types.
    pub params: Vec<Type>,
}

/// Hook ids of the standard engine hooks registered by
/// [`HostRegistry::register_standard_hooks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StandardHooks {
    /// `fn on_start()`
    pub on_start: HookId,
    /// `fn on_update(dt: float)`
    pub on_update: HookId,
    /// `fn on_fixed_update(dt: float)`
    pub on_fixed_update: HookId,
    /// `fn on_collision(other: entity)`
    pub on_collision: HookId,
    /// `fn on_collision_end(other: entity)`
    pub on_collision_end: HookId,
    /// `fn on_destroy()`
    pub on_destroy: HookId,
}

/// Registry of host bindings, generic over the host context type `C`.
pub struct HostRegistry<C> {
    pub(crate) entries: Vec<HostEntry<C>>,
    globals: HashMap<String, u32>,
    modules: HashMap<String, HashMap<String, u32>>,
    methods: HashMap<Type, HashMap<String, u32>>,
    properties: HashMap<Type, HashMap<String, PropertyEntry>>,
    hooks: Vec<HookDecl>,
    hook_map: HashMap<String, u32>,
    message_hook: Option<String>,
    script_host: Option<ScriptHostFn<C>>,
    /// Asset types (`prefab`, `sound`, ...): names that mean `str` in
    /// scripts and tell editors which files an `export var` refers to,
    /// with the file extensions they accept.
    asset_types: BTreeMap<String, Vec<String>>,
    /// Value types (`color`): names that mean a built-in type in scripts
    /// and tell editors how to edit an `export var` of it.
    value_types: BTreeMap<String, Type>,
    /// Hooks that must not wait (see [`HostRegistry::forbid_waiting`]).
    no_wait_hooks: HashSet<u32>,
    /// `str` arguments that name something the host knows (an input
    /// action, an asset path), by entry: `(parameter index, kind)` (see
    /// [`HostRegistry::name_arg`]).
    name_args: HashMap<u32, Vec<(usize, Rc<str>)>>,
    /// Functions the host calls by name and checks itself (see
    /// [`HostRegistry::callback_function`]).
    callbacks: BTreeSet<String>,
    /// Module functions written in Spark (see
    /// [`HostRegistry::script_functions`]), by module and name.
    script_fns: HashMap<String, Vec<Rc<FnDecl>>>,
}

impl<C> Default for HostRegistry<C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<C> fmt::Debug for HostRegistry<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.entries.iter().map(|e| e.name.as_str()).collect();
        f.debug_struct("HostRegistry")
            .field("functions", &names)
            .field("hooks", &self.hooks)
            .finish()
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.bytes();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && chars.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && TokenKind::keyword(name).is_none()
}

fn check_name(name: &str) -> Result<(), RegistryError> {
    if is_identifier(name) {
        Ok(())
    } else {
        Err(RegistryError::InvalidName(name.to_string()))
    }
}

fn check_value_type(ty: &Type, what: &str) -> Result<(), RegistryError> {
    match ty {
        Type::Unit => Err(RegistryError::InvalidType(format!(
            "{what} cannot have type `unit`"
        ))),
        Type::Array(e) => check_value_type(e, what),
        Type::Map(kv) => {
            let (k, v) = &**kv;
            if !k.is_map_key() {
                return Err(RegistryError::InvalidType(format!(
                    "map keys must be `int`, `str`, `bool` or `entity`, not `{k}`"
                )));
            }
            check_value_type(v, what)
        }
        Type::Struct(_) | Type::Enum(_) | Type::Script(_) => Err(RegistryError::InvalidType(
            format!("{what} cannot have the script-declared type `{ty}`"),
        )),
        _ => Ok(()),
    }
}

fn check_return_type(ty: &Type) -> Result<(), RegistryError> {
    match ty {
        Type::Unit => Ok(()),
        other => check_value_type(other, "a return value"),
    }
}

impl<C> HostRegistry<C> {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            globals: HashMap::new(),
            modules: HashMap::new(),
            methods: HashMap::new(),
            properties: HashMap::new(),
            hooks: Vec::new(),
            hook_map: HashMap::new(),
            message_hook: None,
            script_host: None,
            asset_types: BTreeMap::new(),
            value_types: BTreeMap::new(),
            no_wait_hooks: HashSet::new(),
            name_args: HashMap::new(),
            callbacks: BTreeSet::new(),
            script_fns: HashMap::new(),
        }
    }

    fn push_entry(
        &mut self,
        name: String,
        params: Vec<Type>,
        ret: Type,
        func: HostFn<C>,
    ) -> HostFnId {
        let id = u32::try_from(self.entries.len()).unwrap_or(u32::MAX);
        self.entries.push(HostEntry {
            name,
            params,
            ret,
            func,
            generic: None,
        });
        HostFnId(id)
    }

    fn check_signature(params: &[Type], ret: &Type) -> Result<(), RegistryError> {
        for p in params {
            check_value_type(p, "a parameter")?;
        }
        check_return_type(ret)
    }

    /// Registers a module function callable as `module.name(args)`.
    ///
    /// # Errors
    /// Fails if a name is invalid, the module is a builtin module (`math`,
    /// `vec2`, `vec3`, `quat`), the function already exists, or a parameter
    /// has type `unit`.
    pub fn function<F>(
        &mut self,
        module: &str,
        name: &str,
        params: &[Type],
        ret: Type,
        f: F,
    ) -> Result<HostFnId, RegistryError>
    where
        F: Fn(&mut C, &[Value]) -> Result<Value, String> + 'static,
    {
        check_name(module)?;
        check_name(name)?;
        if builtins::BUILTIN_MODULES.contains(&module) {
            return Err(RegistryError::Reserved(module.to_string()));
        }
        Self::check_signature(params, &ret)?;
        let qualified = format!("{module}.{name}");
        if self
            .modules
            .get(module)
            .is_some_and(|m| m.contains_key(name))
            || self.script_fns(module).iter().any(|d| d.name.name == name)
        {
            return Err(RegistryError::Duplicate(qualified));
        }
        let id = self.push_entry(qualified, params.to_vec(), ret, Rc::new(f));
        self.modules
            .entry(module.to_string())
            .or_default()
            .insert(name.to_string(), id.0);
        Ok(id)
    }

    /// Registers module functions written in Spark: every `fn` of `source`
    /// becomes callable as `module.name(args)`, next to the module's host
    /// functions.
    ///
    /// This is how a binding takes a callback: a host function cannot call
    /// back into the script that called it, but a Spark function can take
    /// a function value (or a lambda) and call it, and can use the
    /// module's host functions and the coroutine builtins (`start`,
    /// `wait`). The functions are compiled into each script that calls
    /// them (so they run identically in the interpreter, the JIT and
    /// ahead-of-time C, in the calling script's instance and its
    /// coroutines), may be generic (`fn first<T>(items: [T]) -> T`) and may
    /// share a name if their parameter counts differ (`run(a, b)` and
    /// `run(a, b, c)`). The debugger never stops inside them; it steps
    /// through to the callbacks they call.
    ///
    /// ```
    /// use spark::HostRegistry;
    /// let mut r: HostRegistry<()> = HostRegistry::new();
    /// r.script_functions(
    ///     "timer",
    ///     "fn after(seconds: float, f: fn()) { start(fn() { wait(seconds); f() }) }",
    /// )
    /// .unwrap();
    /// ```
    ///
    /// # Errors
    /// Fails if `module` is not a valid identifier or is a builtin module,
    /// if `source` does not parse or declares anything but non-`pub`
    /// functions (no types, variables, imports, tests), or if a function
    /// has the name of a host function of the module or the same name and
    /// parameter count as another script function of it.
    pub fn script_functions(&mut self, module: &str, source: &str) -> Result<(), RegistryError> {
        check_name(module)?;
        if builtins::BUILTIN_MODULES.contains(&module) {
            return Err(RegistryError::Reserved(module.to_string()));
        }
        let (program, diags) = crate::parser::parse(source);
        if let Some(e) = diags.iter().find(|d| d.is_error()) {
            return Err(RegistryError::InvalidSource(format!(
                "{}:{}: {}",
                e.span.line, e.span.col, e.message
            )));
        }
        if !program.imports.is_empty()
            || !program.types.is_empty()
            || !program.signals.is_empty()
            || !program.interfaces.is_empty()
            || !program.implements.is_empty()
        {
            return Err(RegistryError::InvalidSource(format!(
                "module `{module}`: only functions may be declared"
            )));
        }
        let mut decls = Vec::new();
        for item in program.items {
            let f = match item {
                Item::Fn(f) if !f.public && !f.test => f,
                Item::Fn(f) => {
                    return Err(RegistryError::InvalidSource(format!(
                        "`{module}.{}`: script functions cannot be `pub fn`s or tests",
                        f.name.name
                    )));
                }
                Item::Global(g) => {
                    return Err(RegistryError::InvalidSource(format!(
                        "module `{module}`: only functions may be declared, found variable `{}`",
                        g.name.name
                    )));
                }
            };
            let qualified = format!("{module}.{}", f.name.name);
            if self.lookup_module_fn(module, &f.name.name).is_some() {
                return Err(RegistryError::Duplicate(qualified));
            }
            let existing = self.script_fns.get(module).into_iter().flatten();
            if existing.chain(&decls).any(|d: &Rc<FnDecl>| {
                d.name.name == f.name.name && d.params.len() == f.params.len()
            }) {
                return Err(RegistryError::Duplicate(qualified));
            }
            decls.push(Rc::new(f));
        }
        self.modules.entry(module.to_string()).or_default();
        self.script_fns
            .entry(module.to_string())
            .or_default()
            .extend(decls);
        Ok(())
    }

    /// The Spark functions of `module` (see
    /// [`script_functions`](Self::script_functions)).
    pub(crate) fn script_fns(&self, module: &str) -> &[Rc<FnDecl>] {
        self.script_fns.get(module).map_or(&[], Vec::as_slice)
    }

    /// Registers a generic module function callable as `module.name(args)`
    /// with an argument of any script type for its type variable `T`.
    ///
    /// At most one entry of `params` is `None`: that parameter has type `T`.
    /// `ret` is the return type, or `None` for `T`. At each call the
    /// compiler sets `T` to the type the call names (`save.get_value<Stats>(
    /// ...)`) or else to the static type of that argument (the argument is
    /// checked without an expected type, so an empty `[]` or `{}` needs a
    /// typed variable). A function whose parameters do not mention `T`
    /// must return it, and every call names it (`data.load<Item>(path)`).
    /// The compiler asks `accepts` whether the function takes `T` (its
    /// `Err` is reported at the call), and compiles the call as an import
    /// with the concrete signature, so `f` receives arguments and must
    /// return a value of exactly the instantiated types. `f` gets `T` as its
    /// third argument to inspect struct fields and enum variants or to build
    /// values (see [`Value::new_struct`] and [`Value::new_enum`]).
    ///
    /// ```
    /// use spark::{HostRegistry, Type, Value};
    /// let mut r: HostRegistry<()> = HostRegistry::new();
    /// // `debug.same(v: T) -> T` accepts anything but entities.
    /// r.generic_function(
    ///     "debug",
    ///     "same",
    ///     &[None],
    ///     None,
    ///     |t| if *t == Type::Entity { Err("no entities".into()) } else { Ok(()) },
    ///     |_ctx: &mut (), args: &[Value], _ty: &Type| Ok(args[0].clone()),
    /// )
    /// .unwrap();
    /// ```
    ///
    /// # Errors
    /// Fails like [`function`](Self::function), and if `params` has more
    /// than one `None`, or none while `ret` is not `None` (nothing would
    /// have type `T`).
    pub fn generic_function<F>(
        &mut self,
        module: &str,
        name: &str,
        params: &[Option<Type>],
        ret: Option<Type>,
        accepts: GenericFilter,
        f: F,
    ) -> Result<HostFnId, RegistryError>
    where
        F: Fn(&mut C, &[Value], &Type) -> Result<Value, String> + 'static,
    {
        let generic: Vec<usize> = params
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.is_none().then_some(i))
            .collect();
        let param = match generic[..] {
            [] if ret.is_none() => None,
            [param] => Some(param),
            _ => {
                return Err(RegistryError::InvalidType(format!(
                    "a generic function has one parameter of type `T` (or none and returns `T`), `{module}.{name}` has {}",
                    generic.len()
                )));
            }
        };
        let concrete: Vec<Type> = params.iter().flatten().cloned().collect();
        let returns_param = ret.is_none();
        let ret = ret.unwrap_or(Type::Unit);
        let qualified = format!("{module}.{name}");
        let stub_name = qualified.clone();
        let id = self.function(
            module,
            name,
            &concrete,
            ret,
            move |_: &mut C, _: &[Value]| {
                Err(format!(
                    "generic function `{stub_name}` called without a type"
                ))
            },
        )?;
        let entry = &mut self.entries[id.index()];
        // `unit` marks `T`: no other parameter may have it.
        entry.params = params
            .iter()
            .map(|p| p.clone().unwrap_or(Type::Unit))
            .collect();
        entry.generic = Some(GenericEntry {
            param,
            returns_param,
            accepts,
            func: Rc::new(f),
        });
        Ok(id)
    }

    /// Registers a global function callable as `name(args)`.
    ///
    /// # Errors
    /// Fails if the name is invalid, collides with a builtin function
    /// (`print`, `vec3`, `int`, ...), already exists, or a parameter has type
    /// `unit`.
    pub fn global_function<F>(
        &mut self,
        name: &str,
        params: &[Type],
        ret: Type,
        f: F,
    ) -> Result<HostFnId, RegistryError>
    where
        F: Fn(&mut C, &[Value]) -> Result<Value, String> + 'static,
    {
        check_name(name)?;
        if builtins::BUILTIN_FUNCTIONS.contains(&name) {
            return Err(RegistryError::Reserved(name.to_string()));
        }
        Self::check_signature(params, &ret)?;
        if self.globals.contains_key(name) {
            return Err(RegistryError::Duplicate(name.to_string()));
        }
        let id = self.push_entry(name.to_string(), params.to_vec(), ret, Rc::new(f));
        self.globals.insert(name.to_string(), id.0);
        Ok(id)
    }

    fn check_member(&self, receiver: &Type, name: &str) -> Result<(), RegistryError> {
        check_name(name)?;
        check_value_type(receiver, "a receiver")?;
        let qualified = format!("{receiver}.{name}");
        let overrides_valid = *receiver == Type::Entity && name == "valid";
        if (builtins::has_method(receiver, name) && !overrides_valid)
            || builtins::component_index(receiver, name).is_some()
        {
            return Err(RegistryError::Reserved(qualified));
        }
        let taken = self
            .methods
            .get(receiver)
            .is_some_and(|m| m.contains_key(name))
            || self
                .properties
                .get(receiver)
                .is_some_and(|m| m.contains_key(name));
        if taken {
            return Err(RegistryError::Duplicate(qualified));
        }
        Ok(())
    }

    /// Registers a method callable as `receiver.name(args)`. The receiver is
    /// passed to `f` as `args[0]`; `params` lists only the explicit
    /// arguments.
    ///
    /// Registering `valid` on `entity` replaces the builtin `valid()` (which
    /// only compares against [`INVALID_ENTITY`](crate::INVALID_ENTITY)) — use
    /// this to make `e.valid()` check liveness.
    ///
    /// # Errors
    /// Fails if the name is invalid, collides with a builtin method/field of
    /// the receiver type or with an existing method/property, or a type is
    /// invalid.
    pub fn method<F>(
        &mut self,
        receiver: Type,
        name: &str,
        params: &[Type],
        ret: Type,
        f: F,
    ) -> Result<HostFnId, RegistryError>
    where
        F: Fn(&mut C, &[Value]) -> Result<Value, String> + 'static,
    {
        self.check_member(&receiver, name)?;
        Self::check_signature(params, &ret)?;
        let mut all = Vec::with_capacity(params.len() + 1);
        all.push(receiver.clone());
        all.extend_from_slice(params);
        let id = self.push_entry(format!("{receiver}.{name}"), all, ret, Rc::new(f));
        self.methods
            .entry(receiver)
            .or_default()
            .insert(name.to_string(), id.0);
        Ok(id)
    }

    /// Registers a read-write property `receiver.name` of type `ty`.
    ///
    /// `getter` receives `[receiver]` and must return a value of type `ty`;
    /// `setter` receives `[receiver, value]` and should return `Value::Unit`.
    /// Compound assignments (`e.position += v`) and component writes
    /// (`e.position.y = 1.0`) are compiled to get → modify → set.
    ///
    /// # Errors
    /// See [`HostRegistry::method`].
    pub fn property<G, S>(
        &mut self,
        receiver: Type,
        name: &str,
        ty: Type,
        getter: G,
        setter: S,
    ) -> Result<(HostFnId, HostFnId), RegistryError>
    where
        G: Fn(&mut C, &[Value]) -> Result<Value, String> + 'static,
        S: Fn(&mut C, &[Value]) -> Result<Value, String> + 'static,
    {
        let (get, set) =
            self.add_property(receiver, name, ty, Rc::new(getter), Some(Rc::new(setter)))?;
        Ok((get, set.unwrap_or(get)))
    }

    /// Registers a read-only property `receiver.name` of type `ty`.
    /// Assigning to it is a compile error.
    ///
    /// # Errors
    /// See [`HostRegistry::method`].
    pub fn readonly_property<G>(
        &mut self,
        receiver: Type,
        name: &str,
        ty: Type,
        getter: G,
    ) -> Result<HostFnId, RegistryError>
    where
        G: Fn(&mut C, &[Value]) -> Result<Value, String> + 'static,
    {
        self.add_property(receiver, name, ty, Rc::new(getter), None)
            .map(|(get, _)| get)
    }

    fn add_property(
        &mut self,
        receiver: Type,
        name: &str,
        ty: Type,
        getter: HostFn<C>,
        setter: Option<HostFn<C>>,
    ) -> Result<(HostFnId, Option<HostFnId>), RegistryError> {
        self.check_member(&receiver, name)?;
        check_value_type(&ty, "a property")?;
        let qualified = format!("{receiver}.{name}");
        let get = self.push_entry(
            qualified.clone(),
            vec![receiver.clone()],
            ty.clone(),
            getter,
        );
        let set = setter
            .map(|s| self.push_entry(qualified, vec![receiver.clone(), ty.clone()], Type::Unit, s));
        self.properties.entry(receiver).or_default().insert(
            name.to_string(),
            PropertyEntry {
                ty,
                getter: get.0,
                setter: set.map(|s| s.0),
            },
        );
        Ok((get, set))
    }

    /// Declares a lifecycle hook. Scripts may define a function with this
    /// name; if they do, its parameters must match `params` exactly and it
    /// must return `unit`, otherwise compilation fails.
    ///
    /// # Errors
    /// Fails if the name is invalid, already declared, or a parameter type is
    /// invalid.
    pub fn hook(&mut self, name: &str, params: &[Type]) -> Result<HookId, RegistryError> {
        check_name(name)?;
        for p in params {
            check_value_type(p, "a hook parameter")?;
        }
        if self.hook_map.contains_key(name) || self.message_hook.as_deref() == Some(name) {
            return Err(RegistryError::Duplicate(name.to_string()));
        }
        let id = u32::try_from(self.hooks.len()).unwrap_or(u32::MAX);
        self.hooks.push(HookDecl {
            name: name.to_string(),
            params: params.to_vec(),
        });
        self.hook_map.insert(name.to_string(), id);
        Ok(HookId(id))
    }

    /// Declares the standard engine hooks: `on_start()`,
    /// `on_update(dt: float)`, `on_fixed_update(dt: float)`,
    /// `on_collision(other: entity)`, `on_collision_end(other: entity)` and
    /// `on_destroy()`.
    ///
    /// # Errors
    /// Fails if any of them was already declared.
    pub fn register_standard_hooks(&mut self) -> Result<StandardHooks, RegistryError> {
        let hooks = StandardHooks {
            on_start: self.hook("on_start", &[])?,
            on_update: self.hook("on_update", &[Type::Float])?,
            on_fixed_update: self.hook("on_fixed_update", &[Type::Float])?,
            on_collision: self.hook("on_collision", &[Type::Entity])?,
            on_collision_end: self.hook("on_collision_end", &[Type::Entity])?,
            on_destroy: self.hook("on_destroy", &[])?,
        };
        // Per-frame hooks, and the last call an instance gets.
        self.forbid_waiting(hooks.on_update);
        self.forbid_waiting(hooks.on_fixed_update);
        self.forbid_waiting(hooks.on_destroy);
        Ok(hooks)
    }

    /// Declares that `hook` must not wait: a script whose implementation
    /// of it waits (`wait(...)`, or calls a function that does) does not
    /// compile. Use it for hooks called every frame (a wait there would
    /// start a new coroutine each frame) and for hooks after which the
    /// instance is gone. Other hooks that wait run as coroutines (see
    /// [`Instance`](crate::Instance)).
    pub fn forbid_waiting(&mut self, hook: HookId) {
        self.no_wait_hooks.insert(hook.0);
    }

    /// May the hook named `name` wait (see [`HostRegistry::forbid_waiting`])?
    /// `true` for names that are not hooks.
    #[must_use]
    pub fn hook_may_wait(&self, name: &str) -> bool {
        self.hook_map
            .get(name)
            .is_none_or(|id| !self.no_wait_hooks.contains(id))
    }

    /// Enables typed messages between script instances.
    ///
    /// Scripts can then call `target.send(value)` and `broadcast(value)`,
    /// which queue `(sender, target, value)` on the [`Vm`](crate::Vm) (drain
    /// them with [`Vm::take_messages`](crate::Vm::take_messages)), and may
    /// define a handler `fn <hook>(msg: T)` or
    /// `fn <hook>(msg: T, from: entity)` for any one value type `T` (usually
    /// an enum shared through an imported module). Deliver messages with
    /// [`Instance::deliver_message`](crate::Instance::deliver_message), which
    /// checks the value against `T`.
    ///
    /// # Errors
    /// Fails if the name is invalid, messages are already enabled, or the
    /// name is a declared hook.
    pub fn enable_messages(&mut self, hook: &str) -> Result<(), RegistryError> {
        check_name(hook)?;
        if self.message_hook.is_some() || self.hook_map.contains_key(hook) {
            return Err(RegistryError::Duplicate(hook.to_string()));
        }
        self.message_hook = Some(hook.to_string());
        Ok(())
    }

    /// Turns on script handles: scripts may then `import` other scripts
    /// (files with variables, signals or `pub fn`s) to get their handle
    /// type, reach the instance attached to an entity with
    /// `e.script(name)`, read and write its public variables, call its
    /// `pub fn`s, and declare, emit and connect signals. Every such
    /// operation is a host call to `f` with a [`ScriptCall`] describing it;
    /// the host finds the instance and runs it (see `abi.md` §3.7).
    /// Without it these are compile errors.
    pub fn enable_script_handles<F>(&mut self, f: F)
    where
        F: Fn(&mut C, &ScriptCall<'_>, &[Value]) -> Result<Value, String> + 'static,
    {
        self.script_host = Some(Rc::new(f));
    }

    /// Declares an asset type: `name` becomes a type that scripts can write
    /// wherever a type goes (`export var enemy: prefab = "prefabs/grunt.prefab.ron"`).
    /// Its values are `str` (project-relative paths) and mix freely with
    /// `str`; the difference is for tools: an exported variable of an
    /// asset type reports the type in [`ExportInfo::asset`](crate::ExportInfo::asset),
    /// so an editor offers a file picker limited to `extensions` instead of
    /// a text box, and the checker warns when a constant default names a
    /// file of another kind. Extensions are matched case-insensitively at
    /// the end of the path (`".prefab.ron"`); an empty list accepts any
    /// file. A script type, struct or enum of the same name wins over it.
    ///
    /// # Errors
    /// Fails if the name is invalid, a built-in type name, or already an
    /// asset type.
    pub fn asset_type(&mut self, name: &str, extensions: &[&str]) -> Result<(), RegistryError> {
        check_name(name)?;
        if Type::from_name(name).is_some() {
            return Err(RegistryError::Reserved(name.to_string()));
        }
        if self.asset_types.contains_key(name) {
            return Err(RegistryError::Duplicate(name.to_string()));
        }
        self.asset_types.insert(
            name.to_string(),
            extensions.iter().map(|e| e.to_ascii_lowercase()).collect(),
        );
        Ok(())
    }

    /// Declares a value type: a name scripts write wherever a type goes that
    /// means the built-in type `base` (Ember: `color`, a `vec3` of red,
    /// green and blue). Like an asset type it changes nothing for the
    /// program; an exported variable declared with it reports the name in
    /// [`ExportInfo::asset`](crate::ExportInfo::asset), so an editor offers
    /// the right widget (a colour picker instead of three numbers). A
    /// script type, struct or enum of the same name wins over it.
    ///
    /// # Errors
    /// Fails if the name is invalid, a built-in type name, already an asset
    /// or value type, or `base` is not an exportable built-in value type
    /// (`bool`, `int`, `float`, `str`, `vec2`, `vec3`, `quat`).
    pub fn value_type(&mut self, name: &str, base: Type) -> Result<(), RegistryError> {
        check_name(name)?;
        if Type::from_name(name).is_some() {
            return Err(RegistryError::Reserved(name.to_string()));
        }
        if self.asset_types.contains_key(name) || self.value_types.contains_key(name) {
            return Err(RegistryError::Duplicate(name.to_string()));
        }
        if !matches!(
            base,
            Type::Bool | Type::Int | Type::Float | Type::Str | Type::Vec2 | Type::Vec3 | Type::Quat
        ) {
            return Err(RegistryError::Unknown(format!(
                "value type `{name}` must stand for a built-in value type, not `{base}`"
            )));
        }
        self.value_types.insert(name.to_string(), base);
        Ok(())
    }

    /// The built-in type value type `name` stands for, or `None` if it is
    /// not one (see [`HostRegistry::value_type`]).
    #[must_use]
    pub fn value_type_base(&self, name: &str) -> Option<&Type> {
        self.value_types.get(name)
    }

    /// Every value type and the type it stands for, sorted by name.
    pub fn value_types(&self) -> impl Iterator<Item = (&str, &Type)> {
        self.value_types.iter().map(|(n, t)| (n.as_str(), t))
    }

    /// Declares that argument `arg` (0-based, as scripts write the call;
    /// a method's receiver is not counted) of the registered function or
    /// method `qualified` (`input.action_pressed`, `entity.play_anim_state`)
    /// names something of `kind`, a host-defined category such as an input
    /// action or an asset type. A call passing a string literal there is
    /// listed by [`Module::named_literals`](crate::Module::named_literals),
    /// so a host that knows the project can check the name before the game
    /// runs (an editor warning "no input action `quiksave`").
    ///
    /// # Errors
    /// [`RegistryError::Unknown`] if nothing of that name is registered or
    /// the argument is not a `str`; [`RegistryError::InvalidName`] for an
    /// invalid `kind`.
    pub fn name_arg(
        &mut self,
        qualified: &str,
        arg: usize,
        kind: &str,
    ) -> Result<(), RegistryError> {
        check_name(kind)?;
        let (owner, name) = qualified
            .rsplit_once('.')
            .ok_or_else(|| RegistryError::Unknown(format!("`{qualified}` is not `module.name`")))?;
        let module = self.modules.get(owner).and_then(|m| m.get(name)).copied();
        let method = || {
            self.methods
                .iter()
                .find(|(t, _)| t.to_string() == owner)
                .and_then(|(_, m)| m.get(name))
                .copied()
        };
        let (id, param) = match (module, method()) {
            (Some(id), _) => (id, arg),
            (None, Some(id)) => (id, arg + 1),
            (None, None) => {
                return Err(RegistryError::Unknown(format!(
                    "no host function `{qualified}` is registered"
                )));
            }
        };
        if self.entries[id as usize].params.get(param) != Some(&Type::Str) {
            return Err(RegistryError::Unknown(format!(
                "argument {arg} of `{qualified}` is not a `str`"
            )));
        }
        let list = self.name_args.entry(id).or_default();
        list.retain(|(p, _)| *p != param);
        list.push((param, Rc::from(kind)));
        Ok(())
    }

    /// The named arguments of entry `id`: `(parameter index, kind)`.
    pub(crate) fn name_args(&self, id: u32) -> &[(usize, Rc<str>)] {
        self.name_args.get(&id).map_or(&[], Vec::as_slice)
    }

    /// The file extensions of asset type `name`, or `None` if it is not
    /// one (see [`HostRegistry::asset_type`]).
    #[must_use]
    pub fn asset_type_extensions(&self, name: &str) -> Option<&[String]> {
        self.asset_types.get(name).map(Vec::as_slice)
    }

    /// Every asset type and its extensions, sorted by name.
    pub fn asset_types(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.asset_types
            .iter()
            .map(|(n, e)| (n.as_str(), e.as_slice()))
    }

    /// The script-handle host, if script handles are enabled.
    #[must_use]
    pub(crate) fn script_host(&self) -> Option<&ScriptHostFn<C>> {
        self.script_host.as_ref()
    }

    /// Declares a script function the host looks up by name and calls
    /// itself, checking its parameters when it does (a network message
    /// handler such as `on_net_message(from: int, msg: T)`, whose message
    /// type varies by script). It is not a hook: nothing is type-checked
    /// up front, but the checker knows the name, so it never warns that
    /// the function is a misspelt hook and suggests it for near misses.
    ///
    /// # Errors
    /// Fails if the name is invalid or already a hook or callback.
    pub fn callback_function(&mut self, name: &str) -> Result<(), RegistryError> {
        check_name(name)?;
        if self.hook_map.contains_key(name)
            || self.message_hook.as_deref() == Some(name)
            || !self.callbacks.insert(name.to_string())
        {
            return Err(RegistryError::Duplicate(name.to_string()));
        }
        Ok(())
    }

    /// The names declared with [`HostRegistry::callback_function`], sorted.
    pub fn callback_functions(&self) -> impl Iterator<Item = &str> {
        self.callbacks.iter().map(String::as_str)
    }

    /// The message handler name, if messages are enabled.
    #[must_use]
    pub fn message_hook(&self) -> Option<&str> {
        self.message_hook.as_deref()
    }

    /// Looks up a declared hook by name.
    #[must_use]
    pub fn hook_id(&self, name: &str) -> Option<HookId> {
        self.hook_map.get(name).map(|&i| HookId(i))
    }

    /// All declared hooks, indexed by [`HookId::index`].
    #[must_use]
    pub fn hooks(&self) -> &[HookDecl] {
        &self.hooks
    }

    /// Returns `true` if a host module with this name exists.
    #[must_use]
    pub fn has_module(&self, module: &str) -> bool {
        self.modules.contains_key(module)
    }

    /// Number of registered callables (functions, methods and accessors).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if nothing callable has been registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn module_names(&self) -> impl Iterator<Item = &str> {
        self.modules.keys().map(String::as_str)
    }

    pub(crate) fn lookup_global(&self, name: &str) -> Option<u32> {
        self.globals.get(name).copied()
    }

    /// Names of the global functions (for suggestions).
    pub(crate) fn global_names(&self) -> impl Iterator<Item = &str> {
        self.globals.keys().map(String::as_str)
    }

    /// Names of the functions of a host module (for suggestions).
    pub(crate) fn module_function_names(&self, module: &str) -> Vec<&str> {
        self.modules
            .get(module)
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// Names of the methods and properties of a receiver type (for
    /// suggestions).
    pub(crate) fn member_names(&self, receiver: &Type) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .methods
            .get(receiver)
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();
        if let Some(p) = self.properties.get(receiver) {
            names.extend(p.keys().map(String::as_str));
        }
        names
    }

    /// Names of the declared hooks (for suggestions).
    pub(crate) fn hook_names(&self) -> impl Iterator<Item = &str> {
        self.hooks.iter().map(|h| h.name.as_str())
    }

    /// Reads the host property `name` of `receiver` by calling its getter
    /// with `ctx` (for debugger watches: `other.name`). `None` when the
    /// receiver's type has no such property. Getters are expected to only
    /// read; a host whose getters have side effects should not offer this
    /// to watches.
    pub fn read_property(
        &self,
        ctx: &mut C,
        receiver: &Value,
        name: &str,
    ) -> Option<Result<Value, String>> {
        let ty = match receiver {
            Value::Bool(_) => Type::Bool,
            Value::Int(_) => Type::Int,
            Value::Float(_) => Type::Float,
            Value::Str(_) => Type::Str,
            Value::Vec2(_) => Type::Vec2,
            Value::Vec3(_) => Type::Vec3,
            Value::Quat(_) => Type::Quat,
            Value::Entity(_) => Type::Entity,
            _ => return None,
        };
        let prop = self.lookup_property(&ty, name)?;
        let entry = self.entry(prop.getter)?;
        Some((entry.func)(ctx, std::slice::from_ref(receiver)))
    }

    pub(crate) fn lookup_module_fn(&self, module: &str, name: &str) -> Option<u32> {
        self.modules.get(module)?.get(name).copied()
    }

    pub(crate) fn lookup_method(&self, receiver: &Type, name: &str) -> Option<u32> {
        self.methods.get(receiver)?.get(name).copied()
    }

    pub(crate) fn lookup_property(&self, receiver: &Type, name: &str) -> Option<&PropertyEntry> {
        self.properties.get(receiver)?.get(name)
    }

    pub(crate) fn entry(&self, id: u32) -> Option<&HostEntry<C>> {
        self.entries.get(id as usize)
    }

    pub(crate) fn hook_decl(&self, name: &str) -> Option<(u32, &HookDecl)> {
        let id = *self.hook_map.get(name)?;
        self.hooks.get(id as usize).map(|h| (id, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop(_: &mut (), _: &[Value]) -> Result<Value, String> {
        Ok(Value::Unit)
    }

    #[test]
    fn registration_and_lookup() {
        let mut r: HostRegistry<()> = HostRegistry::new();
        assert!(r.is_empty());
        let f = r
            .function("input", "key_down", &[Type::Str], Type::Bool, noop)
            .unwrap();
        assert_eq!(f.index(), 0);
        assert_eq!(r.lookup_module_fn("input", "key_down"), Some(0));
        assert!(r.has_module("input"));
        let g = r.global_function("spawn", &[], Type::Entity, noop).unwrap();
        assert_eq!(r.lookup_global("spawn"), Some(g.0));
        let (get, set) = r
            .property(Type::Entity, "position", Type::Vec3, noop, noop)
            .unwrap();
        let p = r.lookup_property(&Type::Entity, "position").unwrap();
        assert_eq!((p.getter, p.setter), (get.0, Some(set.0)));
        let m = r
            .method(Type::Entity, "apply_force", &[Type::Vec3], Type::Unit, noop)
            .unwrap();
        assert_eq!(r.entry(m.0).unwrap().params, vec![Type::Entity, Type::Vec3]);
        assert_eq!(r.len(), 5);
        let h = r.hook("on_update", &[Type::Float]).unwrap();
        assert_eq!(r.hook_id("on_update"), Some(h));
        assert_eq!(r.hooks()[0].params, vec![Type::Float]);
        assert!(format!("{r:?}").contains("input.key_down"));
    }

    #[test]
    fn rejects_invalid_registrations() {
        let mut r: HostRegistry<()> = HostRegistry::new();
        assert_eq!(
            r.function("math", "foo", &[], Type::Unit, noop),
            Err(RegistryError::Reserved("math".into()))
        );
        assert_eq!(
            r.function("in put", "x", &[], Type::Unit, noop),
            Err(RegistryError::InvalidName("in put".into()))
        );
        assert_eq!(
            r.global_function("if", &[], Type::Unit, noop),
            Err(RegistryError::InvalidName("if".into()))
        );
        assert_eq!(
            r.global_function("print", &[], Type::Unit, noop),
            Err(RegistryError::Reserved("print".into()))
        );
        assert!(matches!(
            r.global_function("f", &[Type::Unit], Type::Unit, noop),
            Err(RegistryError::InvalidType(_))
        ));
        assert!(matches!(
            r.method(Type::Vec3, "length", &[], Type::Float, noop),
            Err(RegistryError::Reserved(_))
        ));
        assert!(matches!(
            r.readonly_property(Type::Vec3, "x", Type::Float, noop),
            Err(RegistryError::Reserved(_))
        ));
        r.global_function("f", &[], Type::Unit, noop).unwrap();
        assert_eq!(
            r.global_function("f", &[], Type::Unit, noop),
            Err(RegistryError::Duplicate("f".into()))
        );
        r.readonly_property(Type::Entity, "name", Type::Str, noop)
            .unwrap();
        assert!(matches!(
            r.method(Type::Entity, "name", &[], Type::Str, noop),
            Err(RegistryError::Duplicate(_))
        ));
        // `valid` on entity may be overridden by the host.
        assert!(
            r.method(Type::Entity, "valid", &[], Type::Bool, noop)
                .is_ok()
        );
        r.register_standard_hooks().unwrap();
        assert!(matches!(
            r.hook("on_start", &[]),
            Err(RegistryError::Duplicate(_))
        ));
        assert!(
            RegistryError::Reserved("x".into())
                .to_string()
                .contains("reserved")
        );
    }

    #[test]
    fn generic_signatures_display_and_instantiate() {
        let mut r: HostRegistry<()> = HostRegistry::new();
        let f = |_: &mut (), _: &[Value], _: &Type| Ok(Value::Unit);
        let get = r
            .generic_function("save", "get", &[Some(Type::Str), None], None, |_| Ok(()), f)
            .unwrap();
        let put = r
            .generic_function(
                "save",
                "put",
                &[None, Some(Type::Int)],
                Some(Type::Bool),
                |_| Ok(()),
                f,
            )
            .unwrap();
        let plain = r.function("save", "n", &[], Type::Int, noop).unwrap();
        let entry = |id: HostFnId| r.entry(id.0).unwrap();
        assert_eq!(entry(get).signature_text(), "(str, T) -> T");
        assert_eq!(entry(put).signature_text(), "(T, int) -> bool");
        assert_eq!(entry(plain).signature_text(), "() -> int");
        let at = Type::array(Type::Float);
        assert_eq!(
            entry(get).instantiate(Some(&at)),
            (vec![Type::Str, at.clone()], at.clone())
        );
        assert_eq!(
            entry(put).instantiate(Some(&at)),
            (vec![at.clone(), Type::Int], Type::Bool)
        );
        assert_eq!(entry(plain).instantiate(Some(&at)), (vec![], Type::Int));
        // The stub never runs for a compiled call; calling it directly fails.
        assert!((entry(get).func)(&mut (), &[]).is_err());
        // `T` only in the result: calls name it (`data.load<Item>(path)`).
        let load = r
            .generic_function("data", "load", &[Some(Type::Str)], None, |_| Ok(()), f)
            .unwrap();
        let entry = |id: HostFnId| r.entry(id.0).unwrap();
        assert_eq!(entry(load).signature_text(), "(str) -> T");
        assert_eq!(
            entry(load).instantiate(Some(&at)),
            (vec![Type::Str], at.clone())
        );
        // Nothing of type `T`, or two parameters of it, is refused.
        for (params, ret) in [
            (vec![Some(Type::Str)], Some(Type::Int)),
            (vec![None, None], None),
        ] {
            assert!(matches!(
                r.generic_function("data", "bad", &params, ret, |_| Ok(()), f),
                Err(RegistryError::InvalidType(_))
            ));
        }
    }

    #[test]
    fn messages_and_map_types() {
        let mut r: HostRegistry<()> = HostRegistry::new();
        r.register_standard_hooks().unwrap();
        assert_eq!(r.message_hook(), None);
        assert!(matches!(
            r.enable_messages("on_start"),
            Err(RegistryError::Duplicate(_))
        ));
        r.enable_messages("on_message").unwrap();
        assert_eq!(r.message_hook(), Some("on_message"));
        assert!(matches!(
            r.enable_messages("on_message"),
            Err(RegistryError::Duplicate(_))
        ));
        // `send` is reserved on entities.
        assert!(matches!(
            r.method(Type::Entity, "send", &[Type::Int], Type::Unit, noop),
            Err(RegistryError::Reserved(_))
        ));
        assert!(
            r.global_function("counts", &[], Type::map(Type::Str, Type::Int), noop)
                .is_ok()
        );
        assert!(matches!(
            r.global_function("bad", &[], Type::map(Type::Float, Type::Int), noop),
            Err(RegistryError::InvalidType(_))
        ));
        assert!(matches!(
            r.global_function("broadcast", &[], Type::Unit, noop),
            Err(RegistryError::Reserved(_))
        ));
        assert!(r.global_names().any(|n| n == "counts"));
        assert!(r.hook_names().any(|n| n == "on_update"));
    }

    #[test]
    fn value_types_are_validated_and_listed() {
        let mut r: HostRegistry<()> = HostRegistry::new();
        r.value_type("color", Type::Vec3).unwrap();
        assert_eq!(r.value_type_base("color"), Some(&Type::Vec3));
        assert_eq!(r.value_type_base("vec3"), None);
        assert_eq!(
            r.value_type("color", Type::Vec3),
            Err(RegistryError::Duplicate("color".into()))
        );
        assert_eq!(
            r.value_type("vec3", Type::Vec3),
            Err(RegistryError::Reserved("vec3".into()))
        );
        assert!(r.value_type("list", Type::Unit).is_err());
        r.asset_type("prefab", &[]).unwrap();
        assert!(r.value_type("prefab", Type::Str).is_err());
        let names: Vec<&str> = r.value_types().map(|(n, _)| n).collect();
        assert_eq!(names, ["color"]);
    }

    #[test]
    fn asset_types_are_validated_and_listed() {
        let mut r: HostRegistry<()> = HostRegistry::new();
        r.asset_type("prefab", &[".Prefab.RON"]).unwrap();
        r.asset_type("sound", &[".wav", ".ogg"]).unwrap();
        assert_eq!(
            r.asset_type_extensions("prefab"),
            Some(&[".prefab.ron".to_string()][..])
        );
        assert_eq!(r.asset_type_extensions("str"), None);
        let names: Vec<&str> = r.asset_types().map(|(n, _)| n).collect();
        assert_eq!(names, ["prefab", "sound"]);
        assert_eq!(
            r.asset_type("prefab", &[]),
            Err(RegistryError::Duplicate("prefab".into()))
        );
        assert_eq!(
            r.asset_type("vec3", &[]),
            Err(RegistryError::Reserved("vec3".into()))
        );
        assert_eq!(
            r.asset_type("for", &[]),
            Err(RegistryError::InvalidName("for".into()))
        );
    }
}
