//! The Spark static type system.
//!
//! Built-in types are plain enum variants. User-declared `struct` and `enum`
//! types are described by shared [`StructType`] / [`EnumType`] descriptors:
//! the compiler creates one descriptor per declaration and every value of the
//! type points at it, which is what lets `print` show field and variant names
//! and lets hosts check a value's type at the boundary.
//!
//! Type identity is **structural**: two descriptors are the same type when
//! they name the same declaration (module path and name) with the same field
//! names and field types. This is what hot reload and cross-script messages
//! need — two scripts that import the same module agree on its types even
//! though each compilation creates its own descriptors — while a change of a
//! struct's layout makes the old and new descriptors different types. A
//! precomputed fingerprint keeps the comparison cheap.

use crate::value::{EnumValue, StructValue, Value};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

/// A Spark type.
///
/// Scalars, vectors, quaternions and entity handles are *value types* stored
/// inline in a VM register. `str`, arrays, maps, structs and enums are
/// reference-counted heap values (see [`Value`](crate::Value)); structs and
/// enums nevertheless have value semantics (copy on write).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    /// No value (`unit`); the return type of functions without `-> T`.
    Unit,
    /// `bool`
    Bool,
    /// `int` — 64-bit signed integer.
    Int,
    /// `float` — 64-bit IEEE-754 float.
    Float,
    /// `str` — immutable UTF-8 string.
    Str,
    /// `vec2` — two `f32` components.
    Vec2,
    /// `vec3` — three `f32` components.
    Vec3,
    /// `quat` — rotation quaternion of four `f32` components.
    Quat,
    /// `entity` — opaque 64-bit handle owned by the host.
    Entity,
    /// `[T]` — growable array with reference semantics.
    Array(Box<Type>),
    /// `{K: V}` — ordered map with reference semantics. Keys are `int`,
    /// `str`, `bool` or `entity`.
    Map(Box<(Type, Type)>),
    /// A user-declared `struct` (value semantics).
    Struct(Rc<StructType>),
    /// A user-declared `enum` (value semantics).
    Enum(Rc<EnumType>),
    /// A script type: a typed handle to the instance of a script (an
    /// imported `.spk` file that declares variables, signals or `pub fn`s)
    /// attached to an entity. Represented at run time as the entity
    /// ([`Value::Entity`]); its members are reached through the host
    /// (see [`HostRegistry::enable_script_handles`](crate::HostRegistry::enable_script_handles)).
    Script(Rc<ScriptType>),
    /// `coroutine` — a handle to a coroutine started with `start(f, ...)`
    /// (see `docs/spark/spec.md`, "Coroutines"). Represented at run time
    /// as an [`Value::Int`] id; `0` (the default) is no coroutine.
    Coroutine,
    /// A function type `fn(int, str) -> bool`: named functions used as
    /// values and lambdas (`fn(x: int) => x * 2`). Represented at run time
    /// as a struct value whose first field identifies the function and
    /// whose other fields hold the captured variables (see
    /// `docs/spark/abi.md`, "Function values").
    Func(Rc<FuncType>),
}

/// Descriptor of a [`Type::Func`]: parameter and result types.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FuncType {
    pub(crate) params: Vec<Type>,
    pub(crate) ret: Type,
}

impl FuncType {
    /// A function type taking `params` and returning `ret` (`unit` for
    /// none).
    #[must_use]
    pub fn new(params: Vec<Type>, ret: Type) -> Self {
        Self { params, ret }
    }

    /// The parameter types.
    #[must_use]
    pub fn params(&self) -> &[Type] {
        &self.params
    }

    /// The result type (`unit` when the function returns nothing).
    #[must_use]
    pub fn ret(&self) -> &Type {
        &self.ret
    }
}

impl fmt::Display for FuncType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("fn(")?;
        for (i, p) in self.params.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{p}")?;
        }
        f.write_str(")")?;
        if self.ret != Type::Unit {
            write!(f, " -> {}", self.ret)?;
        }
        Ok(())
    }
}

/// Name of the field of a function value that identifies the function.
pub(crate) const FN_TAG_FIELD: &str = "fn";
/// Name of the field of a function value that counts how deeply it nests
/// other function values (see `docs/spark/abi.md`, "Function values").
pub(crate) const FN_DEPTH_FIELD: &str = "nesting";

