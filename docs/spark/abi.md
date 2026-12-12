# Spark Host Binding ABI

This document specifies how a host (the Ember engine, the editor, tests)
embeds Spark: how it registers functions, properties, methods and lifecycle
hooks; how values cross the boundary; the calling convention; the error
model; and the hot-reload state migration rules. The language itself is
specified in [`spec.md`](spec.md).

All items live in the `spark` crate (package `spark-lang`).

---

## 1. Overview

```
HostRegistry<C> ──compile(source, path, &registry)──▶ Module<C>   (shared: Rc<Module<C>>)
                                                         │
                                Instance::new(module, entity) ──▶ Instance<C>  (one per entity)
                                                         │
                         instance.call_hook_id(&mut vm, hook, args, &mut ctx)
                                                         │
                                                        Vm  (register stack, RNG, print sink, limits)
```

* `C` is the **host context type** — whatever the engine wants every host
  function to receive (`&mut C`) during a script call, e.g. a struct holding
  `&mut World`, input state and an event queue. It is chosen by the host and
  passed explicitly to every call; Spark never stores it.
* A `HostRegistry<C>` holds bindings with **static signatures**. The compiler
  type-checks every script use against them and resolves each one to an index
  in the module's import table, so a host call at run time is an indexed
  indirect call with no name lookup and no dynamic type dispatch.
* A `Module<C>` is immutable compiled code. It owns clones of the host
  function handles it uses, so it does **not** borrow the registry; it can
  outlive it. Share one module between all instances of a script with
  `Rc<Module<C>>`.
* An `Instance<C>` is a module plus per-instance global variables and the
  `self` entity handle.
* A `Vm` executes calls. One `Vm` can run any number of modules and
  instances, one call at a time; it reuses its register and frame stacks so
  steady-state calls perform no allocation.

Spark values use `Rc`, so modules, instances and VMs are `!Send`: use them on
the thread that created them (one `Vm` per scripting thread).

---

## 2. Value representation

| Spark type | `Type` | `Value` variant | Rust payload |
|---|---|---|---|
| `unit` | `Type::Unit` | `Value::Unit` | — |
| `bool` | `Type::Bool` | `Value::Bool` | `bool` |
| `int` | `Type::Int` | `Value::Int` | `i64` |
| `float` | `Type::Float` | `Value::Float` | `f64` |
| `vec2` | `Type::Vec2` | `Value::Vec2` | `glam::Vec2` |
| `vec3` | `Type::Vec3` | `Value::Vec3` | `glam::Vec3` |
| `quat` | `Type::Quat` | `Value::Quat` | `PackedQuat` (see below) |
| `entity` | `Type::Entity` | `Value::Entity` | `u64` (opaque) |
| `str` | `Type::Str` | `Value::Str` | `Rc<str>` |
| `[T]` | `Type::Array(Box<T>)` / `Type::array(T)` | `Value::Array` | `Rc<RefCell<Array>>` (`ArrayRef`; see **Arrays** below) |
| `{K: V}` | `Type::Map(K, V)` / `Type::map(K, V)` | `Value::Map` | `Rc<RefCell<SparkMap>>` (`MapRef`; `get`/`insert`/`remove`/`len`, `iter()` in ascending key order) |
| struct | `Type::Struct(Rc<StructType>)` | `Value::Struct` | `Rc<StructValue>` (one allocation: type + fields inline) |
| enum | `Type::Enum(Rc<EnumType>)` | `Value::Enum` | `Rc<EnumValue>` (one allocation: type, tag + payload inline) |
| `fn(A) -> R` | `Type::Func(Rc<FuncType>)` | `Value::Struct` | a function value (see **Function values** below); never passed to hosts |

* `Value` implements `Debug`, `Clone`, `PartialEq`, `Display` and `Default`
  (`Unit`). Accessors return `Option`: `as_bool`, `as_int`, `as_float`
  (strict: an `Int` is not a float), `as_vec2`, `as_vec3`, `as_quat`,
  `as_entity`, `as_str`, `as_array`. Constructors: `Value::str(&str)`,
  `Value::array(Vec<Value>)`, and `From` impls for `bool`, `i64`, `f64`,
  `Vec2`, `Vec3`, `Quat`, `&str`, `String`.
* `Value` is 24 bytes. To keep it there, a quaternion is stored as a
  `PackedQuat`: public `f32` fields `x, y, z, w` without the 16-byte
  alignment of the SIMD `glam::Quat`. Convert with `PackedQuat::get()` /
  `Quat::from(p)` and `PackedQuat::from(q)`; `Value::from(q)` and
  `as_quat()` take and return `glam::Quat` directly, so most hosts never
  name the packed type.
* **Entity handles** are opaque to Spark. `INVALID_ENTITY` (`0`) is the
  default value of `entity` variables and exports. Hosts should encode their
  entity ids so that `0` is never a live entity (e.g. `hecs::Entity::to_bits`
  is non-zero).
* Values of value types are copied; strings and arrays are shared by
  reference count. An array passed to or returned from the host is the same
  array the script sees: the host may read it (`borrow()`) or modify it
  (`borrow_mut()`), but must not keep a `RefCell` borrow alive after the host
  function returns.
* **Arrays** store their elements in an `Array`, an enum over the storage
  kind (`ArrayKind`): arrays of `bool`, `int`, `float`, `vec2`, `vec3`,
  `quat` or `entity` keep them unboxed (`Array::Bool(Vec<bool>)`,
  `Array::Int(Vec<i64>)`, ... at 1/8/8/8/12/16/8 bytes per element), every
  other element type as `Array::Values(Vec<Value>)`. The kind is invisible
  to scripts and only an optimization for hosts: `Value::array(vec)` picks
  it from the elements, an empty array adopts the kind of the first element
  stored into it, and storing a value of another kind converts the array to
  `Values` (it never fails). Equality, printing and type checks ignore the
  kind. Read elements with `len()`, `get(i) -> Option<Value>`, `first()`,
  `iter()` (yields `Value`s by copy), `to_vec()`, `contains(&v)`, or match
  the variants for direct slice access (`as_values()` for `Values`); change
  them with `push`, `pop`, `insert`, `remove`, `set(i, v)`, `clear`, or
  `values_mut()`, which converts to `Values` and hands out the
  `&mut Vec<Value>`. Build one with a given kind with
  `Value::from_array(Array::with_kind(kind, capacity))`. The layout
  (`repr(C, u8)`: tag byte at offset 0, the `Vec` at offset 8) is
  documented in the `spark::array` module docs for code that reads arrays
  directly.
* **Maps**: `MapKey` is an enum of the key kinds (`Bool`, `Int`, `Str`,
  `Entity`; `MapKey::from_value`, `to_value`); entries are ordered by key.
  Build maps with `Value::map(pairs)` / `Value::empty_map()`, read them with
  `as_map()`. Like arrays, a map passed across the boundary is shared.
* **Structs and enums** are declared by scripts, so hosts cannot name their
  types in signatures, but they can inspect values: `as_struct()` gives a
  `StructValue` (`ty()`, `fields()`, `field(name)`), `as_enum()` an
  `EnumValue` (`ty()`, `tag()`, `variant()`, `payload()`). Each value is a
  single allocation holding its type, (tag) and fields inline;
  `StructValue` is `StructValue<[Value]>`, a dynamically sized type, so
  hosts take it by reference. `StructType` and
  `EnumType` describe the declaration (`name()`, `module()`, `fields()` /
  `variants()`). Type identity is structural: two descriptors are equal when
  they name the same declaration (module path and name) with the same field
  (variant) names and types, so values from two modules that import the same
  file have the same type, while a changed layout is a different type.
  Hosts build struct and enum values with `Value::new_struct(&ty,
  &fields)` (fields in declaration order) and `Value::new_enum(&ty,
  variant_index, &payload)`; both return `None` unless every value
  `matches_type` its field. The descriptors come from the `Type` a generic
  function is instantiated at (§3.1.1) or from values the script passed.
