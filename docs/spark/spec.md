# Spark Language Reference

Spark is the scripting language of the Ember engine. It is a small, statically
typed, newline-terminated language built for gameplay code: vectors,
quaternions and entity handles are first-class value types, lifecycle hooks
are plain functions, and the host engine exposes its API through statically
typed bindings that compile to direct indexed calls.

This document is the normative reference for the language as implemented by
the `spark-lang` crate (`crates/spark`, library name `spark`). The host
binding ABI is described separately in [`abi.md`](abi.md).

```spark
// A complete Spark script.
export var speed: float = 5.0        // editable in the editor, saved per entity
export var target: entity            // defaults to the invalid entity
var timer = 0.0                      // per-instance state
let GRAVITY = 9.81                   // immutable

fn on_start() { print("spawned " + self.name) }

fn on_update(dt: float) {
    var dir = vec3(0, 0, 0)
    if input.key_down("W") { dir.z -= 1.0 } else if input.key_down("S") { dir.z += 1.0 }
    self.position += dir.normalized() * speed * dt
    timer += dt
    while timer > 1.0 { timer -= 1.0 }
    self.rotation = self.rotation * quat.from_euler(0.0, dt, 0.0)
}

fn on_collision(other: entity) {
    if other.has_tag("enemy") { world.destroy(self) }
}
```

---

## 1. Design and execution model

### 1.1 Pipeline

```
source ──lexer──▶ tokens ──parser──▶ AST (spans) ──type checker──▶ typed IR
       ──code generator──▶ register bytecode (Module) ──VM──▶ execution
```

* The **lexer** and **parser** recover from errors and report every syntax
  error in one pass.
* The **type checker** resolves every name (locals, globals, script
  functions, builtins and host bindings) and every operator to a
  type-specialized operation, inserts implicit `int → float` widenings, and
  reports every type error it can find.
* The **code generator** emits *type-specialized* register bytecode:
  `AddInt`, `AddFloat`, `MulVec3Float`, `MulQuatVec3`, `LtFloat`, ... Small
  integer and float constants used as the right operand of arithmetic and
  comparisons are encoded directly in the instruction (`AddIntImm`,
  `LtIntImm`, `MulFloatK`, ...), so `i + 1` or `x * 0.5` is a single
  instruction. Integer `for` loops compile to a fused increment-compare-branch
  instruction. Every instruction is 8 bytes. Host calls compile to an index into the module's
  import table — there is no name lookup at run time.
* The **VM** executes bytecode on a single contiguous register stack using
  register windows: a call's arguments are evaluated into consecutive
  registers at the top of the caller's frame and the callee's frame simply
  starts there, so calls copy nothing and allocate nothing. Script calls never
  recurse on the native stack, so unbounded script recursion produces a clean
  runtime error instead of a crash.

### 1.2 Why a typed register VM with reference counting

* **Register bytecode over a stack machine** — fewer instructions per
  expression (`a + b` is one `AddFloat dst, a, b` instead of
  push/push/add/pop) and locals live directly in registers.
* **Static types over dynamic dispatch** — because every operand's type is
  known at compile time, the hot loop never inspects a value to decide what
  `+` means. Type errors are caught before a script ever runs, which matters
  in an editor where scripts are hot reloaded constantly.
* **Why not NaN-boxing** — NaN-boxing packs every value into 64 bits.
  Spark's most common gameplay values, `vec3` (12 bytes) and `quat`
  (16 bytes), do not fit and would have to be heap-boxed, turning every vector
  operation into an allocation. Spark instead uses a 32-byte tagged `Value`
  in which numbers, vectors, quaternions and entity handles are stored
  **inline**; vector math never allocates.
* **Why not a JIT** — a JIT (e.g. Cranelift) adds a large amount of complexity,
  is unavailable on some platforms (iOS, consoles, hardened runtimes forbid
  writable+executable memory), and makes hot reload and debugging harder.
  Typed register bytecode captures most of the achievable speed for gameplay
  scripts, which are dominated by host calls and vector math.
* **Zero-GC memory** — only `str` and arrays live on the heap, and they are
  reference counted (`Rc<str>`, `Rc<RefCell<Vec<Value>>>`). Memory is freed
  deterministically the moment the last reference disappears, so there are
  no collection pauses and no frame-time spikes. Reference cycles — the
  classic weakness of reference counting — cannot occur: an array of type
  `[T]` can only contain values of the strictly smaller type `T`, so no array
  can ever (directly or indirectly) contain itself. Function frames that may
  hold heap values are cleared when they return, so the VM never keeps
  garbage alive between calls.