/// Descriptor of a [`Type::Script`]: the script file a handle refers to.
/// Two descriptors are the same type when they name the same file.
#[derive(Clone, Debug)]
pub struct ScriptType {
    pub(crate) path: Rc<str>,
    pub(crate) name: String,
}

impl ScriptType {
    /// The descriptor of the script at `path` (its canonical path, as the
    /// host's import resolver returns it).
    #[must_use]
    pub fn new(path: &str) -> Self {
        if let Some((_, name)) = path.split_once('#') {
            return Self {
                path: Rc::from(path),
                name: name.to_string(),
            };
        }
        let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let name = file.split('.').next().unwrap_or(file).to_string();
        Self {
            path: Rc::from(path),
            name,
        }
    }

    /// The type of handles of the interface `name` declared in the file
    /// `module`: its path is `module#name` (see `check::iface`).
    #[must_use]
    pub fn interface(module: &str, name: &str) -> Self {
        Self {
            path: Rc::from(format!("{module}#{name}").as_str()),
            name: name.to_string(),
        }
    }

    /// Is this the type of an interface's handles (rather than one
    /// script's)?
    #[must_use]
    pub fn is_interface(&self) -> bool {
        self.path.contains('#')
    }

    /// The script's path.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The name the type is shown with: the file stem (`health` for
    /// `scripts/health.spk`).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl PartialEq for ScriptType {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl Eq for ScriptType {}

impl Hash for ScriptType {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.path.hash(state);
    }
}

/// One field of a [`StructType`].
#[derive(Clone, Debug)]
pub struct FieldDef {
    pub(crate) name: Rc<str>,
    pub(crate) ty: Type,
    /// The declared default (a constant) or the type's default.
    pub(crate) default: Value,
    /// The host asset or value type the field was declared with (`icon:
    /// texture`, `tint: color`), like [`ExportInfo::asset`](crate::ExportInfo::asset).
    pub(crate) asset: Option<Rc<str>>,
}

impl FieldDef {
    /// Field name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Field type.
    #[must_use]
    pub fn ty(&self) -> &Type {
        &self.ty
    }

    /// Value used when a struct literal omits the field.
    #[must_use]
    pub fn default(&self) -> &Value {
        &self.default
    }

    /// The host asset or value type the field was declared with
    /// (`texture`, `prefab`, `color`): editors pick its widget by the name;
    /// the field has the type it stands for.
    #[must_use]
    pub fn asset(&self) -> Option<&str> {
        self.asset.as_deref()
    }
}

/// Descriptor of a user-declared `struct` type.
pub struct StructType {
    pub(crate) name: String,
    pub(crate) module: String,
    pub(crate) fields: Vec<FieldDef>,
    pub(crate) fingerprint: u64,
    /// Nesting depth of values of this type (see [`type_depth`]).
    pub(crate) depth: u32,
    /// Values contain an array or map somewhere (they need a deep copy to
    /// share no mutable state).
    pub(crate) has_container: bool,
    /// `==` is defined for the type.
    pub(crate) comparable: bool,
    /// Values can hold a function value (see [`Type::contains_func`]).
    pub(crate) has_func: bool,
    /// Values can hold a function value inside an array or map (see
    /// [`Type::func_in_container`]).
    pub(crate) func_in_container: bool,
}

impl StructType {
    /// Creates a descriptor. `module` is the path of the declaring script.
    pub(crate) fn new(name: String, module: String, fields: Vec<FieldDef>) -> Self {
        let mut h = Fnv::new();
        h.write_str("struct");
        h.write_str(&module);
        h.write_str(&name);
        for f in &fields {
            h.write_str(&f.name);
            h.write_u64(type_fingerprint(&f.ty));
        }
        let fingerprint = h.finish();
        let depth = 1 + fields.iter().map(|f| type_depth(&f.ty)).max().unwrap_or(0);
        let has_container = fields.iter().any(|f| f.ty.has_container());
        let comparable = fields.iter().all(|f| f.ty.is_comparable());
        let has_func = fields.iter().any(|f| f.ty.contains_func());
        let func_in_container = fields.iter().any(|f| f.ty.func_in_container());
        Self {
            name,
            module,
            fields,
            fingerprint,
            depth,
            has_container,
            comparable,
            has_func,
            func_in_container,
        }
    }