* **Function values** (lambdas and named functions used as values,
  `docs/spark/spec.md` §5.10) need no support from hosts or execution
  tiers: the compiler *defunctionalizes* them. A value is a struct whose
  field 0 (`fn`) is a tag naming the function among those of its function
  type, field 1 (`nesting`) counts how many function values it holds inside
  itself (bounded at 32 when a lambda is created), and the other fields are
  the captured variables; the default value has tag -1. Each function type
  used in a program gets a synthesized dispatcher function
  (`fn(f, args...)`, named like the type, e.g. `fn(int) -> int`) that
  matches on the tag and calls the target, passing a lambda its own value
  as an extra last argument; calling a value is an ordinary call of the
  dispatcher. The interpreter, the JIT and ahead-of-time C therefore run
  function values with no new instructions. Lambdas appear in traces and
  the debugger as `outer.lambda` with their captured variables as locals.
  The checker keeps function values away from every boundary (generic host
  functions reject `FuncType`-containing types at compile time; `pub`,
  `export`, signals and messages too), and [`Instance::migrate`] resets
  globals that hold them, since tags belong to one compilation.
* **Generic script code** (`fn max_of<T>`, `struct Stack<T>`,
  `docs/spark/spec.md` §5.13) is likewise invisible to hosts and tiers: the
  checker monomorphises it, so the module contains one ordinary function
  per instantiation (named `max_of<int>`, `Stack<str>.push`; that name
  appears in `TraceFrame::function`, profiles and the debugger) and one
  ordinary `StructType` per generic struct instantiation, whose `name()`
  includes its arguments (`Stack<int>`) and whose `module()` is the file
  declaring the generic. Hosts receive and build such values like any
  struct. (Generic *host* functions, §3.1.1, are a different mechanism.)
* `Value::shallow_matches(&Type)` checks the variant (O(1); for structs and
  enums it compares the type descriptor); `Value::matches_type(&Type)` also
  checks array and map elements recursively; `Value::coerce_to(&Type)`
  additionally widens `Int` to `Float`. `Value::deep_clone()` copies arrays
  and maps recursively (struct and enum payloads too), producing a value
  that shares no mutable state.

---

## 3. Registering bindings

All host callables share one type:

```rust
pub type HostFn<C> = Rc<dyn Fn(&mut C, &[Value]) -> Result<Value, String>>;
```

Registration methods accept any `F: Fn(&mut C, &[Value]) -> Result<Value, String> + 'static`
(closures capturing nothing, or capturing cloneable/shared state such as an
`Rc<Cell<_>>`). Every method validates its input and returns
`Result<_, RegistryError>`:

| `RegistryError` | Cause |
|---|---|
| `InvalidName(name)` | not an ASCII identifier, or a Spark keyword |
| `Reserved(name)` | collides with a builtin module (`math`, `vec2`, `vec3`, `quat`), builtin function (`print`, `vec2`, `vec3`, `quat`, `int`, `float`, `str`, `assert`), builtin method or component field of the receiver type |
| `Duplicate(name)` | already registered (functions per module; methods and properties share one namespace per receiver type; hooks) |
| `InvalidType(msg)` | a parameter, property or array element of type `unit`; a map key that is not `int`/`str`/`bool`/`entity`; a struct or enum type |

### 3.1 Module functions

```rust
fn function<F>(&mut self, module: &str, name: &str, params: &[Type], ret: Type, f: F)
    -> Result<HostFnId, RegistryError>;
```

Callable from scripts as `module.name(args)`. Example:

```rust
registry.function("input", "key_down", &[Type::Str], Type::Bool, |ctx: &mut Ctx, args| {
    Ok(Value::Bool(ctx.input.is_down(args[0].as_str().unwrap_or_default())))
})?;
```

Registering any function in a module makes the module name reserved in
scripts (it cannot be used as a variable name).

#### 3.1.1 Generic module functions

```rust
pub type GenericHostFn<C> = Rc<dyn Fn(&mut C, &[Value], &Type) -> Result<Value, String>>;
pub type GenericFilter = fn(&Type) -> Result<(), String>;

fn generic_function<F>(&mut self, module: &str, name: &str,
    params: &[Option<Type>], ret: Option<Type>, accepts: GenericFilter, f: F)
    -> Result<HostFnId, RegistryError>
where F: Fn(&mut C, &[Value], &Type) -> Result<Value, String> + 'static;
```

For functions that take values of any type, including script structs and
enums (a save game, a serializer, a data file loader). At most one entry
of `params` is `None`: that parameter has the type variable `T`; `ret:
None` returns `T`. A function with no `T` parameter must return `T`
(otherwise `InvalidType`), and every call names it: `data.load<Item>(path)`.
At each call the compiler:

1. takes `T` from the call's one type argument when it has one
   (`save.get_value<Stats>("k", Stats {})`, the argument in the `T`
   position is then checked against it), else checks the argument in the
   `T` position without an expected type, so `T` is its static type
   (`[]`/`{}` literals need a typed variable). A call of a function
   without a `T` parameter that names no type, or names more than one, is
   an error;