---

## 2. Lexical structure

Source text is UTF-8. Identifiers and keywords are ASCII; string literals and
comments may contain any Unicode text.

### 2.1 Whitespace, newlines and statement termination

* Spaces, tabs and carriage returns are insignificant.
* A **newline terminates a statement**. `;` may be used instead (or in
  addition) to put several statements on one line.
* Newlines are **ignored inside `(...)` and `[...]`**, so argument lists,
  parameter lists and array literals may span lines.
* Newlines are also ignored **after a binary operator** (`+`, `and`, `==`,
  ...), after `=` and compound assignment operators, and before the `{` of a
  function body, `if`, `while` or `for` (Allman style braces are allowed).
* `else` may start a new line after the closing `}` of an `if` block.
* A line may **not** start with a binary operator or `.` to continue the
  previous line.

### 2.2 Comments

```
// line comment (to the end of the line)
/* block comment, /* which may nest */ and span lines */
```

An unterminated block comment is an error.

### 2.3 Identifiers and keywords

```
ident = (ASCII letter | "_") { ASCII letter | ASCII digit | "_" } ;
```

Keywords (reserved, cannot be used as names):

```
fn let var export if else while for in return break continue
true false and or not self
```

Type names (`int`, `float`, `bool`, `str`, `vec2`, `vec3`, `quat`, `entity`,
`unit`) are not keywords; they are resolved by context.

### 2.4 Literals

| Literal | Examples | Notes |
|---|---|---|
| integer | `0`, `42`, `1_000_000`, `0xFF`, `0b1010` | `_` separators allowed; must fit in `i64` (`-9223372036854775808` is allowed) |
| float | `1.5`, `1.`, `.5`, `1e3`, `2.5E-3`, `1_000.25` | 64-bit IEEE-754 |
| string | `"hi\n"` | escapes: `\n \t \r \0 \\ \" \'`, `\u{1F600}` (1–6 hex digits) |
| bool | `true`, `false` | |

Lexing details:

* `1..10` is the integer `1`, `..`, `10` (a range), not a float.
* `1.x` is the integer `1` followed by `.x`; floats need a digit or a
  non-identifier character after the dot (`1.`, `1.0`).
* An exponent requires digits: `1e3` is a float, `1e` is `1` followed by an
  error.
* Identifier characters directly after a number (`12abc`) are an error.
* A string literal may not contain a raw newline; an unterminated string is an
  error. Unknown escapes are errors.

### 2.5 Operators and punctuation

```
+  -  *  /  %  =  ==  !=  <  <=  >  >=  +=  -=  *=  /=  %=
(  )  {  }  [  ]  ,  .  ..  :  ;  ->
```

`&&`, `||` and `!` are rejected with a hint to use `and`, `or` and `not`.

---

## 3. Grammar

EBNF. `NL` is a newline token, `term` a statement terminator.

```ebnf
program      = { NL | ";" | item } EOF ;
item         = fn_decl | global_decl ;

global_decl  = [ "export" ] ( "var" | "let" ) ident [ ":" type ] [ "=" expr ] term ;
fn_decl      = "fn" ident "(" [ param { "," param } [ "," ] ] ")"
               [ "->" type ] block ;
param        = ident ":" type ;
type         = ident                    (* int float bool str vec2 vec3 quat entity unit *)
             | "[" type "]" ;

block        = "{" { NL | ";" | stmt } "}" ;
stmt         = local_decl | if_stmt | while_stmt | for_stmt | block
             | ( "return" [ expr ] | "break" | "continue"
               | expr [ assign_op expr ] ) term ;
local_decl   = ( "var" | "let" ) ident [ ":" type ] [ "=" expr ] term ;
assign_op    = "=" | "+=" | "-=" | "*=" | "/=" | "%=" ;
if_stmt      = "if" expr block { "else" "if" expr block } [ "else" block ] ;
while_stmt   = "while" expr block ;
for_stmt     = "for" ident "in" expr [ ".." expr ] block ;
term         = NL | ";" | (* before "}" *) | (* before EOF *) ;

expr         = or_expr ;
or_expr      = and_expr { "or" and_expr } ;
and_expr     = not_expr { "and" not_expr } ;
not_expr     = "not" not_expr | cmp_expr ;
cmp_expr     = add_expr [ cmp_op add_expr ] ;          (* not chainable *)
cmp_op       = "==" | "!=" | "<" | "<=" | ">" | ">=" ;
add_expr     = mul_expr { ( "+" | "-" ) mul_expr } ;
mul_expr     = unary_expr { ( "*" | "/" | "%" ) unary_expr } ;
unary_expr   = "-" unary_expr | postfix_expr ;
postfix_expr = primary { "." ident [ call_args ] | "[" expr "]" } ;
primary      = int | float | string | "true" | "false" | "self"
             | ident [ call_args ]
             | "(" expr ")"
             | "[" [ expr { "," expr } [ "," ] ] "]" ;
call_args    = "(" [ expr { "," expr } [ "," ] ] ")" ;
```