    /// The declared name (`Point`).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Path of the module that declares the type.
    #[must_use]
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Fields in declaration order.
    #[must_use]
    pub fn fields(&self) -> &[FieldDef] {
        &self.fields
    }

    /// Index of the field called `name`.
    #[must_use]
    pub fn field_index(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|f| &*f.name == name)
    }

    /// A struct value with every field at its default.
    pub(crate) fn default_value(self: &Rc<Self>) -> Value {
        let fields: Vec<Value> = self.fields.iter().map(field_default).collect();
        Value::Struct(StructValue::new(self, &fields))
    }
}

/// Default of a field: arrays and maps are created fresh so that no two
/// values ever share one.
fn field_default(f: &FieldDef) -> Value {
    match &f.ty {
        Type::Array(_) | Type::Map(..) => f.ty.default_value(),
        _ => f.default.clone(),
    }
}

impl fmt::Debug for StructType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("StructType");
        d.field("name", &self.name).field("module", &self.module);
        let fields: Vec<String> = self
            .fields
            .iter()
            .map(|x| format!("{}: {}", x.name, x.ty))
            .collect();
        d.field("fields", &fields).finish()
    }
}

impl PartialEq for StructType {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
            || (self.fingerprint == other.fingerprint
                && self.name == other.name
                && self.module == other.module
                && self.fields.len() == other.fields.len()
                && self
                    .fields
                    .iter()
                    .zip(&other.fields)
                    .all(|(a, b)| a.name == b.name && same_type(&a.ty, &b.ty)))
    }
}

impl Eq for StructType {}

impl Hash for StructType {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.fingerprint);
    }
}

/// One variant of an [`EnumType`].
#[derive(Clone, Debug)]
pub struct VariantDef {
    pub(crate) name: Rc<str>,
    pub(crate) fields: Vec<Type>,
}

impl VariantDef {
    /// Variant name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Payload types (empty for unit variants).
    #[must_use]
    pub fn fields(&self) -> &[Type] {
        &self.fields
    }
}

/// Descriptor of a user-declared `enum` type.
pub struct EnumType {
    pub(crate) name: String,
    pub(crate) module: String,
    pub(crate) variants: Vec<VariantDef>,
    pub(crate) fingerprint: u64,
    /// Nesting depth of values of this type (see [`type_depth`]).
    pub(crate) depth: u32,
    /// Values contain an array or map somewhere (they need a deep copy to
    /// share no mutable state).
    pub(crate) has_container: bool,
    /// `==` is defined for the type.
    pub(crate) comparable: bool,
    /// Values can hold a function value (see [`Type::contains_func`]).
    pub(crate) has_func: bool,
    /// Values can hold a function value inside an array or map (see
    /// [`Type::func_in_container`]).
    pub(crate) func_in_container: bool,
}

impl EnumType {
    /// Creates a descriptor. `module` is the path of the declaring script.
    pub(crate) fn new(name: String, module: String, variants: Vec<VariantDef>) -> Self {
        let mut h = Fnv::new();
        h.write_str("enum");
        h.write_str(&module);
        h.write_str(&name);
        for v in &variants {
            h.write_str(&v.name);
            h.write_u64(v.fields.len() as u64);
            for t in &v.fields {
                h.write_u64(type_fingerprint(t));
            }
        }
        let fingerprint = h.finish();
        let depth = 1 + variants
            .iter()
            .flat_map(|v| v.fields.iter().map(type_depth))
            .max()
            .unwrap_or(0);
        let has_container = variants
            .iter()
            .any(|v| v.fields.iter().any(Type::has_container));
        let comparable = variants
            .iter()
            .all(|v| v.fields.iter().all(Type::is_comparable));
        let has_func = variants
            .iter()
            .any(|v| v.fields.iter().any(Type::contains_func));
        let func_in_container = variants
            .iter()
            .any(|v| v.fields.iter().any(Type::func_in_container));
        Self {
            name,
            module,
            variants,
            fingerprint,
            depth,
            has_container,
            comparable,
            has_func,
            func_in_container,
        }
    }