2. rejects `unit` and asks `accepts(&T)`: an `Err(reason)` is a compile
   error at the argument (``store.put` cannot take a value of type
   `entity`: <reason>``);
3. imports the function **instantiated** at `T`: one import per distinct
   `T` in the module, with the concrete signature (`T` substituted), so the
   call is an ordinary `CallHost` in the VM and the JIT and its result is
   checked against the instantiated return type like any host call.

`f` receives the arguments and the instantiated `T`, e.g. to walk struct
fields (`StructType::fields()`) or build the return value
(`Value::new_struct`, with `FieldDef::default()` for fields a source
lacks). Completion and signature help show `T`: `(str, T) -> T`, `(str) ->
T`. `Module::structs()` lists the struct types a script declares (sorted by
name, not imported or generic ones), so a host can find the type a data
file names.

```rust
registry.generic_function(
    "save", "get_value", &[Some(Type::Str), None], None,
    |t| if contains_entity(t) { Err("entities cannot be saved".into()) } else { Ok(()) },
    |ctx: &mut Ctx, args: &[Value], ty: &Type| ctx.read(args[0].as_str().unwrap_or(""), ty, &args[1]),
)?;
```

#### 3.1.2 Module functions written in Spark

```rust
fn script_functions(&mut self, module: &str, source: &str) -> Result<(), RegistryError>;
```

Adds the functions declared in `source` (Spark code: only `fn`
declarations, which may be generic and may share a name when their
parameter counts differ) to `module`, next to its host functions. Scripts
call them as `module.name(args)`; each script that does compiles its own
copy (instantiated like a generic function, `docs/spark/spec.md` §5.13),
so they run in every tier, may take function values and lambdas, and may
start coroutines. Their code can use the module's host functions and the
host's other bindings. They are checked when first used, never in
scripts that do not call them; their traces show the path `<builtin>`,
and the debugger does not stop inside them (it stops in the lambdas they
call). An error in their code is reported at the script's call, as an
internal error naming the function. Fails with
`RegistryError::InvalidSource` when `source` does not parse or declares
anything but non-`pub` functions, and with `Duplicate` when a name is a
host function of the module (in either order of registration) or repeats
a script function with the same parameter count. Ember uses it for `time.after`/`every` and
`tween.run`; Spark itself implements the array methods taking functions
(`sort_by`, `map`, `filter`, ...) this way.

### 3.2 Global functions

```rust
fn global_function<F>(&mut self, name: &str, params: &[Type], ret: Type, f: F)
    -> Result<HostFnId, RegistryError>;
```

Callable as `name(args)`. Scripts may not define a function with the same
name.

### 3.3 Methods

```rust
fn method<F>(&mut self, receiver: Type, name: &str, params: &[Type], ret: Type, f: F)
    -> Result<HostFnId, RegistryError>;
```

Callable as `value.name(args)` on any value of type `receiver` (typically
`Type::Entity`). `params` lists only the explicit arguments; the receiver is
passed as `args[0]`.

```rust
registry.method(Type::Entity, "apply_force", &[Type::Vec3], Type::Unit, |ctx: &mut Ctx, args| {
    let e = args[0].as_entity().ok_or("expected entity")?;
    let f = args[1].as_vec3().ok_or("expected vec3")?;
    ctx.physics.apply_force(e, f).map_err(|e| e.to_string())?;
    Ok(Value::Unit)
})?;
```

Registering `valid` on `Type::Entity` is allowed and **replaces** the builtin
`valid()` (which only compares against `INVALID_ENTITY`); use it to make
`e.valid()` test liveness.

### 3.4 Properties

```rust
fn property<G, S>(&mut self, receiver: Type, name: &str, ty: Type, getter: G, setter: S)
    -> Result<(HostFnId, HostFnId), RegistryError>;
fn readonly_property<G>(&mut self, receiver: Type, name: &str, ty: Type, getter: G)
    -> Result<HostFnId, RegistryError>;
```

* The **getter** receives `[receiver]` and must return a value of type `ty`.
* The **setter** receives `[receiver, new_value]` and should return
  `Value::Unit` (its return value is ignored).
* Scripts read with `e.position` and write with `e.position = v`,
  `e.position += v` or component writes such as `e.position.y = 3.0` /
  `self.position.y += 1`. Compound and component writes compile to
  **get → modify in a register → set**: exactly one getter call and one
  setter call per statement.
* Assigning to a read-only property is a compile error.

```rust
registry.property(
    Type::Entity, "position", Type::Vec3,
    |ctx: &mut Ctx, args| {
        let e = args[0].as_entity().ok_or("expected entity")?;
        ctx.world.position(e).map(Value::Vec3).ok_or_else(|| format!("entity {e} has no transform"))
    },
    |ctx: &mut Ctx, args| {
        let e = args[0].as_entity().ok_or("expected entity")?;
        ctx.world.set_position(e, args[1].as_vec3().ok_or("expected vec3")?);
        Ok(Value::Unit)
    },
)?;
registry.readonly_property(Type::Entity, "name", Type::Str, |ctx: &mut Ctx, args| {
    Ok(Value::from(ctx.world.name(args[0].as_entity().unwrap_or(0))))
})?;
```

### 3.5 Lifecycle hooks

```rust
fn hook(&mut self, name: &str, params: &[Type]) -> Result<HookId, RegistryError>;
fn register_standard_hooks(&mut self) -> Result<StandardHooks, RegistryError>;
fn hook_id(&self, name: &str) -> Option<HookId>;
fn hooks(&self) -> &[HookDecl];
```

`register_standard_hooks` declares `on_start()`, `on_update(dt: float)`,
`on_fixed_update(dt: float)`, `on_collision(other: entity)`,
`on_collision_end(other: entity)` and `on_destroy()` and returns their ids in
a `StandardHooks` struct.

A script function whose name is a declared hook must have exactly the
declared parameter types and return `unit`, otherwise compilation fails.
`HookId`s are dense indices into the registry's hook list; **every module
compiled against the same registry uses the same ids**, so the engine resolves
hook names once and calls hooks by id every frame.

A function whose name is a near miss of a declared hook (`on_udpate`)
produces a compile warning.

```rust
fn forbid_waiting(&mut self, hook: HookId);
fn hook_may_wait(&self, name: &str) -> bool;
```

A hook may *wait* (contain a `wait*` or call a function that does, see
§6.1) unless the host forbids it with `forbid_waiting`: then a script whose
hook waits does not compile, and the error names the wait. Forbid it for
hooks called every frame or step, where each call would otherwise start a
new coroutine. `register_standard_hooks` forbids it for `on_update`,
`on_fixed_update` and `on_destroy`; the Ember engine adds
`on_late_update`.

### 3.6 Messages

```rust
fn enable_messages(&mut self, hook: &str) -> Result<(), RegistryError>;
fn message_hook(&self) -> Option<&str>;
```

`enable_messages("on_message")` turns on typed messages between instances:

* Scripts get `target.send(value)` (a builtin method of `entity`) and
  `broadcast(value)` for any non-`unit` value. Each call deep-copies the
  value and queues a `Message { sender, target, value, site, trace }` on
  the `Vm` (`sender` is the calling instance's `self`; `target` is
  `MessageTarget::Entity(id)` or `MessageTarget::Broadcast`; `site` is the
  `send` call's `SendSite { path, line, col }`, `None` for broadcasts, so
  the host can report a message that reaches no one where it was sent;
  `trace` is the sending code's call stack, innermost first, recorded only
  while the `Vm`'s debugger is armed, so a debugger stopped in the handler
  can show where the message came from).
* A script may define handlers `fn on_message(msg: T)` or
  `fn on_message(msg: T, from: entity)`, one per message type `T`
  (duplicates are compile errors). `Module::message_types()` lists them in
  declaration order, `Module::message_type()` gives the first. Scripts
  share message types by importing the module that declares them.
* Without `enable_messages`, `send` and `broadcast` are compile errors and a
  function named `on_message` is an ordinary function. `send` on `entity`
  and the function name `broadcast` are reserved either way.

```rust
fn callback_function(&mut self, name: &str) -> Result<(), RegistryError>;
fn callback_functions(&self) -> impl Iterator<Item = &str>;
```

`callback_function(name)` declares a function the host looks up by name and
calls itself, checking its parameters when it does (Ember's
`on_net_message(from: int, msg: T)`, whose message type is each script's
own). It is not a hook: nothing is checked at compile time, but the checker
knows the name, so it never reports the function as a misspelt hook and
suggests it for near misses (`on_net_mesage`). Declaring a name twice, or
the name of a hook or of the message handler, fails with
`RegistryError::Duplicate`.

Delivery is the host's job, so it can pick a deterministic point in its
frame:

```rust
for msg in vm.take_messages() {           // in send order
    match &msg.target {
        MessageTarget::Entity(id) => { /* look up the instance, check liveness */ }
        MessageTarget::Broadcast => { /* every instance, in a stable order */ }
    }
    let outcome = instance.deliver_message(&mut vm, &msg, &mut ctx)?; // Delivery
}
```

`Instance::deliver_message` runs the handler whose type is exactly the
value's (else, for an `Int`, a `float` handler, which gets it widened) and hands the
handler its own deep copy of the value, so the receivers of one broadcast
never share arrays or maps with each other or with the queued message. It
returns
`Delivery::Delivered`, `Delivery::NoHandler` or `Delivery::TypeMismatch`
(no handler takes the value). A host with several scripts per entity
delivers to each of them and treats the message as delivered if any
handler ran.
The handler call is an ordinary top-level call with the usual budgets.
`Vm::set_message_limit(n)` bounds the messages one top-level call may send
(default `DEFAULT_MESSAGE_LIMIT` = 1024; exceeding it is a runtime error),
and a VM holds at most `MAX_PENDING_MESSAGES` (65 536) undelivered messages,
so a host that never drains them gets errors instead of unbounded memory
use.

### 3.7 Script handles and signals

```rust
fn enable_script_handles<F>(&mut self, f: F)
where F: Fn(&mut C, &ScriptCall<'_>, &[Value]) -> Result<Value, String> + 'static;
```

A file that declares variables, signals or `pub fn`s is a *script*
(language reference §5.9). Importing one gives the importer a script type
(`Type::Script(ScriptType)`, nominal by the script's path) whose handles
are, at run time, `Value::Entity` values. Every operation on a handle
compiles to a host import that calls the function given to
`enable_script_handles` with a [`ScriptCall`] and the arguments:

| `call.op` | Source | `args` | Result |
|---|---|---|---|
| `ScriptOp::Valid` | `h.valid()` | `[entity]` | `Bool` |
| `ScriptOp::Get(name)` | `h.name` | `[entity]` | the variable's value |
| `ScriptOp::Set(name)` | `h.name = v` | `[entity, v]` | `Unit` |
| `ScriptOp::Call(name)` | `h.name(args)` | `[entity, args...]` | the function's result |
| `ScriptOp::Emit(signal)` | `signal.emit(args)` | `[self, args...]` | `Unit` |
| `ScriptOp::Connect { signal, target, function }` | `h.signal.connect(f)` | `[source entity, target entity]` | `Unit` |
| `ScriptOp::Disconnect { .. }` | `h.signal.disconnect(f)` | as `Connect` | `Unit` |

`call.script` is the handle's script path (for `Emit`, `Connect` and
`Disconnect` the path of the script declaring the signal; `Connect::target`
is the path of the connected function's script), `call.params` the
parameter types of the variable, function or signal and `call.ret` the
result type. For `Emit`, `call.site` is the emitting code's call stack
(innermost first) while the `Vm`'s debugger is armed (breakpoints set or a
step pending: every call then runs in the interpreter), empty otherwise;
a host keeps it with the queued signal to show where a connected function
was called from. For `Call`, `call.debugger` is the calling `Vm`'s
debugger when the call can wait at this operation (a `*_debuggable` call
in the interpreter while the debugger is armed), `None` otherwise (native
code, plain calls); see §10, "Handle calls". The result must have that type, as for any host function;
an `Err(message)` becomes a runtime error with exactly that message.

The host function must not re-enter the calling VM (it is borrowed for the
call). A host implements `Get`/`Set`/`Call` by running the target instance
on a *different* `Vm` (the Ember runtime keeps a small pool of them, one
per nesting level) with `Instance::get_global`/`set_global`/`call`, and
refuses calls into an instance that is already running. `Emit` should only
queue: the host runs connected functions after the emitting top-level call
returns.

Without `enable_script_handles`, importing a script is a compile error
("this host does not support script handles"). The JIT and ahead-of-time
tiers need nothing extra: script imports are ordinary host imports, and a
handle is an `entity` in registers.

What a script exposes is available without compiling it fully:
`spark::script_interface(source, path, &registry, &mut resolver)` returns a
`ScriptInterface` (public variables with `writable`/`exported`, `pub fn`s
with parameter names and types, signals) from its declarations alone, and a
compiled module reports its own through `Module::interface()` and
`Module::is_public_function(name)`. `spark::connectable(signal, bound,
params)` is the rule editors use to offer compatible functions for a
signal.

**Interfaces.** An interface handle (`interface Damageable` in
`shared.spk`, language reference §5.11) is a `ScriptType` whose path is
`"<module path>#<Name>"` (`"scripts/shared.spk#Damageable"`;
`ScriptType::is_interface()` tells them apart). Operations through it
arrive with that path as `call.script`; only `Valid` and `Call` occur.
A script that says `implements shared.Damageable` lists the interface path
in `ScriptInterface::implements` (its compiled `Module::interface()` too),
so a host resolves an interface handle to the first instance on the
entity whose script's `implements` contains `call.script`.

`ScriptOp::ConnectValue { signal, target, function }` connects a
function value (`args = [source, connecting entity, value]`): when the
signal is emitted, call the connecting script's `function` (callable by
name) with the value followed by the signal's values. Drop these
connections when the connecting script is reloaded or its entity goes
away; there is no matching disconnect.

### 3.8 Asset types

```rust
fn asset_type(&mut self, name: &str, extensions: &[&str]) -> Result<(), RegistryError>
fn asset_type_extensions(&self, name: &str) -> Option<&[String]>
fn asset_types(&self) -> impl Iterator<Item = (&str, &[String])>
```

`asset_type("prefab", &[".prefab.ron"])` makes `prefab` a type name that
means `str` (a project path) in scripts. Values cross the boundary as
`Value::Str`, so host functions keep taking `Type::Str`. The name exists
for tools: `export var enemy: prefab` reports `Some("prefab")` in
`ExportInfo::asset`, which an editor turns into a file picker of that kind,
and the checker warns when a constant default does not end in one of the
`extensions` (matched case-insensitively; an empty list accepts any file).
Errors: `InvalidName` (not an identifier), `Reserved` (a built-in type
name), `Duplicate`. A script's own struct, enum or imported script of the
same name takes precedence. Ember registers `prefab`, `scene`, `material`,
`sound`, `texture`, `model` and `data` (`ember_runtime::bindings::ASSET_TYPES`).

**Value types.**

```rust
fn value_type(&mut self, name: &str, base: Type) -> Result<(), RegistryError>
fn value_type_base(&self, name: &str) -> Option<&Type>
fn value_types(&self) -> impl Iterator<Item = (&str, &Type)>
```

`value_type("color", Type::Vec3)` makes `color` a type name that means
`vec3` in scripts (values cross as `Value::Vec3`). Like an asset type it is
for tools: `export var tint: color` reports `Some("color")` in
`ExportInfo::asset` (with `ty` `Vec3`), which an editor turns into a colour
picker. `base` must be one of `bool`, `int`, `float`, `str`, `vec2`, `vec3`,
`quat` (`Unknown` otherwise); errors are as for asset types, and a name
cannot be both. Ember registers `color` (`ember_runtime::bindings::VALUE_TYPES`).

### 3.9 Named arguments

```rust
fn name_arg(&mut self, qualified: &str, arg: usize, kind: &str) -> Result<(), RegistryError>
// on the compiled module:
fn named_literals(&self) -> &[NamedLiteral]   // { kind, text, span, function }
```

Some `str` arguments name something only the host knows: an input
action, an audio bus, a file. `name_arg("input.action_pressed", 0,
"input_action")` declares argument 0 (as scripts write the call; a
method's receiver is not counted, so methods are named `entity.play_clip`)
of a registered function to be such a name of `kind` (any identifier the
host chooses). The checker then lists every string constant the root
script's functions pass there — a literal, or a `const` holding one, with
the span of what was written — in `Module::named_literals`, in source
order. Nothing changes at run time; tools compare the names with what the
project defines before the game runs (Ember's editor, language server and
`ember-editor check` warn about `input.action_pressed("quiksave")` with the
closest action as a quick fix; the table is
`ember_runtime::bindings_names::NAMED_ARGS`). Errors: `Unknown` when no
such function is registered or the argument is not a `str`,
`InvalidName` for a `kind` that is not an identifier.


---

## 4. Calling convention

* Arguments are passed as a slice `&[Value]` that is a direct view into the
  VM's register stack (no copying). For methods and property accessors the
  receiver is `args[0]`; a setter receives `[receiver, value]`.
* The compiler guarantees that `args.len()` equals the declared parameter
  count and that each argument's variant matches its declared type (`int`
  arguments to `float` parameters are converted before the call). Host code
  should still use the `Option` accessors and return `Err` instead of
  panicking.
* The host must return a value of the declared return type (`Value::Unit` for
  `Type::Unit`). The VM checks the returned variant; a mismatch becomes a
  runtime error (`host function ... returned a value of type ... but is
  declared to return ...`). For arrays only the outer variant is checked —
  the host is responsible for element types; if it violates them the script
  faults with a runtime error (never undefined behaviour or a panic).
* Returning `Err(message)` aborts the script call with a `RuntimeError`
  whose message is ``host function `module.name` failed: <message>`` and whose
  location is the script call site.
* Host functions must not panic (a panic unwinds through the VM like any Rust
  panic) and **must not re-enter the VM** — the `Vm` is mutably borrowed for
  the duration of the call, so the borrow checker prevents re-entry with the
  same `Vm`. Engines should queue cross-entity effects (e.g. collision
  callbacks triggered by `world.destroy`) and dispatch them after the current
  script call returns.

---

## 5. Compiling

```rust
pub fn compile<C>(source: &str, path: &str, registry: &HostRegistry<C>)
    -> Result<Module<C>, Vec<Diagnostic>>;
pub fn compile_with_imports<C>(source: &str, path: &str, registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver) -> Result<Module<C>, Vec<Diagnostic>>;
pub fn compile_with_options<C>(source: &str, path: &str, registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver, options: &CompileOptions)
    -> Result<Module<C>, Vec<Diagnostic>>;
pub struct CompileOptions { pub tests: bool }

pub trait ImportResolver {
    fn resolve(&mut self, from: &str, path: &str) -> Result<ResolvedImport, String>;
}
pub struct ResolvedImport { pub path: String, pub source: String }
```

* `path` is used in messages only. Sources larger than `MAX_SOURCE_LEN`
  (8 MiB) are rejected with a single diagnostic.
* **Imports.** `compile` rejects `import`; `compile_with_imports` asks the
  resolver for every imported module. `from` is the canonical path of the
  importing module and `path` the string written in the script; the
  resolver validates it with the host's rules, returns the canonical path
  (modules with the same canonical path are loaded once, and cycles are
  detected on it) and the source, or `Err(reason)`, which is reported at the
  import as ``cannot import `path`: reason``. Spark itself rejects empty
  paths, paths longer than 1024 bytes and control characters, and bounds the
  graph (`MAX_MODULES` = 256 modules, `MAX_IMPORT_DEPTH` = 32,
  `MAX_TOTAL_SOURCE` = 64 MiB). `SourceMap` is an in-memory resolver for
  tests and tools. The Ember runtime resolves imports as project asset paths
  (`normalize_path`, `.spk` only).
* Imported functions are compiled into the module (static linking);
  `Module::dependencies()` lists every imported module (transitively) with
  the FNV-1a hash of the compiled source (`spark::source_hash`), so a host
  can recompile dependents when a dependency changes.
* Errors inside imported modules are reported at the importing `import`
  declaration of the root script, with `path:line:col: message` notes.
  Warnings of imported modules are not reported (they appear when the module
  itself is compiled).
* On failure, the returned list contains every error found (plus warnings),
  sorted by position and capped at `MAX_DIAGNOSTICS` (200). Syntax errors are
  all reported; if the file has none, all type errors are reported.
* On success, warnings are available from `Module::warnings()`.
* **Tests.** `compile_with_imports` leaves a file's `test "name" { ... }`
  blocks out entirely (they are neither checked nor compiled; language
  reference §5.12). With `CompileOptions { tests: true }` they are checked
  and compiled, and `Module::tests()` lists them as `TestInfo { name,
  function, line, col }` in source order; a host runs one with
  `Instance::call(vm, &info.function, &[], ctx)` (the function is named
  `test "name"`, which no script can call) and reports its result: `Ok`
  passes, an `Err(RuntimeError)` fails with its message and trace. Tests
  of imported modules are always left out.
* `Diagnostic { severity: Severity, message: String, span: Span { start, end, line, col }, notes: Vec<String>, suggestion: Option<String>, unnecessary: bool, removal: Option<Span> }`
  — `start`/`end` are byte offsets, `line`/`col` are 1-based (columns count
  Unicode scalar values). `suggestion` is a quick fix: text that replaces the
  source under `span` (the misspelt name of an unknown type, function,
  variable, module, member, field, variant or hook, chosen by edit distance;
  or the module-qualified form of an imported name). The same advice is
  among the `notes` as `help: did you mean `x`?`. `unnecessary` marks code
  that does nothing (an unused variable; editors fade it), and `removal` is a
  second quick fix: the region (a whole `let`/`var` statement whose variable
  is never used and whose initializer only computes a value, without calls
  of script or host functions) whose deletion changes nothing else.
  `Diagnostic::render(&self, source, path) -> String`
  produces rustc-style output with the source line and a `^^^` underline;
  `render_all(&[Diagnostic], source, path)` renders a list. Very long source
  lines are shown as a window of about 200 characters around the span.

`Module<C>` API:

| Method | Purpose |
|---|---|
| `path()` | the path given to `compile` |
| `exports() -> &[ExportInfo]` | `ExportInfo { name: String, ty: Type, default: Value, asset: Option<String> }` for every `export var`, in declaration order; `asset` is the asset type (§3.8) a path export was declared with, or the value type (`color`) |
| `globals() -> &[GlobalInfo]` | `GlobalInfo { name, ty, mutable, exported }` for every global |
| `warnings() -> &[Diagnostic]` | compile warnings |
| `function_names()`, `has_function(name)` | the script's own top-level functions (not imported functions or methods) |
| `dependencies() -> &[Dependency]` | imported modules: `Dependency { path, hash }`, sorted by path |
| `string_constants() -> Vec<Rc<str>>` | every string literal the code can produce (the script's and its imports' functions, global initializers, constant arrays), sorted and deduplicated; hosts load the assets a script names ahead of use (Ember preloads the prefabs) |
| `message_type() -> Option<&Type>` | the type the message handler accepts |
| `has_hook(name)`, `has_hook_id(HookId)`, `hook_id(name)` | hook lookup |
| `instruction_count()`, `disassemble()` | introspection / debugging |

**Tooling: members at a position.** Editors complete `value.` with the
members of the value's static type by running the real parser and checker
up to that point:

```rust
pub fn members_at<C>(source: &str, path: &str, registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver, offset: usize) -> Option<MemberList>;
pub struct MemberList { pub receiver: Option<Type>, pub receiver_name: String,
    pub members: Vec<Member> }
pub struct Member { pub name: String, pub kind: MemberKind, pub detail: String }
// MemberKind: Field, Property, Method, Variant, Function, Constant, Type
```

`offset` is the byte where the member name starts (right after the `.`);
a missing name is filled in internally, so `xs.` and `xs.le` both work.
The result lists struct fields, `vec3`/`quat` components, script methods,
host properties and methods (with `(read-only)` details), built-in methods
of `str`/arrays/maps, `send` on entities, the functions of host and
built-in modules, the functions/constants/types of imported modules and
the variants of enums, sorted by name; `detail` is a signature such as
`(str, int) -> bool` or a type such as `: vec3`. `None` means the position
does not follow a `.` or the receiver's type is unknown; errors elsewhere
in the file do not prevent an answer.

---

## 6. Instances

```rust
impl<C> Instance<C> {
    pub fn new(module: Rc<Module<C>>, self_entity: u64) -> Self;
    pub fn init_globals(&mut self, vm: &mut Vm, ctx: &mut C) -> Result<(), RuntimeError>;

    pub fn has_hook(&self, name: &str) -> bool;
    pub fn has_hook_id(&self, hook: HookId) -> bool;
    pub fn call_hook(&mut self, vm: &mut Vm, name: &str, args: &[Value], ctx: &mut C) -> Result<Value, RuntimeError>;
    pub fn call_hook_id(&mut self, vm: &mut Vm, hook: HookId, args: &[Value], ctx: &mut C) -> Result<Value, RuntimeError>;
    pub fn call(&mut self, vm: &mut Vm, function: &str, args: &[Value], ctx: &mut C) -> Result<Value, RuntimeError>;

    pub fn get_export(&self, name: &str) -> Option<&Value>;
    pub fn set_export(&mut self, name: &str, value: Value) -> Result<(), ExportError>;
    pub fn exports(&self) -> impl Iterator<Item = (&str, &Value)>;
    pub fn get_global(&self, name: &str) -> Option<&Value>;
    pub fn set_global(&mut self, name: &str, value: Value) -> Result<(), ExportError>;

    pub fn module(&self) -> &Rc<Module<C>>;
    pub fn self_entity(&self) -> u64;
    pub fn set_self_entity(&mut self, entity: u64);

    pub fn migrate(&self, new_module: Rc<Module<C>>, vm: &mut Vm, ctx: &mut C)
        -> Result<(Instance<C>, MigrationReport), RuntimeError>;
}
```

Recommended spawn sequence:

1. `Instance::new(module, entity)` — globals with constant initializers
   (including all exports) already hold their values; others hold their
   type's default.
2. `init_globals(&mut vm, &mut ctx)` — runs the remaining initializers in
   declaration order (they may call host functions and read `self`).
3. `set_export(name, value)` for each saved/edited export value. `int` is
   accepted for `float` exports, and a `str` naming a variant for an enum
   export. Errors: `ExportError::Unknown`,
   `ExportError::TypeMismatch { name, expected, found }` (also for a
   variant name the enum does not have).
4. `call_hook_id(..., hooks.on_start, &[], ...)`.

Calls:

* `call_hook` / `call_hook_id` return `Ok(Value::Unit)` without running
  anything when the script does not define the hook; check `has_hook_id`
  first to skip even that. `call_hook` with a name that the registry never
  declared is an error.
* Arguments passed by the host are validated against the function's
  parameter types (count, variant and, for arrays, every element
  recursively); `Int` is widened to `Float`. When no
  conversion is needed the slice is used directly (no allocation).
* `set_global` edits any mutable global (e.g. from an inspector);
  `let` constants return `ExportError::Immutable`.
* **Struct exports** are flattened: `export var stats: Stats` appears in
  `Module::exports()` as one `ExportInfo` per (nested) field, named
  `stats.hp`, `stats.pos`, ..., each with an exportable type, and
  `get_export`/`set_export`/`exports()` use those names, so editors and
  scene files only ever see the basic exportable types.
* **Enum exports** (enums whose variants carry no values) are best stored
  by variant name, which survives reordering the declaration:
  `value.export_variant_name()` gives the name of such a value and
  `Value::str(name).coerce_export(&ty)` the value back (`None` for a name
  the enum no longer has); `set_export` applies the same conversion. The
  variants are listed by `Type::Enum(e)` → `e.variants()`.
* `deliver_message(&mut vm, &Message, &mut ctx) -> Result<Delivery, RuntimeError>`
  and `message_type()` — see §3.6.

### 6.1 Coroutines

```rust
impl<C> Instance<C> {
    pub fn has_coroutines(&self) -> bool;
    pub fn advance_coroutines(&mut self, vm: &Vm, dt: f64, unscaled: f64);
    pub fn resume_next_coroutine(&mut self, vm: &mut Vm, ctx: &mut C)
        -> Option<Result<CoOutcome, RuntimeError>>;
    pub fn resume_next_coroutine_debuggable(&mut self, vm: &mut Vm, ctx: &mut C)
        -> Option<Result<CallOutcome<CoOutcome>, RuntimeError>>;
    pub fn signal_emitted(&mut self, entity: u64, script: &str, signal: &str) -> usize;
    pub fn waits_for_signals(&self) -> bool;
    pub fn stop_coroutines(&mut self) -> usize;
    pub fn coroutines(&self) -> Vec<CoroutineInfo>;
}
impl<C> Module<C> {
    pub fn uses_coroutines(&self) -> bool;
    pub fn waits_for_signals(&self) -> bool;
}
impl Vm {
    pub fn begin_frame(&mut self);
    pub fn frame(&self) -> u64;
}
pub enum CoOutcome { Waiting(Wait), Finished }
pub enum Wait { Start, Seconds(f64), Realtime(f64), Frames(u64),
                Signal { entity: u64, script: Rc<str>, signal: Rc<str> } }
```

Coroutines (language rules in `spec.md` §8.1) live in their instance:
dropping the instance drops them. Calling a function that suspends
(`call`, `call_hook_id`, a message handler, a handle call or a signal's
connected function) starts it as a coroutine and runs it at once to its
first wait; the call returns `Unit`. `start(f)` in a script queues one.

The host schedules them with a **coroutine pass** once a frame:

1. `vm.begin_frame()` at the start of every frame, before any hook. A wait
   that begins in a hook before the frame's pass is not counted down in
   that pass (its frame's time had already passed).
2. For each instance with `has_coroutines()`, in a fixed order (Ember:
   ascending entity id, then script list order):
   `advance_coroutines(&vm, dt, unscaled)` counts game time, real time and
   one frame down, then call `resume_next_coroutine` until it returns
   `None`. Each resumption is its own top-level call with the usual
   budgets; an `Err` ends that coroutine only.
3. When a script emits a signal, call `signal_emitted(source, script_path,
   signal)` on instances with `waits_for_signals()`; the woken coroutines
   run in the next pass (or later in the current one).

An instance the host skips (Ember: its entity is inactive) keeps its
coroutines frozen. Instances of modules where `uses_coroutines()` is
false never have any, so hosts may skip them. `coroutines()` describes
each one (function, innermost function and line it waits at, what it
waits for) for debuggers. Suspending functions are never compiled by the
JIT or the ahead-of-time generator; their callees are.

---

## 7. The VM

```rust
pub struct VmConfig {
    pub instruction_budget: Option<u64>, // default Some(10_000_000); None = unlimited
    pub max_call_depth: usize,           // default 1024
    pub max_registers: usize,            // default 1 << 20
    pub max_allocation_bytes: Option<u64>, // default Some(256 MiB); None = unlimited
}

impl Vm {
    pub fn new() -> Self;
    pub fn with_config(config: VmConfig) -> Self;
    pub fn config(&self) -> &VmConfig;
    pub fn config_mut(&mut self) -> &mut VmConfig;
    pub fn seed(&mut self, seed: u64);                              // math.random* stream
    pub fn set_print_handler(&mut self, handler: impl FnMut(&str) + 'static);
    pub fn clear_print_handler(&mut self);
    pub fn take_output(&mut self) -> Vec<String>;                   // buffered print lines
    pub fn last_instruction_count(&self) -> u64;
    pub fn begin_frame(&mut self);                                  // coroutine passes, §6.1
    pub fn frame(&self) -> u64;
}
```

* **Faults raised by operators**: integer `/` and `%` by zero and shift
  counts outside `0..=63` (`<<`, `>>`) are runtime errors; they are never
  constant-folded away, so they fail at run time with a location.
* **Instruction budget**: each *top-level* call (hook or function) may
  execute at most `instruction_budget` instructions; the limit protects the
  editor from infinite loops. Builtins that do work proportional to their
  input (string search/case conversion/concatenation/comparison/`find`/
  `substring`/`replace`/`split`/`join`, array insert/remove/contains/clear/
  reverse/sort/sorted_indices, `copy`, formatting, `==` on structs and enums) are charged one extra unit
  per 64 bytes or elements, so no instruction does unbounded work for one
  unit. A budget fault never leaves a variable without a value of its
  declared type: the faulting statement either completed or left the place
  as it was.
  All global initializers run by one `init_globals` or `migrate` call share
  **one** budget.
* **Allocation budget**: every string and array a call creates (and every
  array growth) is charged against `max_allocation_bytes` per top-level call
  (shared the same way); exceeding it is a `RuntimeError`
  ("memory limit exceeded"). Strings are additionally capped at
  `MAX_STRING_LEN` (16 MiB) and arrays at `MAX_ARRAY_LEN` elements. The
  budget limits what one call allocates; state that a script keeps growing
  across many calls (e.g. pushing to a global array every frame) is bounded
  only by those per-value caps, so engines should still monitor scripts.
* **Call depth / registers**: script recursion is bounded by
  `max_call_depth` and `max_registers`; exceeding either is a
  `RuntimeError`, never a native stack overflow. Independently of these
  limits, a `Vm` keeps 65,536 register slots (1.5 MB) of slack above the
  deepest frame of the current call, so that register accesses need no
  bounds checks; the register stack is allocated on the first call and
  reused.
* **`print`**: if a handler is installed, each `print(...)` call invokes it
  with one line (no trailing newline); otherwise lines are buffered and
  retrieved with `take_output()`. The buffer keeps at most
  `MAX_BUFFERED_OUTPUT` (4 MiB); older lines are dropped and the first line
  returned by `take_output()` then reports how many. Spark never writes to
  stdout.
* **RNG**: deterministic xorshift64*; `seed` resets it. The stream is shared
  by everything that runs on this `Vm`.
* After a runtime error the VM is reset and immediately reusable.

---

## 8. Error model

| Phase | Type | Contents |
|---|---|---|
| registration | `RegistryError` | invalid/reserved/duplicate names, invalid types |
| compilation | `Vec<Diagnostic>` | every syntax/type error with spans and notes |
| export editing | `ExportError` | unknown variable, type mismatch, immutable |
| execution | `RuntimeError` | see below |

```rust
pub struct RuntimeError {
    pub message: String,
    pub path: String,              // file the span refers to
    pub span: Option<Span>,        // faulting instruction (None for argument validation errors)
    pub trace: Vec<TraceFrame>,    // innermost first: TraceFrame { function, path, line, col }
}
```

A fault inside an imported function reports the imported file in `path`
(the span is in that file) and in the frame's `path`; imported functions are
named `module.function` (methods `Type.method`) in traces.

`RuntimeError` implements `Display` (one line plus `at function (path:line:col)`
frames) and `render(&self, source) -> String` (rustc-style snippet plus the
trace). `line()`/`col()` return 0 when there is no span. Global initializer
frames are named `<init NAME>`.

Deep traces (a runaway recursion reaches 1 024 frames) keep the innermost
`TRACE_INNER_FRAMES` (24) and outermost `TRACE_OUTER_FRAMES` (8) frames; one
marker frame between them (`TraceFrame::is_omission()`: empty `path`, line
0, `function` = `"... 992 frames omitted ..."`) stands for the rest and
renders as that text alone.

Script faults abort only the current top-level call; instance globals keep
the values they had at the time of the fault, and the instance remains
usable. Malformed source never panics the compiler, and no script can panic,
overflow the native stack or hang the VM.

---

## 9. Hot reload

```rust
let new_module = Rc::new(compile(&new_source, path, &registry)?); // keep the old module on error
for slot in instances_of_this_script {
    let (migrated, report) = slot.instance.migrate(Rc::clone(&new_module), &mut vm, &mut ctx)?;
    slot.instance = migrated;
    log_dropped(&report.removed, &report.reset);
}
```

`Instance::migrate(&self, new_module, vm, ctx)` builds a new instance of the
new module for the same `self` entity and carries state over:

1. A global is **preserved** if the old and the new module both declare it as
   a `var` with the **same name and identical type**. Its current value is
   copied (arrays and maps are deep-copied, so the old and new instance share
   no mutable state). This includes exported variables: values edited in the
   editor survive a reload even if the default in the source changed.
1. A `var` whose type changed **compatibly** is **migrated** (`migrated`):
   a struct with the same name keeps every field that still exists with a
   compatible type (recursively), new fields take their defaults and removed
   fields are dropped; an enum keeps its variant if a variant of that name
   still exists with the same number of payload values; arrays and maps of
   such values are migrated element by element; `int` widens to `float`.
   `notes` describe what changed, **one note per global**, each change
   listed once per type however many array elements or map entries it
   affected (``"`party`: `Stats.armor` was added; `Stats.old` was removed"``,
   ``"`stats`: `Stats.name` was reset (its type changed to `[int]`)"``).
   Values that cannot be migrated are reset; in an array or map only the
   elements that cannot be migrated (for example values of a removed enum
   variant) take the default, the others are kept. Migration converts each
   distinct shared value once, so deeply shared struct graphs migrate in
   time proportional to their distinct parts.
2. Every other global of the new module is initialized as in
   `init_globals`, in declaration order, **after** the preserved values are in
   place, so new initializers can read preserved state. This covers:
   * `added` — globals that did not exist before;
   * `reset` — globals whose type changed, or that are `let` in either
     version (constants always take their new value).
3. Old globals that no longer exist are dropped (`removed`).
4. No hooks are called; the engine decides whether to call `on_start` again.
5. The old instance's coroutines are **not** carried over: their saved
   frames point into the old code. `stopped_coroutines` counts them (and a
   note says so); the Ember runtime logs a warning.

```rust
pub struct MigrationReport {
    pub preserved: Vec<String>,
    pub reset: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub migrated: Vec<String>,
    pub notes: Vec<String>,
    pub stopped_coroutines: usize,
}
```

When an imported module changes, every module that depends on it (see
`Module::dependencies`) must be recompiled and its instances migrated; the
Ember runtime does this in `ScriptRuntime::hot_reload` and
`Simulation::reload_changed_scripts`.

If a re-run initializer faults, `migrate` returns the `RuntimeError` and the
old instance is untouched. The new module must be compiled against a registry
with the same hook declarations if the engine keeps using previously resolved
`HookId`s.

---

## 10. Debugging

A host attaches a `Debugger` to a `Vm` to get line breakpoints, stepping,
pause requests and pause-on-error, and inspects paused calls (call stack,
locals, globals, watch expressions). The VM never blocks: a call that stops
**returns** `CallOutcome::Paused` with its registers and frames parked in
the `Vm`; the host keeps running (drawing its UI, answering requests) and
later continues the call with `Instance::resume`.

```rust
impl Vm {
    pub fn set_debugger(&mut self, debugger: Option<Debugger>);
    pub fn debugger(&self) -> Option<&Debugger>;
    pub fn debugger_mut(&mut self) -> Option<&mut Debugger>;
    pub fn is_paused(&self) -> bool;
    pub fn pause_reason(&self) -> Option<&PauseReason>; // Breakpoint | Step | Requested | Error(RuntimeError)
    pub fn abandon_paused(&mut self) -> bool;           // drop the parked call (e.g. play mode stopped)
    pub fn is_awaiting_call(&self) -> bool;             // paused at a handle call, waiting for its result
}

impl Debugger {
    pub fn new() -> Self;
    pub fn set_breakpoints(&mut self, path: &str, lines: impl IntoIterator<Item = u32>)
        -> Result<(), BreakpointError>;                 // replaces that file's set; empty clears
    pub fn clear_breakpoints(&mut self);
    pub fn has_breakpoint(&self, path: &str, line: u32) -> bool;
    pub fn set_pause_on_error(&mut self, on: bool);
    pub fn request_pause(&mut self);                    // stop at the next line any call executes
    pub fn cancel_step(&mut self);
    pub fn is_stepping(&self) -> bool;
    pub fn for_nested_call(&self) -> Debugger;          // for a handle call's own VM
}

pub const PAUSED_IN_CALL: &str;                         // host error: the handle call paused

impl<C> Module<C> {
    pub fn breakable_lines(&self, path: &str) -> BTreeSet<u32>; // lines of `path` a breakpoint can stop at
}

pub enum CallOutcome<T> { Done(T), Paused }
pub enum Resume { Continue, StepInto, StepOver, StepOut, Skip }

impl<C> Instance<C> {
    pub fn call_hook_debuggable(&mut self, vm: &mut Vm, hook: HookId, args: &[Value], ctx: &mut C)
        -> Result<CallOutcome<Value>, RuntimeError>;
    pub fn deliver_message_debuggable(&mut self, vm: &mut Vm, msg: &Message, ctx: &mut C)
        -> Result<CallOutcome<Delivery>, RuntimeError>;
    pub fn resume(&mut self, vm: &mut Vm, ctx: &mut C, how: Resume)
        -> Result<CallOutcome<Value>, RuntimeError>;
    pub fn resume_with_result(&mut self, vm: &mut Vm, ctx: &mut C, how: Resume,
        result: Result<Value, String>) -> Result<CallOutcome<Value>, RuntimeError>;
    pub fn is_paused(&self, vm: &Vm) -> bool;
    pub fn paused_stack(&self, vm: &Vm) -> Vec<StackFrame>;      // innermost first: {function, path, line, col}
    pub fn paused_locals(&self, vm: &Vm, frame: usize) -> Option<Vec<Variable>>; // {name, ty, value}
    pub fn debug_globals(&self) -> Vec<Variable>;                 // `self` first, then the script's globals
    pub fn eval_watch(&self, vm: &Vm, frame: Option<usize>, expr: &str) -> Result<Value, String>;
    pub fn eval_watch_with(&self, vm: &Vm, frame: Option<usize>, expr: &str,
        property: &mut dyn FnMut(&Value, &str) -> Option<Result<Value, String>>)
        -> Result<Value, String>;                                 // host properties too
}

impl<C> HostRegistry<C> {
    pub fn read_property(&self, ctx: &mut C, receiver: &Value, name: &str)
        -> Option<Result<Value, String>>;                         // calls the getter
}
```

* **Where calls can pause.** Only `*_debuggable` calls (and `resume`) can
  stop. Ordinary calls (`call_hook`, `deliver_message`, `init_globals`,
  `migrate`, ...) always run to completion, as does every call made while
  another call is paused: a host may keep calling into the VM (other
  instances) and those calls simply ignore breakpoints. One call can be paused per `Vm`.
* **Breakpoints** are `(module path, 1-based line)` pairs, matched against
  the path of the module a function was compiled from, so breakpoints in
  imported modules work. A breakpoint fires when execution *enters* a line
  (its first instruction executed after an instruction of another line,
  so a loop body's lines fire on every iteration). Lines without code (comments,
  closing braces, declarations) and global initializers never fire;
  `Module::breakable_lines` lists the lines that can, so a host can snap a
  breakpoint to the next line with code. At most `MAX_BREAKPOINT_FILES` files and
  `MAX_BREAKPOINTS_PER_FILE` lines per file (`BreakpointError` otherwise);
  line 0 is rejected.
* **Stepping** (`Resume`) is relative to the paused frame: `StepOver` stops
  at the next line of this function or a caller (calls run through),
  `StepInto` at the next line executed anywhere, `StepOut` at the next line
  of a caller. A `StepOver` or `StepInto` that runs past the end of the
  top-level call stays pending and stops at the first line of the next
  debuggable call on the VM (the next script line executed); a `StepOut`
  past the end of the top-level call has no script caller and ends like
  `Continue`. A breakpoint hit while stepping reports `PauseReason::Breakpoint`.
  Any pause ends the pending step, and stepping from an error pause (which
  fails the call) leaves no step behind.
* **Skipping a breakpoint.** `Resume::Skip` goes on as if the breakpoint
  had not been there: the step (or pause request) pending when it hit stays
  pending, and when that step would have stopped on the same line the call
  stays paused, now with `PauseReason::Step`. Hosts implement conditional
  breakpoints, hit counts and logpoints with it (evaluate on
  `PauseReason::Breakpoint`, then `Skip`). For any other pause it is
  `Continue`.
* **Pause on error.** With `set_pause_on_error(true)` a runtime fault
  (including budget and memory faults) pauses *before* the frames are
  unwound, with `PauseReason::Error(err)`, so the faulting frame's locals
  can be inspected. Resuming such a call (any `Resume`) returns the
  `RuntimeError` exactly as an undebugged call would have. It also pauses
  right *after* a `send` whose target is the null entity
  (`INVALID_ENTITY`: an unset `entity` variable), with
  `PauseReason::Warning(err)` (`err.message` is `UNSET_TARGET_WARNING`);
  resuming such a pause continues the call normally.
* **Handle calls.** A function called through a script handle runs on
  the host's other `Vm` (§3.7), and the debugger follows it there. In a
  debuggable call with an armed debugger the host gets `call.debugger`
  for `ScriptOp::Call`; it runs the target with `call_debuggable` on its
  own VM, whose debugger is `debugger.for_nested_call()` (the
  breakpoints, pause-on-error, and a pending Step Into or pause request;
  Step Over and Out stay with the caller). When that call pauses, the
  host keeps it (instance, VM and all) and returns
  `Err(PAUSED_IN_CALL.to_string())`: the calling call then pauses at the
  handle call (`PauseReason::Step`, `Vm::is_awaiting_call()`) and its
  stack shows the calling line. The host resumes the innermost call
  first; once it finishes it continues the caller with
  `resume_with_result(how, result)`: `Ok(value)` is the handle call's
  result, `Err(message)` fails the call at the handle call (as a plain
  call's error would). `how` is how the inner call was resumed: a step
  (Into, Over or Out) that ran past its end stops at the caller's next
  line, so Step Out returns to the calling line; `Continue` runs on;
  `Skip` keeps the caller's own pending step. `resume` refuses a call that
  waits for a result, and `resume_with_result` one that does not. A host
  shows the two stacks as one (the inner frames first). Native code and
  plain calls never get a debugger, so they are unchanged. The Ember
  runtime nests this for handle calls inside handle calls.
* **Budgets.** The instruction budget of a top-level call is kept across a
  pause: time spent paused is not charged, and a resumed call continues
  with what it had left.
* **Inspection.** `paused_locals(frame)` lists the parameters and locals in
  scope at the paused instruction of frame `frame` (0 = innermost), in
  declaration order (inner variables shadow outer ones of the same name
  later in the list). `Variable::tree()` / `VarNode::build` turn a value
  into a bounded tree for display (`MAX_VAR_DEPTH`, `MAX_VAR_CHILDREN`,
  values summarised to `MAX_VALUE_TEXT` characters).
* **Watch expressions** (`eval_watch`, at most `MAX_WATCH_LEN` characters)
  are Spark expressions evaluated without running script code
  (`spark::watch`), read by the language's lexer so literals match a
  script exactly (`0xFF`, `.5`, escapes, `f"{x:.2}"`): literals, locals,
  globals and `self`, the script's constants (the module keeps them for
  watches although uses are inlined) and enum variants (`State.Idle`,
  `State.Hit(2.0)`), fields, `.x/.y/.z/.w`, `.0`/`.1` (enum payloads),
  `[index]`, `.len` (with or without `()`; characters for strings), every
  operator with the language's precedence and semantics (`and`/`or`
  short-circuit), the pure builtin methods (`length()`, `dot()`,
  `contains()`, `get()`, `has()`, `join()`, `sorted_indices()`,
  `to_upper()`, ...), the pure
  `math`/`vec2`/`vec3`/`quat` functions and constants, and
  `int()`/`float()`/`str()`/`vec2()`/`vec3()`/`quat()`. Not supported:
  array, map and struct literals, and names from imported modules. Script
  functions, host functions and methods, and the builtins
  `Builtin::is_pure` rejects (`push`, `pop`, `clear`, `sort`, `reverse`,
  `math.random`, ...)
  are refused with a message saying what watches support. Host **properties** (`other.name`,
  `self.position`) are read by `eval_watch_with(vm, frame, expr, reader)`;
  a handle is its entity at run time, so the reader also answers `h.health`
  (Ember looks for a `pub`/`export` variable among the entity's scripts and
  names them when several have one, and `h.entity` is the entity);
  `HostRegistry::read_property(ctx, receiver, name)` is the reader a host
  passes when its property getters only read (Ember's do). With
  `frame: None` only globals are visible.
* **Zero cost when detached.** The interpreter is compiled twice; the copy
  with line checks (breakpoints, steps) runs a debuggable call only when a
  step or pause request is pending or one of the files its module was
  compiled from (the script and its imports) has breakpoints. Calls of
  other modules, calls without a debugger and calls with only
  pause-on-error run the normal copy, which pauses at a fault by itself
  (the fault path is out of line, so the loop is unchanged); the only added
  work is one check per top-level call. Inside the checking copy a new line
  costs an integer set lookup (the file's breakpoint lines are looked up
  once per function entry, not per line). `cargo bench -p spark-lang`
  shows no difference.

The Ember runtime (`ScriptRuntime` / `Simulation`) builds on this: a
breakpoint in a hook stops the simulation's frame in the middle of that
hook, and the frame continues when the hook is resumed (see
`crates/ember-runtime/src/simulation.rs` and the `debug.*` RPC methods in
`docs/rpc.md`).

---

## 11. Complete example

```rust
use spark::{compile, HostRegistry, Instance, Type, Value, Vm};
use std::rc::Rc;

struct Ctx { positions: Vec<glam::Vec3>, log: Vec<String> }

let mut reg: HostRegistry<Ctx> = HostRegistry::new();
reg.function("game", "log", &[Type::Str], Type::Unit, |ctx: &mut Ctx, args| {
    ctx.log.push(args[0].to_string());
    Ok(Value::Unit)
})?;
reg.property(Type::Entity, "position", Type::Vec3,
    |ctx: &mut Ctx, args| Ok(Value::Vec3(ctx.positions[args[0].as_entity().unwrap_or(0) as usize])),
    |ctx: &mut Ctx, args| {
        let i = args[0].as_entity().unwrap_or(0) as usize;
        ctx.positions[i] = args[1].as_vec3().ok_or("expected vec3")?;
        Ok(Value::Unit)
    })?;
reg.method(Type::Entity, "jump", &[Type::Float], Type::Unit, |ctx: &mut Ctx, args| {
    let i = args[0].as_entity().unwrap_or(0) as usize;
    ctx.positions[i].y += args[1].as_float().unwrap_or(0.0) as f32;
    Ok(Value::Unit)
})?;
let hooks = reg.register_standard_hooks()?;

let source = r#"
export var speed = 2.0
fn on_update(dt: float) {
    self.position.x += speed * dt
    if self.position.x > 1.0 { self.jump(0.5) }
    game.log("x = " + str(self.position.x))
}
"#;
let module = Rc::new(compile(source, "mover.spark", &reg).map_err(|d| spark::render_all(&d, source, "mover.spark"))?);

let mut vm = Vm::new();
let mut ctx = Ctx { positions: vec![glam::Vec3::ZERO; 2], log: vec![] };
let mut inst = Instance::new(Rc::clone(&module), 1);
inst.init_globals(&mut vm, &mut ctx)?;
inst.set_export("speed", Value::Float(4.0))?;
if inst.has_hook_id(hooks.on_update) {
    inst.call_hook_id(&mut vm, hooks.on_update, &[Value::Float(0.5)], &mut ctx)?;
}
assert_eq!(ctx.positions[1], glam::Vec3::new(2.0, 0.5, 0.0));
```