### 3.1 Operator precedence (lowest to highest)

| Level | Operators | Associativity |
|---|---|---|
| 1 | `or` | left |
| 2 | `and` | left |
| 3 | `not` (prefix) | — |
| 4 | `== != < <= > >=` | none (chaining is an error) |
| 5 | `+ -` | left |
| 6 | `* / %` | left |
| 7 | `-` (prefix) | — |
| 8 | `.field`, `.method(...)`, `[index]`, `f(...)` | left |

`not a == b` means `not (a == b)`. `a < b < c` is an error; write
`a < b and b < c`.

Only named functions are callable: `f(x)`, `v.method(x)`, `module.fn(x)`.
Assignment is a statement, not an expression.

---

## 4. Types

| Type | Kind | Representation | Default value |
|---|---|---|---|
| `int` | value | 64-bit signed integer | `0` |
| `float` | value | 64-bit IEEE-754 float | `0.0` |
| `bool` | value | | `false` |
| `vec2` | value | 2 × `f32` (`glam::Vec2`) | `vec2(0, 0)` |
| `vec3` | value | 3 × `f32` (`glam::Vec3`) | `vec3(0, 0, 0)` |
| `quat` | value | 4 × `f32` (`glam::Quat`) | identity `quat(0, 0, 0, 1)` |
| `entity` | value | opaque 64-bit handle | the invalid entity (`0`) |
| `str` | reference (immutable) | `Rc<str>` | `""` |
| `[T]` | reference (mutable) | `Rc<RefCell<Vec<Value>>>` | a new empty array |
| `unit` | — | no value; return type of procedures | — |

* **Value types** are copied on assignment: `var b = a; b.x = 1` does not
  change `a`.
* **Arrays have reference semantics**: `let b = a; b.push(1)` modifies the
  array `a` refers to. `let` makes the *binding* immutable, not the array.
* **Strings** are immutable; `+` creates a new string.
* Vector and quaternion components are `f32`. Reading a component yields a
  `float` (widened exactly); writing narrows the `float` to `f32`.
* `unit` cannot be the type of a variable, parameter or array element.
* `[[T]]` (arrays of arrays) are allowed.
* The coordinate convention of the `vec3` helpers is right-handed, Y-up,
  with **-Z forward**.

### 4.1 Type inference and annotations

* Local and global variables may omit their type when they have an
  initializer: `let x = 1.0` is a `float`.
* Function parameters must be annotated. A missing return type means `unit`.
* An empty array literal needs an expected type from context:
  `var a: [int] = []`.
* An array literal's element type is the type of its elements; if all
  elements are numeric and at least one is a `float`, the array is `[float]`
  (`[1, 2.5]` is `[float]`).

### 4.2 Conversions

Implicit conversions — **only `int → float`**, and only in these places:

* where a `float` is expected: variable initializers/assignments of a
  `float` variable, `float` parameters (script, builtin and host), `return`
  in a `-> float` function, elements of a `[float]` literal;
* in mixed arithmetic and comparisons (`1 + 2.5`, `i < 0.5`), where the
  `int` operand is widened;
* scalar operands of vector operations (`v * 2`).

Integer arithmetic is performed before widening: `let x: float = 7 / 2`
is `3.0`. There is **no implicit `float → int`** and no implicit conversion
between array types (`[int]` is not a `[float]`).

Explicit conversions:

| Call | From | Semantics |
|---|---|---|
| `int(x)` | `int` | identity |
| | `float` | truncation toward zero, saturating at `i64` bounds; NaN → `0` |
| | `bool` | `true` → `1`, `false` → `0` |
| | `str` | parses a decimal integer (surrounding whitespace allowed); runtime error if invalid |
| `float(x)` | `int`, `float`, `bool` | numeric conversion (`true` → `1.0`) |
| | `str` | parses a float (`"2.5"`, `"1e3"`, `"inf"`, ...); runtime error if invalid |
| `str(x)` | any value type except `unit` | formats the value as `print` shows it |

Formatting used by `str()` and `print`: integers in decimal; floats with at
least one fractional digit (`1.0`, `0.1`, `inf`, `NaN`); `vec3(1.0, 2.0, 3.0)`;
`quat(x, y, z, w)`; `entity(42)`; arrays as `[1, 2]` with strings quoted
inside arrays (`["a"]`).

---

## 5. Declarations and scope

### 5.1 Globals (per-instance state)

```spark
export var speed: float = 5.0    // exported: shown and edited in the editor
var timer = 0.0                  // mutable per-instance state
let GRAVITY = 9.81               // immutable
```

* Globals belong to a script **instance**: every entity running the script
  has its own copy.
* `let` globals must be initialized and cannot be assigned.
* `var` globals without an initializer need a type and start at the type's
  default value.
* Initializers run in declaration order when the instance is initialized and
  may only refer to globals declared **before** them. They may call script
  functions, builtins and host functions, and may use `self`.
* Initializers that are constant expressions (literals, arithmetic on
  constants, `vec2/vec3/quat` constructors, pure builtins such as
  `math.pi()`) are folded at compile time.
* A `let` global whose initializer folds to a constant (any type except an
  array) is a **compile-time constant**: every use is replaced by its value,
  so `let W = 64` costs nothing in a hot loop, `i + W` compiles to an
  immediate operand and `W * W` folds to `4096`. The global still exists
  (hosts and tools can read it). Arithmetic on constants is folded the same
  way inside function bodies; operations that would fault (integer division
  by zero) are left to fail at run time.
* `export var` declares an editor-visible variable. Exported variables must
  be `var` (not `let`), must have one of the types `bool`, `int`, `float`,
  `str`, `vec2`, `vec3`, `quat`, `entity`, and their initializer (if any) must
  be a constant expression — the editor shows the default before the script
  runs.

### 5.2 Locals

```spark
let a = 1          // immutable
var b = 2.0        // mutable
var c: [int]       // default value (a new empty array)
```

* `let` locals must be initialized. `var` locals without an initializer need
  a type annotation and start at the type's default.
* A local is visible from its declaration to the end of its block. The
  initializer is checked before the variable is in scope, so `let x = x + 1`
  refers to an outer `x`.
* Redeclaring a name in the **same** block is an error; shadowing a name from
  an enclosing block (or a global) is allowed.
* Function parameters and `for` loop variables are immutable.

### 5.3 Functions

* Functions are declared at the top level and may be called before their
  declaration; recursion and mutual recursion are allowed.
* A function with a non-`unit` return type must return a value on every
  path. The analysis is conservative: `if` without `else` and `for` loops do
  not count; `while true { ... }` without a `break` counts as never finishing.
* Script functions may not reuse the name of a builtin function (`print`,
  `vec2`, `vec3`, `quat`, `int`, `float`, `str`, `assert`), a host global
  function, another script function, or a global variable.

### 5.4 Reserved names

The names of modules — the builtin modules `math`, `vec2`, `vec3`, `quat` and
every module registered by the host (e.g. `input`, `world`) — cannot be used
as variable or parameter names.

---

## 6. Expressions

Evaluation order is left to right. Operands are always fully evaluated
except for the right operand of `and`/`or`.

### 6.1 Arithmetic

| Left | Op | Right | Result | Notes |
|---|---|---|---|---|
| `int` | `+ - * / %` | `int` | `int` | wrapping two's-complement on overflow; `/` truncates toward zero; `%` has the sign of the dividend; `/` or `%` by zero is a **runtime error**; `i64::MIN / -1` wraps |
| numeric | `+ - * / %` | numeric | `float` | if either side is `float`; IEEE-754 (`1.0 / 0.0` is `inf`, `0.0 / 0.0` is `NaN`) |
| `vec2`/`vec3` | `+ - * /` | same | same | component-wise |
| `vec2`/`vec3` | `* /` | numeric | same | scale |
| numeric | `*` | `vec2`/`vec3` | vector | scale |
| `quat` | `*` | `quat` | `quat` | composition (`a * b` applies `b` first) |
| `quat` | `*` | `vec3` | `vec3` | rotates the vector |
| `str` | `+` | `str` | `str` | concatenation (`"a" + 1` is an error; use `str(1)`) |
| | `-` (prefix) | `int`, `float`, `vec2`, `vec3` | same | `int` negation wraps |