    /// The declared name (`State`).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Path of the module that declares the type.
    #[must_use]
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Variants in declaration order (the index is the variant's tag).
    #[must_use]
    pub fn variants(&self) -> &[VariantDef] {
        &self.variants
    }

    /// `true` when no variant carries values (`enum Mode { Idle, Patrol }`):
    /// such an enum can be exported and stored by variant name.
    #[must_use]
    pub fn is_fieldless(&self) -> bool {
        !self.variants.is_empty() && self.variants.iter().all(|v| v.fields.is_empty())
    }

    /// Tag of the variant called `name`.
    #[must_use]
    pub fn variant_index(&self, name: &str) -> Option<usize> {
        self.variants.iter().position(|v| &*v.name == name)
    }

    /// Builds a variant value with the given payload.
    pub(crate) fn make(self: &Rc<Self>, tag: u32, payload: &[Value]) -> Value {
        Value::Enum(EnumValue::new(self, tag, payload))
    }

    /// The first variant with default payload values.
    pub(crate) fn default_value(self: &Rc<Self>) -> Value {
        let payload: Vec<Value> = self
            .variants
            .first()
            .map(|v| v.fields.iter().map(Type::default_value).collect())
            .unwrap_or_default();
        self.make(0, &payload)
    }
}

impl fmt::Debug for EnumType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let variants: Vec<&str> = self.variants.iter().map(|v| &*v.name).collect();
        f.debug_struct("EnumType")
            .field("name", &self.name)
            .field("module", &self.module)
            .field("variants", &variants)
            .finish()
    }
}

impl PartialEq for EnumType {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
            || (self.fingerprint == other.fingerprint
                && self.name == other.name
                && self.module == other.module
                && self.variants.len() == other.variants.len()
                && self.variants.iter().zip(&other.variants).all(|(a, b)| {
                    a.name == b.name
                        && a.fields.len() == b.fields.len()
                        && a.fields.iter().zip(&b.fields).all(|(x, y)| same_type(x, y))
                }))
    }
}

/// Type equality that compares nested struct and enum types by identity
/// (pointer, or fingerprint + module + name) instead of recursively. The
/// fingerprint already covers the nested layout, and a recursive comparison
/// would take exponential time on types whose sub-types are shared (two
/// fields of the same struct type at every level).
fn same_type(a: &Type, b: &Type) -> bool {
    match (a, b) {
        (Type::Struct(x), Type::Struct(y)) => {
            Rc::ptr_eq(x, y)
                || (x.fingerprint == y.fingerprint && x.name == y.name && x.module == y.module)
        }
        (Type::Enum(x), Type::Enum(y)) => {
            Rc::ptr_eq(x, y)
                || (x.fingerprint == y.fingerprint && x.name == y.name && x.module == y.module)
        }
        (Type::Array(x), Type::Array(y)) => same_type(x, y),
        (Type::Map(a), Type::Map(b)) => same_type(&a.0, &b.0) && same_type(&a.1, &b.1),
        _ => a == b,
    }
}

impl Eq for EnumType {}

impl Hash for EnumType {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.fingerprint);
    }
}

/// 64-bit FNV-1a, used for type fingerprints (deterministic on every
/// platform and toolchain).
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
        self.write_bytes(&[0xff]);
    }

    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// How deeply values of a type nest (scalars 1, `[int]` 2, a struct one more
/// than its deepest field). The compiler bounds it, which bounds the
/// recursion of every operation on values (copying, comparing, printing,
/// dropping).
pub(crate) fn type_depth(t: &Type) -> u32 {
    match t {
        Type::Struct(s) => s.depth,
        Type::Enum(e) => e.depth,
        Type::Array(e) => type_depth(e).saturating_add(1),
        Type::Map(kv) => type_depth(&kv.0).max(type_depth(&kv.1)).saturating_add(1),
        Type::Func(f) => f
            .params
            .iter()
            .chain(std::iter::once(&f.ret))
            .map(type_depth)
            .max()
            .unwrap_or(0)
            .saturating_add(1),
        _ => 1,
    }
}

