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
  `LtIntImm`, `MulFloatK`, `MulIntK`, `RemIntK`, `MulVec3FloatK`, ...), so
  `i + 1`, `i % 8` or `v * 0.5` is a single instruction. Builtins that
  compute from plain data alone (`math.sin`, `math.min`, `int(x)`,
  `v.length()`, `a.dot(b)`, `vec3(x, y, z)`, ...) are evaluated inline by
  the interpreter, with one- and two-argument calls reading their operands
  in place (`CallBuiltin1`, `CallBuiltin2`). Integer `for` loops compile to a fused increment-compare-branch
  instruction, and the scalar comparisons that decide an `if`, `while` or
  `match` arm compile to fused compare-and-branch instructions
  (`JumpUnlessLtInt`, `JumpUnlessGtFloatK`, ...); `and`, `or` and `not` in a
  condition become control flow, and `while` loops test their condition at
  the bottom (a function too long for 16-bit jump targets falls back to
  separate compare and jump instructions). `items[i].field` reads and
  writes the field inside the array element without copying the element;
  `arr.push(x)` as a statement and one-argument builtins (`len`,
  `math.sqrt`, ...) read their operands where they are instead of copying
  them into an argument window. Every instruction is 8 bytes. Host calls
  compile to an index into the module's import table — there is no name
  lookup at run time.
* The **VM** executes bytecode on a single contiguous register stack using
  register windows: a call's arguments are evaluated into consecutive
  registers at the top of the caller's frame and the callee's frame simply
  starts there, so calls copy nothing and allocate nothing. Script calls never
  recurse on the native stack, so unbounded script recursion produces a clean
  runtime error instead of a crash. Each frame addresses its registers
  through a fixed window of 65,536 slots (every 16-bit register operand), so
  register accesses need no bounds checks; the stack keeps that much slack
  above the deepest frame. Ordinary instructions run in a compact fast loop
  that keeps the interpreter's state in machine registers; instructions it
  does not handle, faults, debuggable calls and in-place write-back
  sequences go through the general loop, with identical results and
  budget charges.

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
  operation into an allocation. Spark instead uses a 24-byte tagged `Value`
  in which numbers, vectors, quaternions and entity handles are stored
  **inline** (quaternions as four unaligned `f32`s, so the 16-byte SIMD
  alignment of `glam::Quat` does not pad every value to 32 bytes); vector
  math never allocates.
* **A JIT tier, but the interpreter is the reference** — typed register
  bytecode captures most of the achievable speed for gameplay scripts,
  which are dominated by host calls and vector math, and it is all that
  runs on platforms that forbid writable+executable memory (iOS, consoles,
  hardened runtimes) and in debuggable calls. On x86-64 and AArch64 an
  optional Cranelift tier compiles hot functions to machine code; it never
  changes what a script computes — results, faults, traces, instruction
  counts and budget cut-offs are the interpreter's — and falls back to the
  interpreter whenever anything is unusual. See [`jit.md`](jit.md).
* **Zero-GC memory** — only `str`, arrays, maps, structs and enums live on
  the heap, and they are reference counted (`Rc<str>`,
  `Rc<RefCell<Array>>`, ...). Memory is freed deterministically the
  moment the last reference disappears, so there are no collection pauses and
  no frame-time spikes. Reference cycles — the classic weakness of reference
  counting — cannot occur: an array `[T]` or map `{K: T}` can only contain
  values of the strictly smaller type `T`, and the compiler rejects struct
  and enum declarations that contain themselves (directly or through other
  types), so no value can ever contain itself. Function frames that may hold
  heap values are cleared when they return, so the VM never keeps garbage
  alive between calls.
* **Value types without copies** — structs and enums have value semantics
  but are stored behind a reference count: copying one bumps the count, and
  the first write through a shared reference clones it (copy on write).
  Field updates of values held in arrays, maps, globals and locals are done
  in place (the compiler detaches the container's reference for the duration
  of the update), so `enemies[i].hp -= 1` allocates nothing.