### 6.2 Comparison and logic

* `< <= > >=` — `int` with `int`, or numeric with numeric (widened to
  `float`). Result `bool`.
* `== !=` — `int`, numeric mixes (widened), and equal types among `bool`,
  `str`, `vec2`, `vec3`, `quat`, `entity`. Floats follow IEEE-754
  (`NaN != NaN`, `-0.0 == 0.0`); vectors and quaternions compare
  component-wise exactly. Arrays cannot be compared.
* `and`, `or`, `not` — `bool` only. `and`/`or` short-circuit.

### 6.3 Member access and calls

* `v.x`, `v.y`, `v.z`, `q.w` — components of `vec2` (`x y`), `vec3`
  (`x y z`) and `quat` (`x y z w`).
* `e.position` — a host property (see `abi.md`).
* `v.length()`, `a.push(x)`, `e.apply_force(f)` — builtin or host methods.
* `math.sin(x)`, `input.key_down("W")` — module functions.
* `f(x)` — script function, builtin function or host global function.
* `a[i]` — array element; `i` must be an `int`; out-of-range indices
  (including negative ones) are runtime errors.

---

## 7. Statements

### 7.1 Assignment

```spark
x = 1
x += 2          // also -= *= /= %=
v.x = 1.0       // component of a local/global vector
a[i] = 3
a[i].y += 1.0   // component of an array element
self.position += dir * speed * dt         // host property
self.position.y += 1                      // component of a host property
```

Assignable places: mutable locals and globals, array elements, writable host
properties and the components of any of these that hold a `vec2`, `vec3` or
`quat`. The right-hand side is converted to the place's type
(`int → float` only).

**Evaluation order.** For a plain assignment to a *component*
(`v.x = e`, `a[i].y = e`, `self.position.x = e`), the right-hand side `e` is
evaluated **first**; then the containing value is read, the component is
replaced and the container is written back. Side effects of `e` on the
container (for example a function that reassigns `v` or moves the entity)
are therefore preserved. For other plain assignments the place's
sub-expressions (array and index, property receiver) are evaluated before
`e`.

A compound assignment `p op= e` is `p = p op e` where `p`'s sub-expressions
are evaluated **once**. For a component of a host property
(`self.position.y += 1`) this compiles to exactly one getter call, a local
update, and one setter call. The place is read before `e` is evaluated. The
result type of `p op e` must equal the type of `p` (`i += 1.5` on an `int` is
an error).

### 7.2 Control flow

```spark
if cond { } else if other { } else { }
while cond { }
for i in 0..10 { }       // int range, end exclusive
for item in array { }    // array elements
break                    // leaves the innermost loop
continue                 // next iteration of the innermost loop
return expr              // or `return` in a unit function
{ }                      // nested block with its own scope
```

* Conditions must be `bool`.
* `for i in a..b`: `a` and `b` are `int`s evaluated once, before the loop;
  the loop runs for `a, a+1, ..., b-1` (no iterations if `a >= b`). The
  loop variable is a new immutable binding.
* `for x in arr`: iterates by index; the length is re-checked on every
  iteration, so elements pushed during the loop are visited and removed ones
  are not. The loop variable is an immutable copy of the element (for arrays
  of arrays it refers to the same inner array).
* In a `unit` function, `return g()` is allowed when `g()` also returns
  `unit`: the call is evaluated and the function returns.
* Code after `return`, `break` or `continue` in the same block produces an
  "unreachable code" warning.
* An expression statement that has no effect (not a call) produces an
  "unused expression result" warning.

---

## 8. Lifecycle hooks

Hooks are ordinary top-level functions whose names the host declares, with
fixed signatures. They are optional. The engine declares:

| Hook | Called |
|---|---|
| `fn on_start()` | once, after the instance is created and initialized |
| `fn on_update(dt: float)` | every frame; `dt` in seconds |
| `fn on_fixed_update(dt: float)` | every fixed physics step |
| `fn on_collision(other: entity)` | when a collision with `other` begins |
| `fn on_collision_end(other: entity)` | when that collision ends |
| `fn on_destroy()` | before the entity is destroyed |