/// Structural fingerprint of a type.
fn type_fingerprint(t: &Type) -> u64 {
    let mut h = Fnv::new();
    match t {
        Type::Struct(s) => return s.fingerprint,
        Type::Enum(e) => return e.fingerprint,
        Type::Script(s) => {
            h.write_str("script");
            h.write_str(&s.path);
        }
        Type::Array(e) => {
            h.write_str("[]");
            h.write_u64(type_fingerprint(e));
        }
        Type::Func(f) => {
            h.write_str("fn");
            for p in &f.params {
                h.write_u64(type_fingerprint(p));
            }
            h.write_str("->");
            h.write_u64(type_fingerprint(&f.ret));
        }
        Type::Map(kv) => {
            h.write_str("{}");
            h.write_u64(type_fingerprint(&kv.0));
            h.write_u64(type_fingerprint(&kv.1));
        }
        other => h.write_str(&other.to_string()),
    }
    h.finish()
}

impl Type {
    /// Convenience constructor for `[elem]`.
    #[must_use]
    pub fn array(elem: Type) -> Type {
        Type::Array(Box::new(elem))
    }

    /// Convenience constructor for `{key: value}`.
    #[must_use]
    pub fn map(key: Type, value: Type) -> Type {
        Type::Map(Box::new((key, value)))
    }