* **Static linking of imports** — `import` resolves modules at compile time
  and compiles their functions into the importing module; calls to imported
  functions are ordinary indexed calls with no lookup at run time.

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
true false and or not self struct enum match import const
```

Type names (`int`, `float`, `bool`, `str`, `vec2`, `vec3`, `quat`, `entity`,
`unit`) are not keywords; they are resolved by context. `step` (after a
range in `for`), `as` (after an import path), `mut` (before `fn` in a type
body), `pub` (before a top-level `fn`, `var` or `let`), `signal`,
`interface` and `implements` (at the start of a top-level item followed by
a name), `test` (at the start of a top-level item followed by a string) and
`this` (inside methods) are *contextual*: they keep their meaning as
ordinary names everywhere else.

### 2.4 Literals

| Literal | Examples | Notes |
|---|---|---|
| integer | `0`, `42`, `1_000_000`, `0xFF`, `0b1010` | `_` separators allowed; must fit in `i64` (`-9223372036854775808` is allowed) |
| float | `1.5`, `1.`, `.5`, `1e3`, `2.5E-3`, `1_000.25` | 64-bit IEEE-754 |
| string | `"hi\n"` | escapes: `\n \t \r \0 \\ \" \'`, `\u{1F600}` (1–6 hex digits) |
| format string | `f"hp {hp}/{max} {speed:.1}"` | see §2.6 |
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
&  |  ^  <<  >>  &=  |=  ^=  <<=  >>=
(  )  {  }  [  ]  ,  .  ..  :  ;  ->  =>
```

`&&`, `||` and `!` are rejected with a hint to use `and`, `or` and `not`.
`|` is also the separator of `match` alternatives (§7.3).

### 2.6 Format strings

`f"..."` is a string with interpolated expressions:

```spark
let s = f"hp {hp}/{MAX_HP}  speed {speed:.1} m/s  {{literal braces}}"
```

* `{expr}` evaluates `expr` (any non-`unit` value) and formats it as `str()`
  does; strings are inserted as they are.
* `{expr:.N}` formats a number or vector with `N` digits after the decimal
  point (`N` from 0 to 17; `int` values are converted to `float`).
* `{{` and `}}` are literal braces. Escapes work as in normal strings.
* An interpolation must end on the same line; format strings may be nested
  up to 8 levels (`f"{f"{x}"}"`).
* The expression inside `{ }` is ordinary code, so its string literals use
  plain quotes, as in Python 3.12: `f"Sword: {items["sword"]}"`. Escaping
  them (`{items[\"sword\"]}`) is one error that says so; the rest of the
  script is still checked as if the quotes were plain.
* A format string whose parts are all constants is folded at compile time;
  otherwise it compiles to one concatenation of all parts.

---

## 3. Grammar

EBNF. `NL` is a newline token, `term` a statement terminator.

```ebnf
program      = { NL | ";" | item } EOF ;
item         = [ "pub" ] fn_decl | global_decl | const_decl | import_decl
             | struct_decl | enum_decl | signal_decl
             | interface_decl | implements_decl | test_decl ;

global_decl  = [ "export" | "pub" ] ( "var" | "let" ) ident [ ":" type ] [ "=" expr ] term ;
signal_decl  = "signal" ident "(" [ param { "," param } [ "," ] ] ")" term ;
interface_decl = "interface" ident "{" { NL | ";" | "," | iface_fn } "}" ;
iface_fn     = "fn" ident "(" [ param { "," param } [ "," ] ] ")" [ "->" type ] ;
implements_decl = "implements" ident [ "." ident ] term ;
test_decl    = "test" string block ;
const_decl   = "const" ident [ ":" type ] "=" expr term ;
import_decl  = "import" string [ "as" ident ] term ;
fn_decl      = "fn" ident [ type_params ] "(" [ param { "," param } [ "," ] ] ")"
               [ "->" type ] block ;
type_params  = "<" ident { "," ident } ">" ;      (* generics, §5.13 *)
param        = ident ":" type ;
struct_decl  = "struct" ident [ type_params ] "{" { NL | ";" | "," | field | method } "}" ;
field        = ident ":" type [ "=" expr ] ;          (* ends at NL, ";", "," or "}" *)
enum_decl    = "enum" ident "{" { NL | ";" | "," | variant | method } "}" ;
variant      = ident [ "(" [ type { "," type } [ "," ] ] ")" ] ;
method       = [ "mut" ] fn_decl ;
type         = ident                    (* built-in, struct, enum, interface or imported script name *)
             | ident "." ident          (* type of an imported module *)
             | ( ident | ident "." ident ) type_args   (* generic struct: Stack<int> *)
             | "[" type "]"
             | "{" type ":" type "}"    (* map *)
             | "fn" "(" [ type { "," type } [ "," ] ] ")" [ "->" type ] ;  (* function type *)

block        = "{" { NL | ";" | stmt } "}" ;
stmt         = local_decl | if_stmt | while_stmt | for_stmt | match_stmt | block
             | ( "return" [ expr ] | "break" | "continue"
               | expr [ assign_op expr ] ) term ;
local_decl   = ( "var" | "let" ) ident [ ":" type ] [ "=" expr ] term ;
assign_op    = "=" | "+=" | "-=" | "*=" | "/=" | "%="
             | "&=" | "|=" | "^=" | "<<=" | ">>=" ;
if_stmt      = "if" hexpr block { "else" "if" hexpr block } [ "else" block ] ;
while_stmt   = "while" hexpr block ;
for_stmt     = "for" ident [ "," ident ] "in" hexpr [ ".." hexpr [ "step" hexpr ] ] block ;
match_stmt   = "match" hexpr "{" { NL | ";" | "," | arm } "}" ;
arm          = pattern { "|" pattern } "=>" ( block [ "," ] | stmt ) ;
pattern      = "_" | [ "-" ] int | string | "true" | "false"
             | ident { "." ident } [ "(" [ ident { "," ident } ] ")" ] ;
hexpr        = expr ;                   (* without struct or map literals, see below *)
term         = NL | ";" | (* before "}" *) | (* before EOF *) ;

expr         = or_expr ;
or_expr      = and_expr { "or" and_expr } ;
and_expr     = not_expr { "and" not_expr } ;
not_expr     = "not" not_expr | cmp_expr ;
cmp_expr     = bitor_expr [ cmp_op bitor_expr ] ;      (* not chainable *)
cmp_op       = "==" | "!=" | "<" | "<=" | ">" | ">=" ;
bitor_expr   = bitxor_expr { "|" bitxor_expr } ;
bitxor_expr  = bitand_expr { "^" bitand_expr } ;
bitand_expr  = shift_expr { "&" shift_expr } ;
shift_expr   = add_expr { ( "<<" | ">>" ) add_expr } ;
add_expr     = mul_expr { ( "+" | "-" ) mul_expr } ;
mul_expr     = unary_expr { ( "*" | "/" | "%" ) unary_expr } ;
unary_expr   = "-" unary_expr | postfix_expr ;
postfix_expr = primary { "." ident [ type_args ] [ call_args ] | "[" expr "]" | call_args } ;
type_args    = "<" type { "," type } ">" ;         (* ">>" closes two lists *)
primary      = int | float | string | fstring | "true" | "false" | "self"
             | ident [ type_args ] [ call_args ]
             | lambda
             | struct_lit
             | "(" expr ")"
             | "[" [ expr { "," expr } [ "," ] ] "]"
             | "{" [ expr ":" expr { "," expr ":" expr } [ "," ] ] "}" ;   (* map *)
struct_lit   = ident [ "." ident ] [ type_args ] "{" [ field_init { "," field_init } [ "," ] ] "}" ;
field_init   = ident [ ":" expr ] ;
fstring      = 'f"' { text | "{" expr [ ":" spec ] "}" } '"' ;
call_args    = "(" [ expr { "," expr } [ "," ] ] ")" ;
lambda       = "fn" "(" [ lparam { "," lparam } [ "," ] ] ")" [ "->" type ]
               ( block | "=>" expr ) ;
lparam       = ident [ ":" type ] ;
```

In the header of `if`, `while`, `for` and `match` (`hexpr`) a `{` starts the
body, so `Name {` is not read as a struct literal there and `{` not as a map
literal; parenthesize them to use them in a condition
(`if (p == Point { x: 0 }) { }`). Newlines are allowed inside struct and map
literals.

In an expression, `name<` starts type arguments only when what follows up
to the matching `>` is type syntax and the `>` is followed by `(` (a
generic call) or, outside such headers, `{` (a generic struct literal);
otherwise `<` is the comparison. As in C#, `f(a < b, c > (d))` is
therefore a call of a generic `a<b, c>`: parenthesize the comparison
(`(c > (d))`) when that is not meant.

### 3.1 Operator precedence (lowest to highest)

| Level | Operators | Associativity |
|---|---|---|
| 1 | `or` | left |
| 2 | `and` | left |
| 3 | `not` (prefix) | — |
| 4 | `== != < <= > >=` | none (chaining is an error) |
| 5 | `\|` | left |
| 6 | `^` | left |
| 7 | `&` | left |
| 8 | `<< >>` | left |
| 9 | `+ -` | left |
| 10 | `* / %` | left |
| 11 | `-` (prefix) | — |
| 12 | `.field`, `.method(...)`, `[index]`, `f(...)` | left |

`not a == b` means `not (a == b)`. `a < b < c` is an error; write
`a < b and b < c`. As in Rust, bitwise operators bind tighter than
comparisons: `flags & MASK == 0` means `(flags & MASK) == 0`.

Calls name a function (`f(x)`, `v.method(x)`, `module.fn(x)`) or call a
function value (`handlers[i](x)`, `make_adder(2)(3)`, §5.10).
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
| `coroutine` | value | handle of a coroutine (§8.1), an `int` at run time | no coroutine (`running()` is `false`) |
| `str` | reference (immutable) | `Rc<str>` | `""` |
| `[T]` | reference (mutable) | `Rc<RefCell<Array>>`: unboxed elements for `bool`, `int`, `float`, `vec2`, `vec3`, `quat`, `entity` (1–16 bytes each), boxed `Value`s otherwise | a new empty array |
| `{K: V}` | reference (mutable) | ordered map (`Rc<RefCell<SparkMap>>`: hashed lookups, ascending-key iteration) | a new empty map |
| struct | value (copy on write) | `Rc<StructValue>`: one allocation, fields inline | every field at its default |
| enum | value (copy on write) | `Rc<EnumValue>`: one allocation, payload inline | the first variant (default payload) |
| `fn(A, B) -> R` | value (immutable) | a function value (§5.10): a struct value naming the function, with the captured variables inline | no function (calling it is a runtime error) |
| `unit` | — | no value; return type of procedures | — |

* **Value types** are copied on assignment: `var b = a; b.x = 1` does not
  change `a`.
* **Arrays have reference semantics**: `let b = a; b.push(1)` modifies the
  array `a` refers to. `let` makes the *binding* immutable, not the array.
* **Strings** are immutable; `+` creates a new string.
* Vector and quaternion components are `f32`. Reading a component yields a
  `float` (widened exactly); writing narrows the `float` to `f32`.
* **Maps have reference semantics** like arrays. Keys must be `int`, `str`,
  `bool` or `entity`; values may be any type except `unit`. Iteration and
  `keys()`/`values()` are in ascending key order (strings byte-wise), which
  keeps scripts deterministic.
* **Structs and enums are values**: `var b = a; b.hp = 1` does not change
  `a`. Arrays and maps stored in a struct field are still references, so a
  copy of the struct shares them.
* `unit` cannot be the type of a variable, parameter, field or element.
* `[[T]]` (arrays of arrays) and nested maps are allowed.
* A struct or enum cannot contain itself, directly or through arrays, maps
  or other types (`struct Node { children: [Node] }` is an error: store
  indices into an array instead). This is what makes reference cycles
  impossible.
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
  `str`, `vec2`, `vec3`, `quat`, `entity`, a script type, an enum whose
  variants carry no values (`enum Mode { Idle, Patrol }`; editors offer the
  variants as a choice and store the chosen variant by name) — or be a
  struct whose fields (recursively) have these types, which is exported
  field by field as `name.field` (`stats.hp`, `stats.pos`) — and their
  initializer (if any) must be a constant expression — the editor shows the
  default before the script runs. Without an initializer an enum export
  starts at its first variant.
* **Asset types.** A host may declare asset type names (Ember: `prefab`,
  `scene`, `material`, `sound`, `texture`, `model`, `data`). They can be written
  wherever a type goes and mean `str` — a project path — so their values
  mix freely with strings (`world.instantiate(enemy, pos)`). Their purpose
  is the export: `export var enemy: prefab = "prefabs/grunt.prefab.ron"`
  tells the editor to offer a file picker of that kind instead of a text
  box. A constant default naming a file of another kind is a warning. A
  struct, enum or imported script of the same name takes precedence over
  an asset type; inside an exported struct a field of an asset type is a
  plain `str`.
* **Value types.** A host may also declare value type names that stand for
  a built-in type (Ember: `color`, a `vec3` of red, green and blue). They
  mean that type everywhere (`let c: vec3 = tint` works); an exported one
  tells the editor which widget to show (a colour picker). Shadowing works
  as for asset types.

  ```spark
  enum Mode { Idle, Patrol, Chase }
  export var mode = Mode.Patrol                        // a dropdown
  export var enemy: prefab = "prefabs/grunt.prefab.ron" // a prefab picker
  export var hit: sound                                // "" until chosen
  export var tint: color = vec3(1.0, 0.5, 0.0)         // a colour picker
  ```

### 5.1.1 Constants

```spark
const MAX_HP = 100
const SPAWN = vec3(0, 2, 0) * 3.0
const ORIGIN = Point { x: 0.0, y: 0.0 }
```

* A `const` is a compile-time constant: its initializer must fold to a value
  (literals, operators, other constants, struct and enum literals of
  constants, and pure builtins such as `vec3(...)` or `math.sqrt(...)`; not
  arrays or maps, script functions, variables or `self`).
* Constants occupy no global slot; every use is replaced by the value.
* Constants are visible in the whole file but are evaluated in source order:
  a constant (or a field default) may only use constants declared before it.
* `const` is only allowed at the top level (use `let` inside functions).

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

The names of modules — the builtin modules `math`, `vec2`, `vec3`, `quat`,
every module registered by the host (e.g. `input`, `world`) and the modules a
script imports — cannot be used as variable or parameter names. Within a
file, functions, global variables, constants, types and import names share
one namespace.

The coroutine functions (`wait`, `wait_realtime`, `wait_frames`,
`wait_until`, `wait_signal`, `start`, `stop_coroutines`, §8.1) are not
reserved: a top-level function of the same name hides the builtin in its
file, with a warning.

### 5.5 Structs

```spark
struct Enemy {
    hp: int = 100
    speed: float = 2.5
    target: entity
    pos: vec3

    fn alive() -> bool { return this.hp > 0 }
    mut fn damage(amount: int) { this.hp -= amount }
}

var e = Enemy { speed: 4.0 }          // omitted fields take their defaults
let pos = vec3(1, 0, 0)
let f = Enemy { hp: 10, pos }         // `pos` is short for `pos: pos`
e.damage(5)
e.pos.y += 1.0
```

* Fields are declared with a type and an optional default, which must be a
  constant expression (array and map fields always start empty). Fields
  without a default start at their type's default.
* A struct literal names the type (`Enemy { ... }`, `util.Enemy { ... }`),
  initializes each field at most once and may omit fields that have
  defaults (all fields have one). Unknown fields are errors with a
  suggestion for misspelled names.
* `s.field` reads a field; fields of mutable places can be assigned,
  including nested ones (`a[i].pos.y += 1.0`), with the evaluation-order
  rules of §7.1.
* At most 255 fields per struct.

### 5.6 Enums

```spark
enum State {
    Idle
    Chase(entity)
    Attack(entity, float)
    fn busy() -> bool { match this { Idle => return false, _ => return true } }
}

var s = State.Idle
s = State.Attack(target, 2.5)
```

* A variant is a unit variant (`Idle`) or carries a payload of positional
  values (`Chase(entity)`). Unit variants are written `State.Idle`, payload
  variants are constructed like calls: `State.Chase(e)`.
* Enum values are inspected with `match` (§7.3) and compared with `==` when
  all payload types are comparable. They print as `State.Chase(entity(3))`.
* At most 65 535 variants per enum and 255 values per variant.

### 5.7 Methods

Functions declared inside a `struct` or `enum` body are methods, called as
`value.method(args)`. The receiver is the implicit, read-only parameter
`this`. A method declared with `mut fn` may modify `this`; it can only be
called on a mutable place (`var` local or global, array element, map entry,
field of one of these), and the receiver is written back when the method
returns (if the method faults, the receiver is unchanged). The arguments are
evaluated before the receiver is passed, so they may read it. `this` is not a
keyword: outside methods it is an ordinary name (and `self` is still the
entity).

The receiver is **copied in and written back**: while the method runs,
`this` is a copy of the place. If the method (or a function it calls)
replaces the variable, array or map that holds the receiver — for example
it clears the array whose element the method was called on — writing the
copy back would undo that change, so the call fails with the runtime error
"the value holding the receiver of a `mut fn` call was changed while the
method ran …" instead. Changes the method makes to *other* places are kept.

### 5.8 Modules and imports

```spark
// scripts/lib/combat.spk
const MAX_HP = 100
struct Health { hp: int = MAX_HP }
enum Hit { Damage(int), Kill }
fn clamp_hp(hp: int) -> int { return math.clamp(hp, 0, MAX_HP) }

// scripts/enemy.spk
import "scripts/lib/combat.spk"            // visible as `combat`
import "scripts/lib/ai.spk" as brain       // visible as `brain`

var health = combat.Health { }
fn on_message(h: combat.Hit) { ... }
```

* `import "path"` makes the module's top-level functions, constants and
  types available under a namespace: the file stem (`combat`), or the name
  given with `as`. Members are always qualified: `combat.clamp_hp(5)`,
  `combat.MAX_HP`, `combat.Health { }`, `combat.Hit.Kill`, and in types
  `var h: combat.Health`.
* The path is interpreted by the host. In the Ember engine it is a
  project-relative asset path of a `.spk` file; paths that leave the
  project are rejected.
* Imports are not transitive: a module only sees what it imports itself.
  A file imported along several paths is loaded once, so its types are the
  same everywhere.
* Import cycles between modules (`a` imports `b` imports `a`) are errors
  naming the cycle. Scripts may import each other (and themselves), because
  importing a script only needs its declarations.
  At most 256 modules per compilation and import chains of at most 32.
* A file that declares a variable (`var`, `export var`, `pub var`, a
  `pub let`), a `signal` or a `pub fn` is a **script**, not a module:
  importing it does not link its functions but makes its name a *script
  type* for handles (§5.9). A module only declares functions, constants
  (`const`, or `let` with a constant initializer) and types. Hooks in an
  imported module are ordinary functions. Naming a script's types from
  outside (`hits.Hit`) is an error ("`hits` is a script; put shared types
  in a module"): types shared between scripts belong in a module both
  import.
* Errors inside an imported module are reported at the `import` that brought
  it in, with the module's own locations in the notes.
* Imported functions are compiled into the importing script (static
  linking). When an imported file changes, the scripts that import it are
  recompiled (the engine does this automatically on hot reload).

### 5.9 Scripts, handles and signals

An entity can run several scripts. They talk to each other through
**handles**: typed references to the instance of a script on an entity.

```spark
// scripts/health.spk
export var hp = 10.0          // public: shown in the editor, readable and writable
pub let max = 20.0            // public, read-only for other scripts
var regen = 0.5               // private
signal died(by: entity)       // other scripts and the editor connect to it

pub fn damage(amount: float, by: entity) {
    hp -= amount
    if hp <= 0.0 { died.emit(by) }
}

// scripts/sword.spk
import "scripts/health.spk"   // `health` is now a script type

fn on_collision(other: entity) {
    let h = other.script(health)          // a `health` handle
    if h.valid() { h.damage(5.0, self) }  // calls the instance on `other`
}
```

* **Public members.** `export var` and `pub var` variables can be read and
  assigned through a handle, `pub let` ones only read; `pub fn` functions
  can be called. Everything else (plain `var`/`let`, functions without
  `pub`) is private to the script. Using a member that is not public, or
  with the wrong types, is a compile error naming the member.
* **Getting a handle.** `e.script(name)` on an `entity` (`self` included)
  returns a handle of type `name`; it does not check anything at that
  point. `h.valid()` is `true` while `h.entity` exists and runs the
  script. Reading, assigning or calling through a handle whose entity does
  not run the script is a runtime error naming the script and the entity.
  If an entity runs the same script twice, a handle refers to the first.
* **Handle values.** A script type works like any other type: in
  variables, parameters, arrays, maps and `export var` (the editor then
  offers a picker of entities running the script). Handles compare with
  `==` (same entity), `h.entity` gives the entity back, and the default
  value is the null entity.
* **Calls are synchronous** and run in the other instance with its own
  `self` and globals. A call that would re-enter an instance that is
  already running (`a` calls `b` which calls back into `a`) is a runtime
  error; use a signal or a message for that direction instead. Calls
  through handles may nest at most 32 deep.
* **The script's own type.** A script that needs handles to its own type
  imports itself: `import "scripts/health.spk"` inside `health.spk`.
* **Signals.** `signal name(params)` declares an event the script emits
  with `name.emit(args)`; only the declaring script can emit it. Other
  code subscribes functions with `h.name.connect(f)` (and removes them
  with `disconnect`), where `f` is a function of the connecting script,
  `other_handle.f` for a `pub fn` of another, or a function value taking
  exactly the signal's values (`h.died.connect(fn(by) { score += 1 })`;
  function values cannot be disconnected, and a hot reload of the
  connecting script drops its function-value connections); the editor's Events section
  connects them without code and can add constant arguments. A connected
  function takes exactly the signal's parameters, followed by the bound
  constant arguments if any, or only the bound arguments (an `int` value
  may go to a `float` parameter); anything else is a compile error (in
  code) or a warning in the editor and once at play (in a scene). Emitting
  queues the call: connected functions run, in connection order, right
  after the call that emitted returns, as ordinary calls of their
  instances. A signal is not a value: it can only be emitted, connected or
  disconnected.


### 5.10 Function values and lambdas

Functions are values: a *function type* `fn(int, str) -> bool` (no
`-> T` for functions that return nothing) is the type of named functions
used as values and of *lambdas*, anonymous functions written in an
expression.

```spark
fn by_score(a: Player, b: Player) -> bool { return a.score > b.score }

struct Button {
    label: str
    on_click: fn()                     // a field holding a function
}

fn make_counter(step: int) -> fn(int) -> int {
    return fn(x) => x + step           // captures `step`
}

fn on_start() {
    let add5 = make_counter(5)
    print(add5(1))                     // 6
    let ranked = best(players, by_score)    // a named function as a value
    let b = Button { label: "Play", on_click: fn() { start_game() } }
    b.on_click()                       // calls the function in the field
    let total = fold(scores, 0, fn(acc: int, s: int) => acc + s)
}
```

* **Lambdas.** `fn(x: int) -> int { return x * 2 }` has a block body;
  `fn(x: int) => x * 2` returns the expression (its result type is the
  expression's). Where the lambda's type is known from context — a
  typed variable, field or parameter, a `return` of a function returning a
  function type — parameter types and the result type may be left out:
  `let f: fn(int) -> int = fn(x) => x * 2`.
* **Captures are copies.** A lambda may use the local variables and
  parameters around it; it gets a copy of each one's value when it is
  created (`var n = 1; let f = fn() => n; n = 2` — `f()` is `1`).
  Assigning a captured variable inside the lambda is a compile error.
  Arrays and maps are references, so a captured array is the same array.
  Script variables (`var` at the top level) are not captured: a lambda
  reads and writes them directly, like any function of the script.
* **Calls.** `f(x)` calls a local or script variable `f` of function
  type (a variable shadows a function of the same name), `s.f(x)` a
  struct field of function type, and any expression producing a function
  can be called (`fs[i](x)`, `make_counter(2)(3)`). Calling a function
  value that holds no function (a `fn(...)` variable never assigned) is a
  runtime error.
* **Named functions** of the file are values of their function type:
  `let f: fn(int) -> int = square`. Methods, host functions, builtins and
  message handlers with several overloads are not.
* **Equality and printing.** Function values cannot be compared with `==`,
  printed, formatted or converted with `str()`, used as map keys, or saved.
* **They stay in their script.** Function values cannot appear in
  `export` or `pub` variables, the parameters and results of `pub fn`s,
  signal parameters, messages, or host functions that take any type:
  a function value only means something to the code that created it.
  Hot reload resets variables that hold function values (their
  initializers run again; the reload report says so).
* **No waiting.** A function value may be called from anywhere, including
  hooks that must finish at once, so a lambda or named function used as a
  value cannot wait (compile error naming the wait). To run code over
  several frames, start a lambda as a coroutine: `start(fn() { wait(1.0);
  open() })` — that lambda takes no parameters, may wait and may use the
  variables around it. `start(f, args...)` with a function value `f`
  starts it as a coroutine too.
* **Cycles cannot form.** A lambda cannot capture a variable whose value
  can hold function values inside an array or map (`[fn()]`, a struct
  with such a field): a lambda stored in an array it captured would keep
  itself alive. Keep such lists in script variables, which lambdas use
  without capturing. Chains of lambdas capturing lambdas may nest at most
  32 levels (creating a deeper one is a runtime error), which keeps
  copying and freeing them shallow.

### 5.11 Interfaces

A handle (§5.9) names one script. An *interface* names what several
scripts have in common, so code can talk to any of them — a sword that
hurts barrels, crates and enemies alike:

```spark
// scripts/shared.spk
interface Damageable {
    fn hurt(amount: float)
    fn alive() -> bool
}

// scripts/barrel.spk
import "scripts/shared.spk"
implements shared.Damageable
var hp = 3.0
pub fn hurt(amount: float) { hp -= amount }
pub fn alive() -> bool { return hp > 0.0 }

// scripts/sword.spk
import "scripts/shared.spk"
fn on_collision(other: entity) {
    let d = other.script(shared.Damageable)   // any script implementing it
    if d.valid() and d.alive() { d.hurt(5.0) }
}
```

* **Declaring.** `interface Name { fn f(params) -> ret ... }` lists
  function signatures, without bodies. Interfaces are declared at the top
  level of any file; other files use them as `module.Name` after
  importing it (an interface in the script's own file is just `Name`).
  Interfaces hold functions only — variables and signals are reached
  through a handle to the concrete script.
* **Implementing.** `implements Name` (or `implements module.Name`) at
  the top level makes the script promise every function of the interface
  as a `pub fn` with exactly the same parameter and result types; a
  missing, non-`pub` or mismatched function is a compile error naming it
  and showing the signature to write. A script may implement several
  interfaces.
* **Interface handles.** An interface is a type: `e.script(module.Name)`
  returns a handle to the *first* script on `e` that implements it, in
  the entity's script order. `valid()` is `true` while the entity exists
  and runs such a script; calling a function through a handle whose
  entity has none is a runtime error saying no script there implements
  the interface. A handle of a script that implements an interface can be
  used wherever that interface is expected (`let d: shared.Damageable =
  e.script(barrel)`), not the other way round. Handles compare with `==`
  and have `.entity`, as script handles do. An interface handle cannot
  be an `export var` (the editor picks entities for a concrete script).

### 5.12 Tests

A `test` block is a unit test, written next to the code it checks, in a
script or a module:

```spark
fn add(a: int, b: int) -> int { return a + b }

test "adds two numbers" {
    assert_eq(add(2, 3), 5)
    assert_ne(add(2, 3), 6, "addition is not multiplication")
}
```

* The name is a string literal on one line, at most 200 bytes, without
  quotes; two tests of a file may not share a name.
* The block is a function without parameters or result that only a test
  runner calls: no code can call it, and it is not a hook. It sees the
  file's functions, constants, types and variables like any function of
  the file. It cannot wait (§8.1): a test runs to its end at once.
* A test passes when its block finishes and fails at the first runtime
  error: a failing `assert`, `assert_eq` or `assert_ne` (§9.1), or any
  other fault, reported with its message and line.
* Tests are compiled only when asked for (`CompileOptions::tests` in the
  host API, `docs/spark/abi.md`). A normal compile, as for a game or play
  mode, leaves them out entirely (neither checked nor compiled), so a
  broken test never stops a game and an exported game contains none. The
  tests of imported modules are always left out: each file runs its own.
* Ember runs every test in a fresh, empty game (see "Testing" in
  `docs/scripting-api.md`): the Test Runner panel, `ember-editor test`
  and the `test.*` RPC methods.

### 5.13 Generics

Functions and structs can take *type parameters*, written in `<...>` after
their name, and are then used at any types:

```spark
fn max_of<T>(items: [T]) -> T {
    var best = items[0]
    for x in items { if x > best { best = x } }
    return best
}

fn map<T, U>(items: [T], f: fn(T) -> U) -> [U] {
    var out: [U] = []
    for x in items { out.push(f(x)) }
    return out
}

struct Stack<T> {
    items: [T]
    mut fn push(v: T) { this.items.push(v) }
    mut fn pop() -> T { return this.items.pop() }
}

fn on_start() {
    let best = max_of([3, 9, 2])                  // T = int
    let names = map([1, 2], fn(x) => f"#{x}")     // T = int, U = str
    var s = Stack<float> { items: [] }
    s.push(2)                                     // ints widen to float
    var t: Stack<str> = Stack { items: [] }       // arguments from the type
    let z = max_of<float>([])                     // written explicitly
}
```

* **Instantiation.** Each distinct list of type arguments makes its own
  copy of the function (or of the struct with its methods), checked in the
  file that declares the generic with the parameters replaced by the
  arguments (*monomorphisation*). The copy is an ordinary function or
  struct: it costs exactly what writing it out by hand would, in every
  tier (interpreter, JIT, ahead-of-time C). Its name in traces and the
  profiler includes the arguments (`max_of<int>`, `Stack<str>.push`).
* **Type parameters are unconstrained.** A body may do anything with a
  `T`; an instantiation at a type that does not support it is an error at
  the offending line of the generic, with a note naming the instantiation
  and the line that required it (`in \`max_of<str>\`, required at line
  12`). Errors that do not depend on a type parameter (an unknown name, a
  missing `return`) are reported even when the generic is never used.
* **Inference.** A call's type arguments come from its arguments: each
  parameter's written type is matched against the argument's type
  (`[T]` against `[int]` gives `T = int`). Lambda arguments are checked
  last, so their parameter types can come from the other arguments and
  their result type from their body (`map(xs, fn(x) => x * 2)`; a block
  body's result type is the type of its first `return` with a value). When a
  parameter is matched against `int` and `float`, it is `float` (ints
  widen as in ordinary calls); other disagreements are errors. A type
  parameter no argument mentions (`fn make<T>() -> [T]`) must be written:
  `make<int>()`, and explicit arguments always win.
* **Generic structs** are named with their arguments wherever a type is
  written (`Stack<int>`, `[Pair<str, float>]`, `util.Box<vec3>`). A
  literal takes them from its written type (`Stack<int> { items: [] }`)
  or, without them, from the expected type (a typed variable, parameter,
  field or `return`). Methods use the struct's parameters; they cannot
  declare their own. A struct may not contain itself through its type
  arguments (`struct Node<T> { next: [Node<T>] }` is a recursive type, as
  for ordinary structs).
* **Imports.** Generic functions and structs of a module are used like
  its other members: `util.max_of(xs)`, `util.Box<int> { ... }`; they are
  instantiated and checked in the module's scope.
* **Restrictions.** A `pub fn`, an engine hook or a test cannot be
  generic (they are called from outside the script, with no types to
  instantiate at), and a generic function cannot be used as a value
  (wrap a call in a lambda with concrete types). Enums and interfaces
  are not generic. A generic has at most 8 type parameters and at most
  64 instantiations; more almost always means it instantiates itself at
  ever larger types (`f<T>` calling `f<[T]>`), which is an error.
* Type parameters are names like any type; built-in type names (`int`)
  cannot be used. They shadow types of the same name inside the generic.

---

## 6. Expressions

Evaluation order is left to right. Operands are always fully evaluated
except for the right operand of `and`/`or`.

### 6.1 Arithmetic

| Left | Op | Right | Result | Notes |
|---|---|---|---|---|
| `int` | `+ - * / %` | `int` | `int` | wrapping two's-complement on overflow; `/` truncates toward zero; `%` has the sign of the dividend; `/` or `%` by zero is a **runtime error**; `i64::MIN / -1` wraps |
| numeric | `+ - * / %` | numeric | `float` | if either side is `float`; IEEE-754 (`1.0 / 0.0` is `inf`, `0.0 / 0.0` is `NaN`) |
| `int` | `& \| ^` | `int` | `int` | bitwise and, or, exclusive or (two's complement) |
| `int` | `<< >>` | `int` | `int` | shift left / arithmetic shift right; bits shifted out are lost (`1 << 63` is the minimum `int`); a count outside `0..=63` is a **runtime error** |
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
* `math.sin(x)`, `input.key_down("W")` — module functions. A host may
  register a *generic* module function with one parameter of the type
  variable `T` (shown as `T` in signature help, e.g. `save.get_value(key:
  str, default: T) -> T`), or with `T` only in its result (`data.load(path:
  str) -> T`). A call may name `T` after the function's name
  (`save.get_value<Stats>("k", Stats {})`, `data.load<Item>("items/sword.data.ron")`)
  and must when no parameter has it; otherwise `T` is the static type of
  that argument, which is checked without an expected type (an empty `[]`
  or `{}` literal there is an error; pass a typed variable or name the
  type). The host may reject the type at compile time, and a result of
  type `T` has that type. Each distinct `T` is a separate host import (see
  `abi.md` §3.1.1).
* `f(x)` — script function, builtin function, host global function, or a
  variable of function type (§5.10); `expr(x)` calls any expression of
  function type.
* `a[i]` — array element; `i` must be an `int`; out-of-range indices
  (including negative ones) are runtime errors.
* `m[k]` — map entry; reading a missing key is a runtime error (use
  `m.get(k, default)` or `m.has(k)`), assigning inserts or replaces.
* `s.field` — struct field; `State.Variant` / `State.Variant(args)` — enum
  variants; `module.name` — constants and functions of an imported module.

---

## 7. Statements

### 7.1 Assignment

```spark
x = 1
x += 2          // also -= *= /= %= &= |= ^= <<= >>=
v.x = 1.0       // component of a local/global vector
a[i] = 3
a[i].y += 1.0   // component of an array element
self.position += dir * speed * dt         // host property
self.position.y += 1                      // component of a host property
```

Assignable places: mutable locals and globals, array elements, map entries,
writable host properties, fields of structs held in any of these, and the
components of any of these that hold a `vec2`, `vec3` or `quat`. The
right-hand side is converted to the place's type (`int → float` only).
Constants, `let` bindings, parameters (including `this` outside `mut fn`
methods) and loop variables cannot be assigned.

**Evaluation order.** For a plain assignment to a *component* or a *field*
(`v.x = e`, `a[i].y = e`, `self.position.x = e`, `enemy.hp = e`), the
right-hand side `e` is evaluated **first**; then the containing value is read, the component is
replaced and the container is written back. Side effects of `e` on the
container (for example a function that reassigns `v` or moves the entity)
are therefore preserved. For other plain assignments the place's
sub-expressions (array and index, property receiver) are evaluated before
`e`.

A compound assignment `p op= e` is `p = p op e` where `p`'s sub-expressions
are evaluated **once**. For a component of a host property
(`self.position.y += 1`) this compiles to exactly one getter call, a local
update, and one setter call. The result type of `p op e` must equal the type
of `p` (`i += 1.5` on an `int` is an error).

The place is read before `e` is evaluated, except for fields and components
when `e` can have side effects (it calls a function or method): then, as
for plain assignments, `e` is evaluated **first** and the place is read
after it, so `g.hp += h()` keeps a change `h()` makes to `g.mp`, and
`arr[0].hp += f()` never writes back a stale copy of an array `f()` shrank
(an index that became invalid is a runtime error).

### 7.2 Control flow

```spark
if cond { } else if other { } else { }
while cond { }
for i in 0..10 { }       // int range, end exclusive
for i in 10..0 step -2 { }   // 10, 8, 6, 4, 2
for item in array { }    // array elements
for i, item in array { } // index and element
for key in map { }       // keys in ascending order
for key, value in map { }
break                    // leaves the innermost loop
continue                 // next iteration of the innermost loop
return expr              // or `return` in a unit function
{ }                      // nested block with its own scope
```

* Conditions must be `bool`.
* `for i in a..b`: `a` and `b` are `int`s evaluated once, before the loop;
  the loop runs for `a, a+1, ..., b-1` (no iterations if `a >= b`). The
  loop variable is a new immutable binding.
* `for i in a..b step k`: `k` is an `int` evaluated once; the loop runs for
  `a, a+k, a+2k, ...` while the value is `< b` (positive `k`) or `> b`
  (negative `k`). A step of zero is a compile error when constant and a
  runtime error otherwise. If adding `k` would overflow `int`, the loop
  ends. `step` is only a keyword in this position.
* `for x in arr`: iterates by index; the length is re-checked on every
  iteration, so elements pushed during the loop are visited and removed ones
  are not. The loop variable is an immutable copy of the element (for arrays
  of arrays it refers to the same inner array). `for i, x in arr` also binds
  the index.
* `for k in map` / `for k, v in map`: visits the entries in ascending key
  order. Each step continues after the previous key, so entries inserted
  ahead of the current key during the loop are visited and removed ones are
  not.
* In a `unit` function, `return g()` is allowed when `g()` also returns
  `unit`: the call is evaluated and the function returns.
* Code after `return`, `break` or `continue` in the same block produces an
  "unreachable code" warning.

### 7.3 `match`

```spark
match state {
    Idle => wander()
    Chase(target) => {
        self.look_at(target.position)
    }
    Attack(_, cooldown) => { }      // `_` ignores a payload value
}
match key {
    "w" | "up" => dir.z = -1.0,
    _ => { }
}
```

* `match` works on enums, `int`, `str` and `bool`. Arms are tested in
  order; the first matching arm runs (there is no fall-through).
* Enum patterns name a variant, unqualified (`Idle`) or qualified
  (`State.Idle`, `util.State.Idle`). A payload variant may bind its values
  with names or ignore them with `_` (`Attack(t, _)`); without parentheses
  (`Attack`) it matches any payload. Bindings are immutable and scoped to
  the arm.
* Value patterns are literals (`3`, `-1`, `"w"`, `true`). `_` matches
  anything. Alternatives are combined with `|`.
* Alternatives may bind values if every alternative binds the same names
  with the same types: `A(x) | B(_, x) => use(x)` binds `x` from whichever
  variant matched. A name bound in only some alternatives, with different
  types, or next to `_` is a compile error.
* **Exhaustiveness**: a match on an enum must cover every variant or have a
  `_` arm; on `bool` both values; on `int` and `str` it needs `_`. A missing
  case is a compile error naming it (with an example arm), so adding a
  variant points at every `match` that must handle it. Patterns that can
  never match (a variant already covered, anything after `_`) are warned
  about.
* An arm is a block or a single statement, optionally followed by `,`. A
  match whose arms all return counts as returning (§5.3).
* Enum matches compile to one jump-table dispatch on the variant's tag.
* An expression statement that has no effect (not a call) produces an
  "unused expression result" warning; a call of a pure built-in whose
  result is dropped (`v.normalized()`, `s.to_upper()`, `math.abs(x)`)
  produces "unused result of `name()`".
* A local variable (`let`, `var`, loop variable, pattern binding) that is
  never used produces an "unused variable" warning whose fix renames it
  `_name`. Names starting with `_` and parameters are exempt, and the
  warning is held back while the file has errors.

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
like any other function. A function whose name is a near miss of a hook
(`on_udpate`) produces a warning, since the engine would never call it.

**Messages.** If the host enables messages (the Ember engine does), scripts
can send any non-`unit` value to another entity with `target.send(value)` or
to every script with `broadcast(value)`, and receive values with handlers
`fn on_message(msg: T)` or `fn on_message(msg: T, from: entity)` — one per
message type `T`, so a script can define several `on_message` functions as
long as their message types differ (usually enums or structs shared
through an imported module). Messages are queued (values are deep-copied)
and delivered by the host to every script of the target with a handler for
the value's exact type (an `int` reaches a `float` handler when no `int`
handler exists). Calling `on_message(...)` directly picks the handler by
the static type of its first argument. A single call may send at most 1024
messages by default.

`self` is an implicit `entity` bound to the entity the instance belongs to.
It cannot be assigned.

### 8.1 Coroutines

A *coroutine* is a function call that runs over several frames: it can
stop at a `wait` and continue later where it left off, with its locals
intact.

```spark
signal opened()

fn on_start() {
    start(open_slowly, 2.0)          // runs alongside the game
}

fn open_slowly(seconds: float) {
    let steps = 20
    for i in 0..steps {
        self.position += vec3(0, 0.1, 0)
        wait(seconds / float(steps))     // game time (stops when time.set_scale(0))
    }
    opened.emit()
}

fn on_collision(other: entity) {     // an event hook may wait: it runs as a coroutine
    self.color = vec3(1, 0, 0)
    wait_frames(10)
    self.color = vec3(1, 1, 1)
}
```

| Function | Meaning |
|---|---|
| `wait(seconds)` | suspends for `seconds` of game time (scaled; non-finite is a runtime error, negative is 0) |
| `wait_realtime(seconds)` | suspends for `seconds` of real time (ignores the time scale) |
| `wait_frames(n)` | suspends for `n` frames (at least 1: `wait_frames(1)` continues next frame) |
| `wait_until(cond)` | evaluates `cond` now and then once a frame; continues in the frame it is `true` |
| `wait_signal(sig)` | suspends until the signal `sig` (`opened` of this script, or `h.opened` of another entity's script through a handle) is emitted |
| `start(f, args...)` | starts the function `f` of this file (or a function value, §5.10) with `args` as a coroutine; returns a `coroutine` handle |
| `start(fn() { ... })` | starts a lambda as a coroutine: it may wait and uses the variables around it (captured as copies) |
| `h.running()` | `bool`: the coroutine has not finished, failed or been stopped |
| `h.stop()` | stops it (a coroutine that stops itself ends at its next wait) |
| `stop_coroutines()` | stops every coroutine of this script instance |

**Which functions wait.** A function *suspends* if it calls a `wait*` or
calls (directly or indirectly) a function that suspends; the compiler
works this out over the call graph. Calling a suspending function from a
coroutine is an ordinary call: when the callee waits, the whole coroutine
waits (as in Lua). Suspending functions can only run as coroutines:

* started with `start(f, ...)`;
* hooks the host allows to wait (in Ember: `on_start`, the collision,
  contact, joint, animation, sequence, navigation and UI event
  hooks, and `on_message`): such a hook runs as a coroutine that starts
  at once and continues later;
* functions other code calls as events: signal handlers and handle calls
  of a `pub fn` without a result.

These are compile errors, each naming the line that waits (or the call
leading to it): a wait in a hook the host runs every frame (`on_update`,
`on_fixed_update`, `on_late_update`, `on_destroy`), in a method (`fn`
inside a `struct` or `enum`), in a `pub fn` that returns a value, and in a
global initializer. A suspending function's value cannot be used (it has
none until it finishes): suspending functions return `unit`.

**When coroutines run.** Once a frame the host runs a *coroutine pass*
(Ember: right after every script's `on_update`, before the frame's
lifecycle and messages, as Unity resumes coroutines after `Update`). A
coroutine `start`ed in a frame first runs in that frame's pass (one
started in `on_start` at the start of the game runs in the first frame's
pass); a hook that waits runs at once up to its first wait. Waits count
from the frame they begin in: `wait(0.25)` begun in frame N at 0.1 s per
frame continues in frame N+3; `wait_frames(1)` in frame N+1. Within a
pass, entities run in ascending entity id, an entity's scripts in list
order and a script's coroutines in start order, each at most once per
pass (one started during the pass runs later in the same pass), so
coroutine order is deterministic. Each resumption has the normal
instruction and allocation budgets of a hook call.

**Cancellation.** Coroutines belong to their script instance: destroying
the entity, removing or replacing the script, loading another scene and
stopping play all stop them, with nothing left to clean up. While an
entity is inactive its coroutines are frozen (their timers do not run). A
runtime error ends the coroutine (it is reported like any script error);
the script's other coroutines go on. Handles are only meaningful to the
script that started the coroutine: `stop`/`running` on another script's
handle is a runtime error. A `coroutine` variable that was never assigned
holds no coroutine (`running()` is `false`, `stop()` does nothing).

**Hot reload** stops the coroutines of every migrated instance (their
suspended frames belong to the old code; the log says how many). Start
them again from code that runs after the reload. **Save games** do not
contain coroutines: `save` stores values, never running code; on load,
restart what should be running from `on_start` or the loading code.

**Debugger.** Breakpoints and stepping work inside coroutines (stepping
over a `wait` continues on the next line when the coroutine resumes). The
debugger lists the suspended coroutines (Debug panel, RPC
`debug.coroutines`) with what each waits for and where.

**Execution tiers.** Suspending functions always run in the interpreter
(whose frames can be saved and restored); everything they call that does
not wait runs on any tier, including the JIT and ahead-of-time code
(`docs/spark/jit.md`). Scripts without coroutines pay nothing.

**Lambdas as coroutines.** `start(fn() { ... })` runs a lambda literal as
a coroutine; it may wait and sees the variables around it as they were
when it started (captures are copies, §5.10). A lambda used as a value
(stored, passed, called) cannot wait.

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
| `assert_eq(a, b)` / `assert_eq(a, b, msg)` | `a` and `b` of one type (not `unit`, no functions), compared like `==`; when they differ, the runtime error `assert_eq failed: the values differ[: msg]` with both values on the next lines (`  left:  1` / `  right: 2`, strings quoted) |
| `assert_ne(a, b)` / `assert_ne(a, b, msg)` | the same, failing when they are equal (`assert_ne failed: the values are equal[: msg]`) |
| `wait(s)`, `wait_realtime(s)`, `wait_frames(n)`, `wait_until(c)`, `wait_signal(sig)`, `start(f, ...)`, `stop_coroutines()` | coroutines (§8.1) |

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
| | `find(s) -> int` | character index of the first occurrence of `s`, or `-1` |
| | `substring(start: int, end: int) -> str` | characters `start..end` (end excluded); runtime error unless `0 <= start <= end <= len()` |
| | `replace(from: str, to: str) -> str` | every occurrence of `from` replaced; runtime error if `from` is empty |
| | `split(sep: str) -> [str]` | the parts between occurrences of `sep` (`"a,,b".split(",")` is `["a", "", "b"]`); runtime error if `sep` is empty |
| `[T]` | `len()` | `int` |
| | `push(x: T)` | appends |
| | `pop() -> T` | removes the last element; runtime error if empty |
| | `insert(i: int, x: T)` | `0 <= i <= len`, otherwise runtime error |
| | `remove(i: int) -> T` | `0 <= i < len`, otherwise runtime error |
| | `contains(x: T) -> bool` | equality as `==` |
| | `clear()` | removes all elements |
| | `copy() -> [T]` | a deep copy: nested arrays and maps (also inside structs and enums) are copied, so changing the copy never changes the original |
| | `reverse()` | reverses the order of the elements in place |
| | `sort_by(less: fn(T, T) -> bool)` | sorts in place, `less(x, y)` meaning "`x` goes before `y`"; stable (a merge sort) and deterministic for any `less`, which is called O(n log n) times |
| | `map(f: fn(T) -> U) -> [U]` | a new array of `f(x)` for each element, in order |
| | `filter(keep: fn(T) -> bool) -> [T]` | a new array of the elements `keep` accepts |
| | `find(pred: fn(T) -> bool) -> int` | index of the first element `pred` accepts, or `-1` |
| | `any(pred: fn(T) -> bool) -> bool`, `all(pred)` | some / every element accepted (`all` of `[]` is `true`); stop at the first answer |
| | `count(pred: fn(T) -> bool) -> int` | number of elements accepted |
| | `reduce(init: A, f: fn(A, T) -> A) -> A` | `f(...f(f(init, a[0]), a[1])..., a[n-1])` |
| `[str]` | `join(sep: str) -> str` | the elements with `sep` between them |
| `[int]`, `[float]`, `[str]` | `sort()` | sorts the elements in ascending order in place: numbers by value, strings by Unicode code point (`"B" < "a" < "é"`). The sort is stable (elements that are equal, such as `-0.0` and `0.0`, keep their order) and deterministic. A `NaN` element is a runtime error, and the array is left unchanged |
| | `sorted_indices() -> [int]` | the indices of the elements in the order `sort()` would put them (equal elements in ascending index order); the array is not changed. To order other elements (structs, entities) use `sort_by` |
| `{K: V}` | `len()` | `int`, number of entries |
| | `has(k: K) -> bool` | |
| | `get(k: K, default: V) -> V` | the value, or `default` if the key is missing |
| | `set(k: K, v: V)` | inserts or replaces (same as `m[k] = v`) |
| | `remove(k: K) -> bool` | `true` if the key existed |
| | `keys() -> [K]`, `values() -> [V]` | new arrays, in ascending key order |
| | `clear()` | removes all entries |
| | `copy() -> {K: V}` | a deep copy, as for arrays |
| `entity` | `valid()` | `false` only for the invalid entity handle (the host may override `valid` to check liveness) |
| | `send(value)` | queues a message for the entity (when the host enables messages) |

The methods taking a function (`sort_by` to `reduce`) take a lambda (its
parameter types come from the array) or a named function, and are
implemented in Spark as generic functions (§5.13) that the compiler
instantiates per element type: they run as ordinary script code in every
tier, count against the instruction budget, and appear in traces as
`array.map<int, str>` at the location `<builtin>`. The debugger never
stops inside them, so Step Into from such a call enters the lambda.
Hosts can add functions written in Spark to their modules the same way
(`HostRegistry::script_functions`, `docs/spark/abi.md`).

`broadcast(value)` queues a message for every script whose handler accepts
the value's type (when the host enables messages).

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
| `sort()` or `sorted_indices()` on an array holding `NaN` | `sort: element 3 is NaN, which has no order` |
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
| missing map key | `key "b" not found in map (use `has` or `get` with a default)` |
| map too large | `map too large (the limit is 16777216 entries)` |
| zero `for` step | `the step of a `for` loop must not be zero` |
| too many messages | `message limit exceeded: a single call may send at most 1024 messages` |
| message queue full | `message queue full (65536 messages are waiting to be delivered)` |
| a wait outside a coroutine (a host calling a suspending function directly) | `` `wait` can only run in a coroutine: start the function with `start(f)` `` |
| non-finite `wait` | `` `wait` needs a finite number of seconds, got NaN `` |
| `wait_signal` through a handle without an entity | `` `wait_signal` on a handle whose entity is not set (it would wait forever) `` |
| too many coroutines | `too many coroutines (at most 4096 per script instance); is `start` called every frame?` |
| another script's handle | `this coroutine was started by another script: only the script that started a coroutine can stop or query it (...)` |

---

## 11. Limits

| Limit | Value |
|---|---|
| block/expression nesting depth and expression tree height | 128 |
| registers per function, constants per function (each pool) | 65 535 |
| functions, globals and distinct host bindings per module | 65 535 |
| array length | 16 777 216 elements |
| map size | 16 777 216 entries |
| fields per struct, values per enum variant | 255 |
| nesting depth of a struct or enum type (fields, payloads, arrays and maps) | 64 |
| variants per enum | 65 535 |
| modules per compilation (including the script) | 256 |
| import chain length | 32 |
| total source of all modules of a compilation | 64 MiB |
| format string nesting | 8 |
| messages sent per top-level call (default) | 1 024 |
| messages queued on a VM | 65 536 |
| string length produced at run time | 16 MiB |
| diagnostics per compilation | 200 |
| source file size | 8 MiB |
| default instruction budget per top-level call | 10 000 000 (configurable) |
| default allocation budget per top-level call | 256 MiB (configurable) |
| buffered `print` output kept by the VM | 4 MiB (oldest lines dropped) |
| default maximum call depth | 1 024 (configurable) |
| coroutines per script instance | 4 096 |
| type parameters of a generic function or struct | 8 |
| instantiations of one generic function or struct | 64 |

Exceeding a compile-time limit produces a diagnostic, never a crash.

**Cost accounting.** Every instruction costs one unit of the instruction
budget. Operations whose work grows with their input additionally cost one
unit per 64 bytes or elements touched: string concatenation, comparison of
strings, `len`, `contains`, `starts_with`, `ends_with`, `to_upper`,
`to_lower`, `find`, `substring`, `replace`, `split`, `join`, `copy`,
`int(str)`/`float(str)`, `str(x)`/`print` (by output size),
array `insert`, `remove`, `contains`, `clear` and `reverse`, and
`sort`/`sorted_indices` (`n log n` elements, plus the bytes of strings,
for `n` elements). Every string or array the
script creates (including array growth) is charged against the allocation
budget, array elements at their stored size (1 byte per `bool`, 8 per
`int`/`float`/`vec2`/`entity`, 12 per `vec3`, 16 per `quat`, 24 per other
value); the instruction charge for filling or copying arrays counts each
element as 24 bytes whatever its storage. Formatting (`str`, `print`) stops as soon as the result would exceed
the string limit, so it never builds an oversized string. Global initializers
run by one `init_globals` (or hot-reload migration) share a single budget.

---

## 12. Diagnostics

Every diagnostic has a severity (`error` or `warning`), a message, a source
span (byte range plus 1-based line and column, columns counted in Unicode
scalar values) and optional notes, and renders like rustc. Notes that start
with `help: ` render as `= help:`; they carry suggestions:

* **"did you mean"** for misspelled variables, functions, module functions,
  properties, methods, struct fields, enum variants, types and modules
  (edit distance with transpositions, relative to the name's length), plus
  names from other languages (`string` → `str`, `Vector3` → `vec3`,
  `this` → `self`);
* **hints for common mistakes**: `"score: " + score` suggests `str(...)` or
  a format string; `float` where an `int` is expected suggests `int(x)`;
  `if x = 1` suggests `==`; a non-`bool` condition suggests an explicit
  comparison; `null` explains that Spark has no null; `len(xs)` points to
  the method form.

```
error: unknown variable `nope`
 --> scripts/player.spark:2:13
  |
2 |     let a = nope + 1
  |             ^^^^
```

Errors in an imported module are reported at the `import` declaration, with
`path:line:col: message` notes for the module's own errors (at most 10).

Compilation reports **all** syntax errors (the parser recovers at statement
and item boundaries). If the file parses, it then reports all type errors;
expressions that fail to type-check are poisoned so that they do not cause
cascades of follow-up errors. Warnings never fail compilation.