If a script defines a function with a hook's name, its parameter types must
match exactly and it must return `unit`; otherwise compilation fails with
`invalid signature for hook ...`. Hooks may also be called from script code
like any other function.

`self` is an implicit `entity` bound to the entity the instance belongs to.
It cannot be assigned.

---

## 9. Builtins reference

### 9.1 Free functions

| Function | Signature |
|---|---|
| `print(a, b, ...)` | any number of non-`unit` values; joined with spaces and sent to the host's log sink |
| `vec2(x, y)` | `(float, float) -> vec2` |
| `vec3(x, y, z)` | `(float, float, float) -> vec3` |
| `quat(x, y, z, w)` | `(float, float, float, float) -> quat` (raw components) |
| `int(x)`, `float(x)`, `str(x)` | conversions (§4.2) |
| `assert(cond)` / `assert(cond, msg)` | runtime error `assertion failed[: msg]` if `cond` is false |

### 9.2 `math`

All angles are in radians.

| Function | Signature / semantics |
|---|---|
| `sin cos tan asin acos atan sqrt exp ln log10 floor ceil round` | `(float) -> float`; `round` rounds half away from zero; `floor/ceil/round` return `float` |
| `atan2(y, x)` | `(float, float) -> float` |
| `pow(base, exp)` | `(float, float) -> float` |
| `abs(x)` | `int -> int` (wrapping for `i64::MIN`) or `float -> float` |
| `sign(x)` | `int -> int` or `float -> float`; `-1`, `0` or `1` (`sign(0.0)` is `0.0`) |
| `min(a, b)`, `max(a, b)` | `int` if both are `int`, otherwise `float` |
| `clamp(x, lo, hi)` | `int` if all are `int`, otherwise `float`; returns `lo` if `x < lo`, `hi` if `x > hi`, else `x` |
| `lerp(a, b, t)` | `a + (b - a) * t` |
| `radians(deg)`, `degrees(rad)` | angle conversion |
| `pi()`, `tau()`, `e()`, `infinity()` | constants (folded at compile time) |
| `random()` | uniform `float` in `[0, 1)` |
| `random_range(a, b)` | `int`s: uniform in `[a, b)`, runtime error if `a >= b`; otherwise `float` in `[a, b)` |
| `seed(n)` | `(int) -> unit`; reseeds the generator |

The random generator is a deterministic xorshift64* owned by the VM (one
stream per `Vm`, shared by all instances it runs), seeded with a fixed default
seed; identical seeds give identical sequences on every platform.

### 9.3 `vec2` / `vec3` / `quat` modules

| Function | Result |
|---|---|
| `vec2.zero()`, `vec2.one()` | `vec2` constants |
| `vec3.zero()`, `vec3.one()` | `vec3` constants |
| `vec3.up()` `(0,1,0)`, `vec3.down()`, `vec3.right()` `(1,0,0)`, `vec3.left()`, `vec3.forward()` `(0,0,-1)`, `vec3.back()` `(0,0,1)` | direction constants |
| `quat.identity()` | identity rotation |
| `quat.from_euler(x, y, z)` | rotation from Euler angles (radians): pitch `x` about X, yaw `y` about Y, roll `z` about Z, applied in **YXZ** order (`Ry(y) * Rx(x) * Rz(z)`) |
| `quat.from_axis_angle(axis, angle)` | rotation of `angle` about `axis` (normalized internally; a zero axis gives identity) |
| `quat.look_rotation(forward, up)` | rotation that turns local `-Z` towards `forward` and local `+Y` towards `up` (a zero `forward` gives identity; if `up` is parallel to `forward` another up axis is chosen) |

### 9.4 Methods