    /// Resolves a named built-in (non-array) type as written in source.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Type> {
        Some(match name {
            "unit" => Type::Unit,
            "bool" => Type::Bool,
            "int" => Type::Int,
            "float" => Type::Float,
            "str" => Type::Str,
            "vec2" => Type::Vec2,
            "vec3" => Type::Vec3,
            "quat" => Type::Quat,
            "entity" => Type::Entity,
            "coroutine" => Type::Coroutine,
            _ => return None,
        })
    }

    /// Names of the built-in named types.
    pub(crate) const BUILTIN_NAMES: &'static [&'static str] = &[
        "unit",
        "bool",
        "int",
        "float",
        "str",
        "vec2",
        "vec3",
        "quat",
        "entity",
        "coroutine",
    ];

    /// Returns `true` for `int` and `float`.
    #[must_use]
    pub fn is_numeric(&self) -> bool {
        matches!(self, Type::Int | Type::Float)
    }

    /// Returns `true` if values of this type are reference counted
    /// (`str`, arrays, maps, structs and enums).
    #[must_use]
    pub fn is_heap(&self) -> bool {
        matches!(
            self,
            Type::Str
                | Type::Array(_)
                | Type::Map(..)
                | Type::Struct(_)
                | Type::Enum(_)
                | Type::Func(_)
        )
    }

    /// Returns `true` if the type may be used as a map key.
    #[must_use]
    pub fn is_map_key(&self) -> bool {
        matches!(self, Type::Int | Type::Str | Type::Bool | Type::Entity)
    }

    /// Returns `true` for types whose values have `x`/`y`/... components.
    #[must_use]
    pub fn component_count(&self) -> Option<u8> {
        match self {
            Type::Vec2 => Some(2),
            Type::Vec3 => Some(3),
            Type::Quat => Some(4),
            _ => None,
        }
    }

    /// Returns the element type of an array type.
    #[must_use]
    pub fn element(&self) -> Option<&Type> {
        match self {
            Type::Array(e) => Some(e),
            _ => None,
        }
    }

    /// Returns `true` if the type can be used for an `export var` directly
    /// (structs whose leaves are exportable are exported field by field).
    /// Enums are exportable when no variant carries values: an editor
    /// shows them as a choice of variant names.
    #[must_use]
    pub fn is_exportable(&self) -> bool {
        match self {
            Type::Bool
            | Type::Int
            | Type::Float
            | Type::Str
            | Type::Vec2
            | Type::Vec3
            | Type::Quat
            | Type::Entity
            | Type::Script(_) => true,
            Type::Enum(e) => e.is_fieldless(),
            _ => false,
        }
    }

    /// Returns `true` for types whose run-time values are entity handles
    /// (`entity` and script types).
    #[must_use]
    pub fn is_entity_like(&self) -> bool {
        matches!(self, Type::Entity | Type::Script(_))
    }

    /// Returns `true` if `==` is defined for the type: scalars, strings,
    /// vectors, quaternions, entities, and structs/enums made only of such
    /// types (arrays and maps cannot be compared).
    #[must_use]
    pub fn is_comparable(&self) -> bool {
        match self {
            Type::Unit | Type::Array(_) | Type::Map(..) | Type::Func(_) => false,
            Type::Struct(s) => s.comparable,
            Type::Enum(e) => e.comparable,
            _ => true,
        }
    }

    /// For a struct or enum that `==` cannot compare, the path to the first
    /// part that prevents it and that part's type: `("items", [int])` or
    /// `("inner.tags", {str: int})`, `("A.0", [int])` for a variant payload.
    #[must_use]
    pub(crate) fn incomparable_part(&self) -> Option<(String, Type)> {
        let (name, ty) = match self {
            Type::Struct(s) if !s.comparable => s
                .fields
                .iter()
                .find(|f| !f.ty.is_comparable())
                .map(|f| (f.name.to_string(), f.ty.clone()))?,
            Type::Enum(e) if !e.comparable => e.variants.iter().find_map(|v| {
                v.fields
                    .iter()
                    .position(|t| !t.is_comparable())
                    .map(|i| (format!("{}.{i}", v.name), v.fields[i].clone()))
            })?,
            _ => return None,
        };
        // Nesting is bounded by the type depth limit.
        match ty.incomparable_part() {
            Some((inner, t)) => Some((format!("{name}.{inner}"), t)),
            None => Some((name, ty)),
        }
    }

    /// Returns `true` if values of the type contain an array or map (so a
    /// copy that shares no mutable state needs a deep copy).
    #[must_use]
    pub fn has_container(&self) -> bool {
        match self {
            Type::Array(_) | Type::Map(..) => true,
            Type::Struct(s) => s.has_container,
            Type::Enum(e) => e.has_container,
            _ => false,
        }
    }

    /// The zero/default value of the type: `0`, `0.0`, `false`, `""`, zero
    /// vectors, the identity quaternion, the invalid entity, an empty array
    /// or map, a struct with every field at its default, or an enum's first
    /// variant (with default payload).
    #[must_use]
    pub fn default_value(&self) -> Value {
        match self {
            Type::Unit => Value::Unit,
            Type::Bool => Value::Bool(false),
            Type::Int => Value::Int(0),
            Type::Float => Value::Float(0.0),
            Type::Str => Value::str(""),
            Type::Vec2 => Value::Vec2(glam::Vec2::ZERO),
            Type::Vec3 => Value::Vec3(glam::Vec3::ZERO),
            Type::Quat => Value::from(glam::Quat::IDENTITY),
            Type::Entity | Type::Script(_) => Value::Entity(crate::INVALID_ENTITY),
            Type::Coroutine => Value::Int(0),
            Type::Array(_) => Value::array(Vec::new()),
            Type::Map(..) => Value::empty_map(),
            Type::Struct(s) => s.default_value(),
            Type::Enum(e) => e.default_value(),
            Type::Func(_) => unset_fn_value(),
        }
    }

    /// Returns `true` if values of the type contain a function value
    /// somewhere (directly, in a field, an element or a payload).
    #[must_use]
    pub fn contains_func(&self) -> bool {
        match self {
            Type::Func(_) => true,
            Type::Array(e) => e.contains_func(),
            Type::Map(kv) => kv.1.contains_func(),
            Type::Struct(s) => s.has_func,
            Type::Enum(e) => e.has_func,
            _ => false,
        }
    }

    /// Returns `true` if values of the type can hold a function value
    /// inside an array or map (directly or through fields). Lambdas
    /// cannot capture such values: a lambda stored in the array it
    /// captured would be a reference cycle.
    #[must_use]
    pub(crate) fn func_in_container(&self) -> bool {
        match self {
            Type::Array(e) => e.contains_func(),
            Type::Map(kv) => kv.1.contains_func(),
            Type::Struct(s) => s.func_in_container,
            Type::Enum(e) => e.func_in_container,
            _ => false,
        }
    }
}