| Receiver | Method | Result |
|---|---|---|
| `vec2`, `vec3` | `length()`, `length_squared()` | `float` |
| | `normalized()` | unit vector, or the zero vector if the length is zero |
| | `dot(o)` | `float` |
| | `distance(o)` | `float` |
| | `lerp(o, t)` | vector |
| `vec3` | `cross(o)` | `vec3` |
| `quat` | `normalized()` | unit quaternion (identity for a zero quaternion) |
| | `inverse()` | true inverse (conjugate / length²; identity for zero) |
| | `slerp(o, t)` | spherical interpolation along the shortest path (inputs normalized) |
| | `to_euler()` | `vec3(x, y, z)` in the same YXZ convention as `quat.from_euler` |
| | `rotate(v)` | `vec3`, same as `q * v` |
| `str` | `len()` | `int`, number of Unicode scalar values |
| | `contains(s)`, `starts_with(s)`, `ends_with(s)` | `bool` |
| | `to_upper()`, `to_lower()` | `str` |
| `[T]` | `len()` | `int` |
| | `push(x: T)` | appends |
| | `pop() -> T` | removes the last element; runtime error if empty |
| | `insert(i: int, x: T)` | `0 <= i <= len`, otherwise runtime error |
| | `remove(i: int) -> T` | `0 <= i < len`, otherwise runtime error |
| | `contains(x: T) -> bool` | equality as `==` |
| | `clear()` | removes all elements |
| `entity` | `valid()` | `false` only for the invalid entity handle (the host may override `valid` to check liveness) |

Hosts add further modules, functions, entity properties and methods (see
`abi.md`).

---

## 10. Runtime errors

A runtime fault aborts the current top-level call (hook, function or
initializer) and is reported to the host as a `RuntimeError` with the message,
the source location of the faulting instruction and a stack trace. Script
state modified before the fault is kept. Faults never crash the engine.

| Condition | Message |
|---|---|
| integer `/` or `%` by zero | `integer division by zero`, `integer remainder by zero` |
| array index out of range | `index 5 out of bounds for array of length 3` |
| `pop()` on an empty array | `pop from an empty array` |
| failed `int("x")` / `float("x")` | `cannot convert "x" to int` |
| `assert` failure | `assertion failed` / `assertion failed: <msg>` |
| empty integer random range | `math.random_range: empty range 5..5 (the end is exclusive)` |
| call depth limit | `stack overflow: maximum call depth of 1024 exceeded` |
| register stack limit | `stack overflow: register stack exhausted` |
| instruction budget | `instruction budget exceeded (10000000 instructions); the script may contain an infinite loop` |
| allocation budget | `memory limit exceeded: a single call may allocate at most 268435456 bytes` |
| `print` line too large | `print output too large (the limit is 16777216 bytes per call)` |
| string or array too large | `string too large (...)`, `array too large (...)` |
| host function error | `host function `world.destroy` failed: <host message>` |
| host returned a wrong type | `host function `x.y` returned a value of type `str` but is declared to return `int`` |

---

## 11. Limits

| Limit | Value |
|---|---|
| block/expression nesting depth and expression tree height | 128 |
| registers per function, constants per function (each pool) | 65 535 |
| functions, globals and distinct host bindings per module | 65 535 |
| array length | 16 777 216 elements |
| string length produced at run time | 16 MiB |
| diagnostics per compilation | 200 |
| source file size | 8 MiB |
| default instruction budget per top-level call | 10 000 000 (configurable) |
| default allocation budget per top-level call | 256 MiB (configurable) |
| buffered `print` output kept by the VM | 4 MiB (oldest lines dropped) |
| default maximum call depth | 1 024 (configurable) |

Exceeding a compile-time limit produces a diagnostic, never a crash.

**Cost accounting.** Every instruction costs one unit of the instruction
budget. Operations whose work grows with their input additionally cost one
unit per 64 bytes or elements touched: string concatenation, comparison of
strings, `len`, `contains`, `starts_with`, `ends_with`, `to_upper`,
`to_lower`, `int(str)`/`float(str)`, `str(x)`/`print` (by output size),
array `insert`, `remove`, `contains` and `clear`. Every string or array the
script creates (including array growth) is charged against the allocation
budget. Formatting (`str`, `print`) stops as soon as the result would exceed
the string limit, so it never builds an oversized string. Global initializers
run by one `init_globals` (or hot-reload migration) share a single budget.

---

## 12. Diagnostics

Every diagnostic has a severity (`error` or `warning`), a message, a source
span (byte range plus 1-based line and column, columns counted in Unicode
scalar values) and optional notes, and renders like rustc:

```
error: unknown variable `nope`
 --> scripts/player.spark:2:13
  |
2 |     let a = nope + 1
  |             ^^^^
```

Compilation reports **all** syntax errors (the parser recovers at statement
and item boundaries). If the file parses, it then reports all type errors;
expressions that fail to type-check are poisoned so that they do not cause
cascades of follow-up errors. Warnings never fail compilation.