/// The struct type of function values that hold no function: the default
/// of every function type. Calling one is a runtime error.
pub(crate) fn unset_fn_type() -> Rc<StructType> {
    thread_local! {
        static UNSET: Rc<StructType> = Rc::new(StructType::new(
            "fn".to_string(),
            String::new(),
            vec![
                FieldDef {
                    name: Rc::from(FN_TAG_FIELD),
                    ty: Type::Int,
                    default: Value::Int(-1),
                    asset: None,
                },
                FieldDef {
                    name: Rc::from(FN_DEPTH_FIELD),
                    ty: Type::Int,
                    default: Value::Int(0),
                    asset: None,
                },
            ],
        ));
    }
    UNSET.with(Rc::clone)
}

/// A function value that holds no function (see [`unset_fn_type`]).
fn unset_fn_value() -> Value {
    unset_fn_type().default_value()
}

/// `util.Point` for a type declared in `scripts/util.spk`.
fn qualified_name(module: &str, name: &str) -> String {
    let file = module.rsplit('/').next().unwrap_or(module);
    let stem = file.split('.').next().unwrap_or(file);
    if stem.is_empty() {
        name.to_string()
    } else {
        format!("{stem}.{name}")
    }
}

impl Type {
    /// The type's name with script types qualified by their module
    /// (`[util.Point]`), for messages where two types display alike.
    pub(crate) fn qualified(&self) -> String {
        match self {
            Type::Array(e) => format!("[{}]", e.qualified()),
            Type::Map(kv) => format!("{{{}: {}}}", kv.0.qualified(), kv.1.qualified()),
            Type::Struct(s) => qualified_name(&s.module, &s.name),
            Type::Enum(e) => qualified_name(&e.module, &e.name),
            Type::Script(s) => s.path.to_string(),
            Type::Func(ft) => {
                let params: Vec<String> = ft.params.iter().map(Type::qualified).collect();
                if ft.ret == Type::Unit {
                    format!("fn({})", params.join(", "))
                } else {
                    format!("fn({}) -> {}", params.join(", "), ft.ret.qualified())
                }
            }
            other => other.to_string(),
        }
    }

    /// Names for two types in one message: qualified when they would
    /// otherwise print the same (`expected util.P, found other.P`).
    pub(crate) fn distinct_names(a: &Type, b: &Type) -> (String, String) {
        let (x, y) = (a.to_string(), b.to_string());
        if x == y && a != b {
            (a.qualified(), b.qualified())
        } else {
            (x, y)
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Unit => f.write_str("unit"),
            Type::Bool => f.write_str("bool"),
            Type::Int => f.write_str("int"),
            Type::Float => f.write_str("float"),
            Type::Str => f.write_str("str"),
            Type::Vec2 => f.write_str("vec2"),
            Type::Vec3 => f.write_str("vec3"),
            Type::Quat => f.write_str("quat"),
            Type::Entity => f.write_str("entity"),
            Type::Array(e) => write!(f, "[{e}]"),
            Type::Map(kv) => write!(f, "{{{}: {}}}", kv.0, kv.1),
            Type::Struct(s) => f.write_str(&s.name),
            Type::Enum(e) => f.write_str(&e.name),
            Type::Script(s) => f.write_str(&s.name),
            Type::Coroutine => f.write_str("coroutine"),
            Type::Func(ft) => write!(f, "{ft}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for name in Type::BUILTIN_NAMES {
            assert_eq!(Type::from_name(name).unwrap().to_string(), *name);
        }
        assert_eq!(Type::from_name("nope"), None);
        let a = Type::Struct(point("scripts/util.spk", &[("x", Type::Int)]));
        let b = Type::Struct(point("scripts/other.spk", &[("x", Type::Int)]));
        assert_eq!(
            Type::distinct_names(&Type::array(a.clone()), &Type::array(b)),
            ("[util.Point]".to_string(), "[other.Point]".to_string())
        );
        assert_eq!(
            Type::distinct_names(&a, &Type::Int),
            ("Point".to_string(), "int".to_string())
        );
        assert_eq!(Type::array(Type::array(Type::Int)).to_string(), "[[int]]");
        assert_eq!(Type::map(Type::Str, Type::Int).to_string(), "{str: int}");
    }

    #[test]
    fn classification() {
        assert!(Type::Int.is_numeric() && Type::Float.is_numeric());
        assert!(!Type::Vec3.is_numeric());
        assert!(Type::Str.is_heap() && Type::array(Type::Int).is_heap());
        assert!(Type::map(Type::Int, Type::Int).is_heap());
        assert!(!Type::Vec3.is_heap());
        assert_eq!(Type::Quat.component_count(), Some(4));
        assert_eq!(Type::Int.component_count(), None);
        assert_eq!(Type::array(Type::Bool).element(), Some(&Type::Bool));
        assert!(Type::Entity.is_exportable());
        assert!(!Type::array(Type::Int).is_exportable());
        assert!(!Type::Unit.is_exportable());
        assert!(Type::Str.is_map_key() && !Type::Float.is_map_key());
        assert!(!Type::array(Type::Int).is_comparable());
    }

    #[test]
    fn incomparable_parts_are_named() {
        let inner = Type::Struct(point("s.spk", &[("tags", Type::map(Type::Str, Type::Int))]));
        let outer = Type::Struct(point(
            "s.spk",
            &[("x", Type::Int), ("inner", inner.clone())],
        ));
        assert_eq!(
            outer.incomparable_part(),
            Some(("inner.tags".to_string(), Type::map(Type::Str, Type::Int)))
        );
        let ok = Type::Struct(point("s.spk", &[("x", Type::Int)]));
        assert_eq!(ok.incomparable_part(), None);
    }

    fn point(module: &str, fields: &[(&str, Type)]) -> Rc<StructType> {
        Rc::new(StructType::new(
            "Point".into(),
            module.into(),
            fields
                .iter()
                .map(|(n, t)| FieldDef {
                    name: Rc::from(*n),
                    ty: t.clone(),
                    default: t.default_value(),
                    asset: None,
                })
                .collect(),
        ))
    }

    #[test]
    fn struct_identity_is_structural() {
        let a = point("a.spk", &[("x", Type::Float), ("y", Type::Float)]);
        let b = point("a.spk", &[("x", Type::Float), ("y", Type::Float)]);
        let moved = point("b.spk", &[("x", Type::Float), ("y", Type::Float)]);
        let changed = point("a.spk", &[("x", Type::Float), ("z", Type::Float)]);
        assert_eq!(Type::Struct(a.clone()), Type::Struct(b));
        assert_ne!(Type::Struct(a.clone()), Type::Struct(moved));
        assert_ne!(Type::Struct(a.clone()), Type::Struct(changed));
        assert_eq!(Type::Struct(a.clone()).to_string(), "Point");
        assert!(Type::Struct(a.clone()).is_comparable());
        assert_eq!(a.field_index("y"), Some(1));
        let v = Type::Struct(a).default_value();
        assert_eq!(v.to_string(), "Point { x: 0.0, y: 0.0 }");
    }

    #[test]
    fn enum_identity_and_defaults() {
        let mk = |second: &str| {
            Rc::new(EnumType::new(
                "State".into(),
                "m.spk".into(),
                vec![
                    VariantDef {
                        name: Rc::from("Idle"),
                        fields: vec![],
                    },
                    VariantDef {
                        name: Rc::from(second),
                        fields: vec![Type::Entity],
                    },
                ],
            ))
        };
        assert_eq!(Type::Enum(mk("Chase")), Type::Enum(mk("Chase")));
        assert_ne!(Type::Enum(mk("Chase")), Type::Enum(mk("Flee")));
        let e = mk("Chase");
        assert_eq!(e.variant_index("Chase"), Some(1));
        assert_eq!(Type::Enum(e).default_value().to_string(), "State.Idle");
    }

    #[test]
    fn defaults() {
        use crate::Value;
        assert_eq!(Type::Int.default_value(), Value::Int(0));
        assert_eq!(
            Type::Quat.default_value(),
            Value::from(glam::Quat::IDENTITY)
        );
        assert_eq!(
            Type::Entity.default_value(),
            Value::Entity(crate::INVALID_ENTITY)
        );
        assert_eq!(Type::Str.default_value(), Value::str(""));
        assert_eq!(
            Type::map(Type::Str, Type::Int).default_value().to_string(),
            "{}"
        );
    }
}
