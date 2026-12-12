//! Runtime values.
//!
//! [`Value`] is the unit of data stored in VM registers, globals, arrays and
//! passed across the host boundary. Scalars, vectors, quaternions and entity
//! handles are stored inline (no heap allocation). Strings, arrays, maps,
//! structs and enums are reference counted (`Rc`), which gives
//! deterministic, pause-free memory management: memory is released exactly
//! when the last reference goes away.
//!
//! Structs and enums have *value semantics* implemented as copy-on-write:
//! copying one only bumps a reference count, and the first write through a
//! shared reference clones it ([`StructValue::make_mut`]). Arrays and maps
//! keep reference semantics.
//!
//! A struct or enum value is a single heap allocation: the type descriptor
//! (and an enum's tag) followed by the fields inline, as the dynamically
//! sized [`StructValue`] / [`EnumValue`] behind a (fat) `Rc`. Safe Rust
//! cannot allocate such a value of a runtime length directly, so one is
//! built as `Rc<StructValue<[Value; N]>>` for the exact field count `N` and
//! unsized to `Rc<StructValue<[Value]>>`; one constructor exists per
//! possible count (field indices are `u8`, so `N <= 255`, the compiler's
//! limit). Compared with a separate `Box<[Value]>` this halves the
//! allocations per struct, saves the box's 16 bytes and removes one
//! dependent load from every field access.
//!
//! Layout (for machine code that reads values directly): the `Rc` points at
//! the standard `RcInner { strong: usize, weak: usize, value }`, which is
//! `repr(C)`; [`StructValue`] and [`EnumValue`] are `repr(C)` too, so field
//! `i` of a struct is at byte `16 + 8 + 24 * i` of the allocation (after
//! the counts and the `Rc<StructType>`), and payload value `i` of an enum
//! is at `16 + 16 + 24 * i` (after the counts, the `Rc<EnumType>` and the
//! `u32` tag with its padding). The fat pointer's length is the field
//! count.
//!
//! Arrays store plain elements unboxed; see [`crate::array`].
//!
//! Spark's static types guarantee that no value can (directly or
//! indirectly) contain itself: an array or map only holds values of a
//! strictly smaller type, and the compiler rejects recursive struct and enum
//! declarations. Reference cycles — and therefore leaks — are impossible.

pub use crate::array::{Array, ArrayKind, ArrayRef};
use crate::map::SparkMap;
use crate::types::{EnumType, StructType, Type};
use glam::{Quat, Vec2, Vec3};
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

/// The handle value that denotes "no entity" (the default value of an
/// `entity` variable). `e.valid()` is `false` exactly for this handle unless
/// the host overrides `valid`.
pub const INVALID_ENTITY: u64 = 0;

// Registers, array elements and struct fields are `Value`s, so their size
// is the interpreter's memory traffic: numbers, vectors, quaternions and
// handles stay inline in 24 bytes.
const _: () = assert!(size_of::<Value>() <= 24);
const _: () = assert!(align_of::<Value>() == 8);

/// A quaternion as a [`Value`] stores it: `x, y, z, w` without the 16-byte
/// alignment of the SIMD [`glam::Quat`], which would round every `Value` up
/// from 24 to 32 bytes. Convert with [`PackedQuat::get`] and `From<Quat>`;
/// the products scripts use are implemented directly.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct PackedQuat {
    /// The `x` component (vector part).
    pub x: f32,
    /// The `y` component (vector part).
    pub y: f32,
    /// The `z` component (vector part).
    pub z: f32,
    /// The `w` component (scalar part).
    pub w: f32,
}

impl PackedQuat {
    /// The identity rotation.
    pub const IDENTITY: PackedQuat = PackedQuat {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    /// Unpacks the quaternion.
    #[inline]
    #[must_use]
    pub fn get(self) -> Quat {
        Quat::from_xyzw(self.x, self.y, self.z, self.w)
    }
}

impl Default for PackedQuat {
    fn default() -> Self {
        PackedQuat::IDENTITY
    }
}

impl From<Quat> for PackedQuat {
    #[inline]
    fn from(q: Quat) -> Self {
        PackedQuat {
            x: q.x,
            y: q.y,
            z: q.z,
            w: q.w,
        }
    }
}

impl From<PackedQuat> for Quat {
    #[inline]
    fn from(q: PackedQuat) -> Self {
        q.get()
    }
}

impl std::ops::Mul for PackedQuat {
    type Output = PackedQuat;
    /// Composes two rotations (`glam::Quat` multiplication).
    #[inline]
    fn mul(self, rhs: PackedQuat) -> PackedQuat {
        (self.get() * rhs.get()).into()
    }
}

impl std::ops::Mul<Vec3> for PackedQuat {
    type Output = Vec3;
    /// Rotates a vector.
    #[inline]
    fn mul(self, rhs: Vec3) -> Vec3 {
        self.get() * rhs
    }
}

/// Shared, mutable map storage. Iteration is in ascending key order, which
/// keeps every map operation deterministic.
pub type MapRef = Rc<RefCell<SparkMap>>;

/// A map key: an `int`, `str`, `bool` or `entity` value.
///
/// Keys of one map always have the same kind (the compiler enforces it);
/// across kinds the order is bool < int < str < entity. Strings compare
/// byte-wise.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MapKey {
    /// A `bool` key.
    Bool(bool),
    /// An `int` key.
    Int(i64),
    /// A `str` key.
    Str(Rc<str>),
    /// An `entity` key.
    Entity(u64),
}

impl MapKey {
    /// Converts a value usable as a key (`int`, `str`, `bool`, `entity`).
    #[must_use]
    pub fn new(value: Value) -> Option<MapKey> {
        MapKey::from_value(&value)
    }

    /// Like [`MapKey::new`], without consuming the value.
    #[must_use]
    pub fn from_value(value: &Value) -> Option<MapKey> {
        Some(match value {
            Value::Bool(b) => MapKey::Bool(*b),
            Value::Int(i) => MapKey::Int(*i),
            Value::Str(s) => MapKey::Str(Rc::clone(s)),
            Value::Entity(e) => MapKey::Entity(*e),
            _ => return None,
        })
    }

    /// The key as a value.
    #[must_use]
    pub fn to_value(&self) -> Value {
        match self {
            MapKey::Bool(b) => Value::Bool(*b),
            MapKey::Int(i) => Value::Int(*i),
            MapKey::Str(s) => Value::Str(Rc::clone(s)),
            MapKey::Entity(e) => Value::Entity(*e),
        }
    }
}

/// The payload of a struct value: its type and its fields in declaration
/// order, in one allocation (see the module docs). Hosts see it as
/// `StructValue` (= `StructValue<[Value]>`); the parameter only exists so
/// that values can be built at their exact size.
#[repr(C)]
pub struct StructValue<F: ?Sized = [Value]> {
    pub(crate) ty: Rc<StructType>,
    pub(crate) fields: F,
}

impl StructValue {
    /// A struct of type `ty` with copies of `fields` (in declaration order).
    /// More than 255 fields (beyond the compiler's limit) are cut off.
    pub(crate) fn new(ty: &Rc<StructType>, fields: &[Value]) -> Rc<StructValue> {
        let fields = fields.get(..MAX_INLINE).unwrap_or(fields);
        alloc_struct(Rc::clone(ty), fields)
    }

    /// The fields of the struct in `this` for writing, cloning the struct
    /// first if it is shared (copy on write).
    pub(crate) fn make_mut(this: &mut Rc<StructValue>) -> &mut [Value] {
        if Rc::get_mut(this).is_none() {
            *this = StructValue::new(&this.ty, &this.fields);
        }
        match Rc::get_mut(this) {
            Some(s) => &mut s.fields,
            None => &mut [],
        }
    }

    /// The struct's type.
    #[must_use]
    pub fn ty(&self) -> &Rc<StructType> {
        &self.ty
    }

    /// Field values in declaration order.
    #[must_use]
    pub fn fields(&self) -> &[Value] {
        &self.fields
    }

    /// The value of the field called `name`.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields.get(self.ty.field_index(name)?)
    }
}

impl fmt::Debug for StructValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_struct(self, f)
    }
}

/// The payload of an enum value: its type, the variant's tag (index) and the
/// variant's payload, in one allocation (see the module docs). Hosts see it
/// as `EnumValue` (= `EnumValue<[Value]>`).
#[repr(C)]
pub struct EnumValue<P: ?Sized = [Value]> {
    pub(crate) ty: Rc<EnumType>,
    pub(crate) tag: u32,
    pub(crate) payload: P,
}

impl EnumValue {
    /// Variant `tag` of `ty` with copies of `payload`. More than 255 values
    /// (beyond the compiler's limit) are cut off.
    pub(crate) fn new(ty: &Rc<EnumType>, tag: u32, payload: &[Value]) -> Rc<EnumValue> {
        let payload = payload.get(..MAX_INLINE).unwrap_or(payload);
        alloc_enum(Rc::clone(ty), tag, payload)
    }

    /// The enum's type.
    #[must_use]
    pub fn ty(&self) -> &Rc<EnumType> {
        &self.ty
    }

    /// Index of the variant in the enum declaration.
    #[must_use]
    pub fn tag(&self) -> u32 {
        self.tag
    }

    /// Name of the variant.
    #[must_use]
    pub fn variant(&self) -> &str {
        self.ty
            .variants
            .get(self.tag as usize)
            .map_or("?", |v| &*v.name)
    }

    /// Payload values (empty for unit variants).
    #[must_use]
    pub fn payload(&self) -> &[Value] {
        &self.payload
    }
}

impl fmt::Debug for EnumValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_enum(self, f)
    }
}

/// Largest field (or payload) count a struct (or enum) value can have.
const MAX_INLINE: usize = 255;

/// A struct of `N` fields, copied from the first `N` values of `src`,
/// unsized. Only this allocation depends on `N`. The fields are cloned
/// straight into the new allocation: building the value from a `unit`-filled
/// array and overwriting it field by field wrote every slot twice.
fn sized_struct<const N: usize>(ty: Rc<StructType>, src: &[Value]) -> Rc<StructValue> {
    let fields = match src.first_chunk::<N>() {
        Some(a) => a.clone(),
        // `alloc_struct` picks `N` from the slice's length.
        None => [const { Value::Unit }; N],
    };
    Rc::new(StructValue { ty, fields })
}

/// An enum value of `N` payload values copied from `src`, unsized (see
/// [`sized_struct`]).
fn sized_enum<const N: usize>(ty: Rc<EnumType>, tag: u32, src: &[Value]) -> Rc<EnumValue> {
    let payload = match src.first_chunk::<N>() {
        Some(a) => a.clone(),
        None => [const { Value::Unit }; N],
    };
    Rc::new(EnumValue { ty, tag, payload })
}

/// Defines `alloc_struct` and `alloc_enum`, which pick the constructor for
/// the slice's length (one per count in `0..=MAX_INLINE`) and build it from the slice.
macro_rules! sized_ctors {
    ($($n:literal)*) => {
        fn alloc_struct(ty: Rc<StructType>, fields: &[Value]) -> Rc<StructValue> {
            match fields.len() {
                $($n => sized_struct::<$n>(ty, fields),)*
                _ => sized_struct::<MAX_INLINE>(ty, fields),
            }
        }

        fn alloc_enum(ty: Rc<EnumType>, tag: u32, payload: &[Value]) -> Rc<EnumValue> {
            match payload.len() {
                $($n => sized_enum::<$n>(ty, tag, payload),)*
                _ => sized_enum::<MAX_INLINE>(ty, tag, payload),
            }
        }
    };
}

sized_ctors!(
    0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31
    32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63
    64 65 66 67 68 69 70 71 72 73 74 75 76 77 78 79 80 81 82 83 84 85 86 87 88 89 90 91 92 93 94 95
    96 97 98 99 100 101 102 103 104 105 106 107 108 109 110 111 112 113 114 115 116 117 118 119 120
    121 122 123 124 125 126 127 128 129 130 131 132 133 134 135 136 137 138 139 140 141 142 143 144
    145 146 147 148 149 150 151 152 153 154 155 156 157 158 159 160 161 162 163 164 165 166 167 168
    169 170 171 172 173 174 175 176 177 178 179 180 181 182 183 184 185 186 187 188 189 190 191 192
    193 194 195 196 197 198 199 200 201 202 203 204 205 206 207 208 209 210 211 212 213 214 215 216
    217 218 219 220 221 222 223 224 225 226 227 228 229 230 231 232 233 234 235 236 237 238 239 240
    241 242 243 244 245 246 247 248 249 250 251 252 253 254
);

/// Formats a struct the way `print` shows it.
fn fmt_struct(s: &StructValue, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&s.ty.name)?;
    if s.fields.is_empty() {
        return f.write_str(" {}");
    }
    f.write_str(" { ")?;
    for (i, (def, v)) in s.ty.fields.iter().zip(s.fields.iter()).enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        f.write_str(&def.name)?;
        f.write_str(": ")?;
        v.fmt_inner(f, true)?;
    }
    f.write_str(" }")
}

/// Formats an enum value the way `print` shows it.
fn fmt_enum(e: &EnumValue, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{}.{}", e.ty.name, e.variant())?;
    if e.payload.is_empty() {
        return Ok(());
    }
    f.write_str("(")?;
    for (i, v) in e.payload.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        v.fmt_inner(f, true)?;
    }
    f.write_str(")")
}

/// A Spark runtime value.
///
/// With the native-code tier (`crate::jit`, feature `jit`) the layout is
/// defined (`repr(C, u8)`): a one-byte tag — the variant's position below,
/// from `Unit` = 0 to `Enum` = 12 — followed by the payload at offset 8.
/// Machine code reads and writes tags and plain-data payloads of register
/// slots directly, so the variant order is part of its contract; the
/// variants that own a heap object are exactly those with a tag of 8 or
/// more.
///
/// Without the tier the compiler chooses the layout: on array-heavy code
/// it is several percent faster in the interpreter than `repr(C, u8)`, and
/// a build without the JIT keeps the interpreter exactly as it was. (With
/// the tier, `repr(u8)` — vectors at offset 4 — was measured too: faster
/// on some benchmarks, slower on others; see `docs/spark/jit.md`.)
#[derive(Clone, Debug, Default)]
#[cfg_attr(spark_jit, repr(C, u8))]
pub enum Value {
    /// The `unit` value.
    #[default]
    Unit,
    /// `bool`
    Bool(bool),
    /// `int`
    Int(i64),
    /// `float`
    Float(f64),
    /// `vec2`
    Vec2(Vec2),
    /// `vec3`
    Vec3(Vec3),
    /// `quat` (see [`PackedQuat`]).
    Quat(PackedQuat),
    /// `entity` handle (opaque to Spark).
    Entity(u64),
    /// `str` (immutable, shared).
    Str(Rc<str>),
    /// `[T]` (mutable, shared by reference).
    Array(ArrayRef),
    /// `{K: V}` (mutable, shared by reference).
    Map(MapRef),
    /// A struct (value semantics, copy on write).
    Struct(Rc<StructValue>),
    /// An enum variant (value semantics, copy on write).
    Enum(Rc<EnumValue>),
}

impl Value {
    /// Returns `true` for the variants that own a reference-counted heap
    /// object (and so have a destructor): strings, arrays, maps, structs
    /// and enums. Scalars, vectors, quaternions and entities are plain data.
    #[inline]
    pub(crate) fn owns_heap(&self) -> bool {
        matches!(
            self,
            Value::Str(_) | Value::Array(_) | Value::Map(_) | Value::Struct(_) | Value::Enum(_)
        )
    }

    /// Creates a string value.
    #[must_use]
    pub fn str(s: &str) -> Value {
        Value::Str(Rc::from(s))
    }

    /// Creates an array value from elements. Elements that are all of one
    /// plain kind (`bool`, `int`, `float`, `vec2`, `vec3`, `quat`,
    /// `entity`) are stored unboxed (see [`Array`]).
    #[must_use]
    pub fn array(items: Vec<Value>) -> Value {
        Value::from_array(Array::from_values(items))
    }

    /// Creates an array value with the given storage.
    #[must_use]
    pub fn from_array(array: Array) -> Value {
        Value::Array(Rc::new(RefCell::new(array)))
    }

    /// Creates an empty map value.
    #[must_use]
    pub fn empty_map() -> Value {
        Value::Map(Rc::new(RefCell::new(SparkMap::new())))
    }

    /// Creates a map value from `(key, value)` pairs. Pairs whose key is not
    /// a valid [`MapKey`] are skipped; later duplicates replace earlier ones.
    #[must_use]
    pub fn map(entries: impl IntoIterator<Item = (Value, Value)>) -> Value {
        let map = entries
            .into_iter()
            .filter_map(|(k, v)| Some((MapKey::new(k)?, v)))
            .collect();
        Value::Map(Rc::new(RefCell::new(map)))
    }

    /// Creates a value of the script struct type `ty` (as hosts see it in
    /// the type a generic function is instantiated at) with `fields` in
    /// declaration order. Returns `None` unless there is one field value per
    /// field and each [matches](Value::matches_type) its field's type.
    #[must_use]
    pub fn new_struct(ty: &Rc<StructType>, fields: &[Value]) -> Option<Value> {
        let ok = fields.len() == ty.fields.len()
            && fields
                .iter()
                .zip(&ty.fields)
                .all(|(v, f)| v.matches_type(&f.ty));
        ok.then(|| Value::Struct(StructValue::new(ty, fields)))
    }

    /// Creates variant `variant` (its index in the declaration) of the
    /// script enum type `ty` with `payload`. Returns `None` unless the
    /// variant exists and `payload` matches its field types.
    #[must_use]
    pub fn new_enum(ty: &Rc<EnumType>, variant: usize, payload: &[Value]) -> Option<Value> {
        let def = ty.variants.get(variant)?;
        let ok = payload.len() == def.fields.len()
            && payload
                .iter()
                .zip(&def.fields)
                .all(|(v, t)| v.matches_type(t));
        let tag = u32::try_from(variant).ok()?;
        ok.then(|| Value::Enum(EnumValue::new(ty, tag, payload)))
    }

    /// Returns the `bool` payload.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the `int` payload.
    #[must_use]
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the `float` payload (strict: an `Int` returns `None`).
    #[must_use]
    pub fn as_float(&self) -> Option<f64> {
        match self {
            Value::Float(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the `vec2` payload.
    #[must_use]
    pub fn as_vec2(&self) -> Option<Vec2> {
        match self {
            Value::Vec2(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the `vec3` payload.
    #[must_use]
    pub fn as_vec3(&self) -> Option<Vec3> {
        match self {
            Value::Vec3(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the `quat` payload.
    #[must_use]
    pub fn as_quat(&self) -> Option<Quat> {
        match self {
            Value::Quat(v) => Some(v.get()),
            _ => None,
        }
    }

    /// Returns the `entity` handle.
    #[must_use]
    pub fn as_entity(&self) -> Option<u64> {
        match self {
            Value::Entity(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the string payload.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Returns the shared array storage.
    #[must_use]
    pub fn as_array(&self) -> Option<&ArrayRef> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    /// Returns the shared map storage.
    #[must_use]
    pub fn as_map(&self) -> Option<&MapRef> {
        match self {
            Value::Map(m) => Some(m),
            _ => None,
        }
    }

    /// Returns the struct payload.
    #[must_use]
    pub fn as_struct(&self) -> Option<&StructValue> {
        match self {
            Value::Struct(s) => Some(s),
            _ => None,
        }
    }

    /// Returns the enum payload.
    #[must_use]
    pub fn as_enum(&self) -> Option<&EnumValue> {
        match self {
            Value::Enum(e) => Some(e),
            _ => None,
        }
    }

    /// Returns `true` for [`Value::Unit`].
    #[must_use]
    pub fn is_unit(&self) -> bool {
        matches!(self, Value::Unit)
    }

    /// Short name of the value's runtime kind (`"int"`, `"array"`, ...).
    #[must_use]
    pub fn kind_name(&self) -> &'static str {
        match self {
            Value::Unit => "unit",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Vec2(_) => "vec2",
            Value::Vec3(_) => "vec3",
            Value::Quat(_) => "quat",
            Value::Entity(_) => "entity",
            Value::Str(_) => "str",
            Value::Array(_) => "array",
            Value::Map(_) => "map",
            Value::Struct(_) => "struct",
            Value::Enum(_) => "enum",
        }
    }

    /// Checks the value's variant against `ty` without inspecting array or
    /// map elements. Struct and enum values are checked against the type
    /// descriptor (a pointer comparison when both come from the same
    /// compilation, otherwise a fingerprint and layout comparison).
    #[must_use]
    pub fn shallow_matches(&self, ty: &Type) -> bool {
        match (self, ty) {
            (Value::Struct(s), Type::Struct(t)) => *s.ty == **t,
            // A function value (see `check::lambda`): any function's.
            (Value::Struct(s), Type::Func(_)) => {
                s.ty.name == "fn"
                    && s.ty
                        .fields
                        .first()
                        .is_some_and(|f| &*f.name == crate::types::FN_TAG_FIELD)
            }
            (Value::Enum(e), Type::Enum(t)) => *e.ty == **t,
            _ => matches!(
                (self, ty),
                (Value::Unit, Type::Unit)
                    | (Value::Bool(_), Type::Bool)
                    | (Value::Int(_), Type::Int | Type::Coroutine)
                    | (Value::Float(_), Type::Float)
                    | (Value::Vec2(_), Type::Vec2)
                    | (Value::Vec3(_), Type::Vec3)
                    | (Value::Quat(_), Type::Quat)
                    | (Value::Entity(_), Type::Entity | Type::Script(_))
                    | (Value::Str(_), Type::Str)
                    | (Value::Array(_), Type::Array(_))
                    | (Value::Map(_), Type::Map(..))
            ),
        }
    }

    /// Checks the value against `ty`, recursively checking array and map
    /// elements. (The fields of struct and enum values were type checked
    /// when the value was built, so only their type is compared.)
    #[must_use]
    pub fn matches_type(&self, ty: &Type) -> bool {
        match (self, ty) {
            (Value::Array(items), Type::Array(elem)) => match items.try_borrow() {
                Ok(items) => match &*items {
                    Array::Values(v) => v.iter().all(|v| v.matches_type(elem)),
                    typed => {
                        typed.is_empty()
                            || matches!(
                                (typed.kind(), &**elem),
                                (ArrayKind::Bool, Type::Bool)
                                    | (ArrayKind::Int, Type::Int | Type::Coroutine)
                                    | (ArrayKind::Float, Type::Float)
                                    | (ArrayKind::Vec2, Type::Vec2)
                                    | (ArrayKind::Vec3, Type::Vec3)
                                    | (ArrayKind::Quat, Type::Quat)
                                    | (ArrayKind::Entity, Type::Entity | Type::Script(_))
                            )
                    }
                },
                Err(_) => false,
            },
            (Value::Map(map), Type::Map(kv)) => match map.try_borrow() {
                Ok(map) => map
                    .iter_unordered()
                    .all(|(key, val)| key.fits(&kv.0) && val.matches_type(&kv.1)),
                Err(_) => false,
            },
            _ => self.shallow_matches(ty),
        }
    }

    /// Returns `true` if the value contains an array or map, i.e. a copy that
    /// shares no mutable state with it needs [`Value::deep_clone`].
    #[must_use]
    pub fn needs_deep_copy(&self) -> bool {
        match self {
            Value::Array(_) | Value::Map(_) => true,
            Value::Struct(s) => s.ty.has_container,
            Value::Enum(e) => e.ty.has_container,
            _ => false,
        }
    }

    /// A copy that shares no mutable state with `self`: arrays and maps are
    /// copied recursively, and so are the structs and enums that hold them.
    /// Structs and enums without arrays or maps are immutable (copy on
    /// write), so they are shared. Used for hot-reload migration and
    /// cross-entity messages.
    #[must_use]
    pub fn deep_clone(&self) -> Value {
        if !self.needs_deep_copy() {
            return self.clone();
        }
        match self {
            Value::Array(items) => match items.try_borrow() {
                Ok(items) => match &*items {
                    Array::Values(v) => {
                        Value::from_array(Array::Values(v.iter().map(Value::deep_clone).collect()))
                    }
                    typed => Value::from_array(typed.clone()),
                },
                Err(_) => self.clone(),
            },
            Value::Map(map) => match map.try_borrow() {
                Ok(map) => Value::Map(Rc::new(RefCell::new(map.map_values(Value::deep_clone)))),
                Err(_) => self.clone(),
            },
            Value::Struct(s) => {
                let fields: Vec<Value> = s.fields.iter().map(Value::deep_clone).collect();
                Value::Struct(StructValue::new(&s.ty, &fields))
            }
            Value::Enum(e) => {
                let payload: Vec<Value> = e.payload.iter().map(Value::deep_clone).collect();
                Value::Enum(EnumValue::new(&e.ty, e.tag, &payload))
            }
            other => other.clone(),
        }
    }

    /// Approximate number of bytes [`Value::deep_clone`] allocates, or a
    /// number larger than `limit` as soon as the count exceeds it (so the
    /// walk itself never does more than about `limit / 24` steps). Used to
    /// charge allocation budgets before copying (see [`Value::deep_cost`]).
    #[cfg(test)]
    pub(crate) fn deep_size(&self, limit: usize) -> usize {
        self.deep_cost(limit).heap
    }

    /// The cost of [`Value::deep_clone`]: the bytes it allocates (`heap`,
    /// counting unboxed array elements at their real size) and the work of
    /// filling them (`work`, which counts every element and field as one
    /// 24-byte value slot whatever its storage, so that instruction charges
    /// do not depend on the storage kind). The walk stops as soon as `heap`
    /// exceeds `limit`.
    pub(crate) fn deep_cost(&self, limit: usize) -> DeepCost {
        let mut cost = DeepCost::default();
        self.add_deep_cost(limit, &mut cost);
        cost
    }

    fn add_deep_cost(&self, limit: usize, cost: &mut DeepCost) {
        if cost.heap > limit || !self.needs_deep_copy() {
            return;
        }
        let slot = size_of::<Value>();
        let mut walk = |n: usize, items: &mut dyn Iterator<Item = &Value>| {
            cost.add(n.saturating_mul(slot), n.saturating_mul(slot));
            for v in items {
                if cost.heap > limit {
                    return;
                }
                if let Value::Str(s) = v {
                    cost.add(s.len(), s.len());
                } else {
                    v.add_deep_cost(limit, cost);
                }
            }
        };
        match self {
            Value::Array(items) => {
                if let Ok(items) = items.try_borrow() {
                    match &*items {
                        Array::Values(v) => walk(v.len(), &mut v.iter()),
                        typed => cost.add(typed.heap_bytes(), typed.len().saturating_mul(slot)),
                    }
                }
            }
            Value::Map(map) => {
                if let Ok(map) = map.try_borrow() {
                    walk(map.len() * 2, &mut map.iter_unordered().map(|(_, v)| v));
                }
            }
            Value::Struct(s) => walk(s.fields.len(), &mut s.fields.iter()),
            Value::Enum(e) => walk(e.payload.len(), &mut e.payload.iter()),
            _ => {}
        }
    }

    /// Compares like `==`, visiting at most `*steps` values (strings count
    /// one step per 64 bytes). Shared sub-values are recognized by pointer
    /// and not walked. Returns `None` if the step budget ran out; `*steps`
    /// is reduced by the work done.
    pub(crate) fn eq_bounded(&self, other: &Value, steps: &mut u64) -> Option<bool> {
        if *steps == 0 {
            return None;
        }
        *steps -= 1;
        let all = |a: &[Value], b: &[Value], steps: &mut u64| -> Option<bool> {
            if a.len() != b.len() {
                return Some(false);
            }
            for (x, y) in a.iter().zip(b) {
                if !x.eq_bounded(y, steps)? {
                    return Some(false);
                }
            }
            Some(true)
        };
        match (self, other) {
            (Value::Str(a), Value::Str(b)) => {
                let work = (a.len().min(b.len()) / 64) as u64;
                if *steps < work {
                    *steps = 0;
                    return None;
                }
                *steps -= work;
                Some(a == b)
            }
            (Value::Struct(a), Value::Struct(b)) => {
                if Rc::ptr_eq(a, b) {
                    return Some(true);
                }
                if a.ty != b.ty {
                    return Some(false);
                }
                all(&a.fields, &b.fields, steps)
            }
            (Value::Enum(a), Value::Enum(b)) => {
                if Rc::ptr_eq(a, b) {
                    return Some(true);
                }
                if a.ty != b.ty || a.tag != b.tag {
                    return Some(false);
                }
                all(&a.payload, &b.payload, steps)
            }
            (Value::Array(a), Value::Array(b)) => {
                if Rc::ptr_eq(a, b) {
                    return Some(true);
                }
                match (a.try_borrow(), b.try_borrow()) {
                    (Ok(a), Ok(b)) => match (&*a, &*b) {
                        (Array::Values(a), Array::Values(b)) => all(a, b, steps),
                        (a, b) => {
                            // Typed elements are plain data: one step each,
                            // like the values they stand for.
                            if a.len() != b.len() {
                                return Some(false);
                            }
                            for (x, y) in a.iter().zip(b.iter()) {
                                if !x.eq_bounded(&y, steps)? {
                                    return Some(false);
                                }
                            }
                            Some(true)
                        }
                    },
                    _ => Some(false),
                }
            }
            (Value::Map(a), Value::Map(b)) => {
                if Rc::ptr_eq(a, b) {
                    return Some(true);
                }
                match (a.try_borrow(), b.try_borrow()) {
                    (Ok(a), Ok(b)) => {
                        if a.len() != b.len() {
                            return Some(false);
                        }
                        for ((ka, va), (kb, vb)) in a.iter().zip(b.iter()) {
                            if ka != kb || !va.eq_bounded(vb, steps)? {
                                return Some(false);
                            }
                        }
                        Some(true)
                    }
                    _ => Some(false),
                }
            }
            _ => Some(self == other),
        }
    }

    /// Converts the value to `ty` if it matches, widening `Int` to `Float`
    /// when a `float` is expected. Used at the host boundary.
    #[must_use]
    pub fn coerce_to(self, ty: &Type) -> Option<Value> {
        match (self, ty) {
            #[allow(clippy::cast_precision_loss)]
            (Value::Int(v), Type::Float) => Some(Value::Float(v as f64)),
            (v, ty) if v.matches_type(ty) => Some(v),
            _ => None,
        }
    }

    /// [`Value::coerce_to`] for exported variables: also turns a `str`
    /// naming a variant into that variant of a payload-free enum, the form
    /// editors and scene files store enum exports in (names survive
    /// reordering the declaration).
    #[must_use]
    pub fn coerce_export(self, ty: &Type) -> Option<Value> {
        match (self, ty) {
            (Value::Str(name), Type::Enum(e)) if e.is_fieldless() => {
                Value::new_enum(e, e.variant_index(&name)?, &[])
            }
            (v, ty) => v.coerce_to(ty),
        }
    }

    /// The name a payload-free enum value is stored under ([`Value::coerce_export`]
    /// reads it back); `None` for other values.
    #[must_use]
    pub fn export_variant_name(&self) -> Option<&str> {
        match self {
            Value::Enum(e) if e.payload().is_empty() => Some(e.variant()),
            _ => None,
        }
    }

    /// Appends the [`Display`](fmt::Display) form of the value to `out`,
    /// stopping as soon as `out` would exceed `limit` bytes. Returns `false`
    /// if the limit was hit (`out` then holds a truncated prefix). This
    /// never allocates more than `limit` bytes, even for arrays containing
    /// huge strings.
    pub(crate) fn write_bounded(&self, out: &mut String, limit: usize) -> bool {
        struct Bounded<'a> {
            out: &'a mut String,
            limit: usize,
        }
        impl fmt::Write for Bounded<'_> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                if self.out.len() + s.len() > self.limit {
                    return Err(fmt::Error);
                }
                self.out.push_str(s);
                Ok(())
            }
        }
        fmt::write(&mut Bounded { out, limit }, format_args!("{self}")).is_ok()
    }

    fn fmt_inner(&self, f: &mut fmt::Formatter<'_>, quoted: bool) -> fmt::Result {
        match self {
            Value::Unit => f.write_str("()"),
            Value::Bool(v) => write!(f, "{v}"),
            Value::Int(v) => write!(f, "{v}"),
            Value::Float(v) => write!(f, "{v:?}"),
            Value::Vec2(v) => write!(f, "vec2({:?}, {:?})", v.x, v.y),
            Value::Vec3(v) => write!(f, "vec3({:?}, {:?}, {:?})", v.x, v.y, v.z),
            Value::Quat(q) => write!(f, "quat({:?}, {:?}, {:?}, {:?})", q.x, q.y, q.z, q.w),
            Value::Entity(e) => write!(f, "entity({e})"),
            Value::Str(s) if quoted => write!(f, "{:?}", &**s),
            Value::Str(s) => f.write_str(s),
            Value::Array(items) => {
                let Ok(items) = items.try_borrow() else {
                    return f.write_str("[<borrowed>]");
                };
                f.write_str("[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    item.fmt_inner(f, true)?;
                }
                f.write_str("]")
            }
            Value::Map(map) => {
                let Ok(map) = map.try_borrow() else {
                    return f.write_str("{<borrowed>}");
                };
                f.write_str("{")?;
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    k.to_value().fmt_inner(f, true)?;
                    f.write_str(": ")?;
                    v.fmt_inner(f, true)?;
                }
                f.write_str("}")
            }
            Value::Struct(s) => fmt_struct(s, f),
            Value::Enum(e) => fmt_enum(e, f),
        }
    }
}

/// See [`Value::deep_cost`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeepCost {
    /// Bytes allocated.
    pub(crate) heap: usize,
    /// Bytes of work, counting every element as a 24-byte slot.
    pub(crate) work: usize,
}

impl DeepCost {
    fn add(&mut self, heap: usize, work: usize) {
        self.heap = self.heap.saturating_add(heap);
        self.work = self.work.saturating_add(work);
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Unit, Value::Unit) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b,
            (Value::Vec2(a), Value::Vec2(b)) => a == b,
            (Value::Vec3(a), Value::Vec3(b)) => a == b,
            (Value::Quat(a), Value::Quat(b)) => a == b,
            (Value::Entity(a), Value::Entity(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                match (a.try_borrow(), b.try_borrow()) {
                    (Ok(a), Ok(b)) => *a == *b,
                    _ => false,
                }
            }
            (Value::Map(a), Value::Map(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                match (a.try_borrow(), b.try_borrow()) {
                    (Ok(a), Ok(b)) => *a == *b,
                    _ => false,
                }
            }
            (Value::Struct(a), Value::Struct(b)) => {
                Rc::ptr_eq(a, b) || (a.ty == b.ty && a.fields == b.fields)
            }
            (Value::Enum(a), Value::Enum(b)) => {
                Rc::ptr_eq(a, b) || (a.ty == b.ty && a.tag == b.tag && a.payload == b.payload)
            }
            _ => false,
        }
    }
}

impl fmt::Display for Value {
    /// Formats the value the way `print` and `str()` show it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.fmt_inner(f, false)
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Float(v)
    }
}

impl From<Vec2> for Value {
    fn from(v: Vec2) -> Self {
        Value::Vec2(v)
    }
}

impl From<Vec3> for Value {
    fn from(v: Vec3) -> Self {
        Value::Vec3(v)
    }
}

impl From<Quat> for Value {
    fn from(v: Quat) -> Self {
        Value::Quat(v.into())
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::str(v)
    }
}

impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::Str(Rc::from(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_24_bytes_and_quats_round_trip() {
        assert_eq!(size_of::<Value>(), 24);
        let q = Quat::from_rotation_y(0.7) * Quat::from_rotation_x(-0.3);
        let p = PackedQuat::from(q);
        assert_eq!(p.get(), q);
        assert_eq!((p.x, p.y, p.z, p.w), (q.x, q.y, q.z, q.w));
        assert_eq!(PackedQuat::default().get(), Quat::IDENTITY);
        assert_eq!(PackedQuat::IDENTITY.get(), Quat::IDENTITY);
        let r = PackedQuat::from(Quat::from_rotation_z(1.1));
        assert_eq!((p * r).get(), q * r.get());
        assert_eq!(p * Vec3::new(1.0, 2.0, 3.0), q * Vec3::new(1.0, 2.0, 3.0));
    }

    #[test]
    fn accessors() {
        assert_eq!(Value::Bool(true).as_bool(), Some(true));
        assert_eq!(Value::Int(3).as_int(), Some(3));
        assert_eq!(Value::Int(3).as_float(), None);
        assert_eq!(Value::Float(2.5).as_float(), Some(2.5));
        assert_eq!(Value::Vec2(Vec2::ONE).as_vec2(), Some(Vec2::ONE));
        assert_eq!(Value::Vec3(Vec3::X).as_vec3(), Some(Vec3::X));
        assert_eq!(Value::from(Quat::IDENTITY).as_quat(), Some(Quat::IDENTITY));
        assert_eq!(Value::Entity(9).as_entity(), Some(9));
        assert_eq!(Value::str("hi").as_str(), Some("hi"));
        assert!(Value::array(vec![]).as_array().is_some());
        assert!(Value::Unit.is_unit());
        assert_eq!(Value::Unit.as_int(), None);
    }

    #[test]
    fn display() {
        assert_eq!(Value::Float(1.0).to_string(), "1.0");
        assert_eq!(Value::Float(0.25).to_string(), "0.25");
        assert_eq!(Value::Int(-4).to_string(), "-4");
        assert_eq!(
            Value::Vec3(Vec3::new(1.0, 2.5, -3.0)).to_string(),
            "vec3(1.0, 2.5, -3.0)"
        );
        assert_eq!(Value::Entity(7).to_string(), "entity(7)");
        assert_eq!(Value::str("a\"b").to_string(), "a\"b");
        let arr = Value::array(vec![Value::Int(1), Value::str("x")]);
        assert_eq!(arr.to_string(), "[1, \"x\"]");
        assert_eq!(Value::Unit.to_string(), "()");
    }

    #[test]
    fn bounded_formatting_stops_early() {
        let big = Value::str(&"x".repeat(1000));
        let arr = Value::array(vec![big.clone(); 1000]);
        let mut out = String::new();
        assert!(!arr.write_bounded(&mut out, 5000));
        assert!(out.len() <= 5000);
        let mut out = String::from("> ");
        assert!(Value::Int(42).write_bounded(&mut out, 100));
        assert_eq!(out, "> 42");
    }

    #[test]
    fn equality() {
        assert_eq!(Value::str("a"), Value::str("a"));
        assert_ne!(Value::Int(1), Value::Float(1.0));
        let a = Value::array(vec![Value::Int(1)]);
        let b = Value::array(vec![Value::Int(1)]);
        assert_eq!(a, b);
        assert_eq!(a, a.clone());
        assert_ne!(Value::Float(f64::NAN), Value::Float(f64::NAN));
    }

    #[test]
    fn type_matching_and_coercion() {
        let arr = Value::array(vec![Value::Int(1), Value::Float(2.0)]);
        assert!(arr.shallow_matches(&Type::array(Type::Int)));
        assert!(!arr.matches_type(&Type::array(Type::Int)));
        assert_eq!(
            Value::Int(2).coerce_to(&Type::Float),
            Some(Value::Float(2.0))
        );
        assert_eq!(Value::Float(2.0).coerce_to(&Type::Int), None);
        assert_eq!(Value::str("s").kind_name(), "str");
        assert_eq!(Value::from(3i64), Value::Int(3));
        assert_eq!(Value::from("x"), Value::str("x"));
        assert_eq!(Value::from(String::from("y")), Value::str("y"));
    }

    #[test]
    fn maps_are_ordered_and_typed() {
        let m = Value::map([
            (Value::str("b"), Value::Int(2)),
            (Value::str("a"), Value::Int(1)),
            (Value::Float(1.0), Value::Int(9)),
        ]);
        assert_eq!(m.to_string(), "{\"a\": 1, \"b\": 2}");
        assert!(m.matches_type(&Type::map(Type::Str, Type::Int)));
        assert!(!m.matches_type(&Type::map(Type::Int, Type::Int)));
        assert!(!m.matches_type(&Type::map(Type::Str, Type::Float)));
        assert_eq!(m.kind_name(), "map");
        assert!(MapKey::new(Value::Float(1.0)).is_none());
        assert!(MapKey::new(Value::Int(1)).unwrap() < MapKey::new(Value::Int(2)).unwrap());
        assert!(MapKey::new(Value::Bool(true)).unwrap() < MapKey::new(Value::Int(0)).unwrap());
        let copy = m.deep_clone();
        assert_eq!(copy, m);
        copy.as_map()
            .unwrap()
            .borrow_mut()
            .insert(MapKey::new(Value::str("c")).unwrap(), Value::Int(3));
        assert_ne!(copy, m, "deep clones share no storage");
        assert!(copy.deep_size(usize::MAX) > 0);
        assert!(copy.deep_size(10) > 10, "the walk stops past the limit");
    }

    fn point_type(n: usize) -> Rc<StructType> {
        let fields = (0..n)
            .map(|i| crate::types::FieldDef {
                name: Rc::from(format!("f{i}").as_str()),
                ty: Type::Int,
                default: Value::Int(0),
                asset: None,
            })
            .collect();
        Rc::new(StructType::new("P".into(), "t.spk".into(), fields))
    }

    #[test]
    fn structs_are_one_allocation_of_their_exact_size() {
        for n in [0, 1, 3, 9, 200, 254, 255] {
            let ty = point_type(n);
            let vals: Vec<Value> = (0..n as i64).map(Value::Int).collect();
            let s = StructValue::new(&ty, &vals);
            assert_eq!(s.fields(), &vals[..]);
            // The allocation holds the type pointer and the fields inline.
            assert_eq!(size_of_val(&*s), 8 + 24 * n);
        }
        // More fields than any struct can have are cut off.
        let too_many: Vec<Value> = (0..300).map(Value::Int).collect();
        assert_eq!(
            StructValue::new(&point_type(0), &too_many).fields().len(),
            255
        );
    }

    #[test]
    fn make_mut_copies_shared_structs_only() {
        let ty = point_type(2);
        let mut a = StructValue::new(&ty, &[Value::Int(1), Value::Int(2)]);
        let first = Rc::as_ptr(&a).cast::<u8>();
        StructValue::make_mut(&mut a)[0] = Value::Int(5);
        assert_eq!(Rc::as_ptr(&a).cast::<u8>(), first, "unique: in place");
        let b = Rc::clone(&a);
        StructValue::make_mut(&mut a)[1] = Value::Int(7);
        assert_ne!(Rc::as_ptr(&a).cast::<u8>(), first, "shared: copied");
        assert_eq!(b.fields(), &[Value::Int(5), Value::Int(2)]);
        assert_eq!(a.fields(), &[Value::Int(5), Value::Int(7)]);
        assert_eq!(a.field("f1"), Some(&Value::Int(7)));
        assert_eq!(format!("{a:?}"), "P { f0: 5, f1: 7 }");
        assert_ne!(Value::Struct(a), Value::Struct(b));
    }

    #[test]
    fn enums_are_one_allocation() {
        let ty = Rc::new(EnumType::new(
            "E".into(),
            "t.spk".into(),
            vec![
                crate::types::VariantDef {
                    name: Rc::from("A"),
                    fields: vec![],
                },
                crate::types::VariantDef {
                    name: Rc::from("B"),
                    fields: vec![Type::Int, Type::Str],
                },
            ],
        ));
        let b = EnumValue::new(&ty, 1, &[Value::Int(3), Value::str("x")]);
        assert_eq!(size_of_val(&*b), 16 + 2 * 24);
        assert_eq!((b.tag(), b.variant()), (1, "B"));
        assert_eq!(format!("{b:?}"), "E.B(3, \"x\")");
        let a = EnumValue::new(&ty, 0, &[]);
        assert_eq!(size_of_val(&*a), 16);
        assert_eq!(Value::Enum(a.clone()).to_string(), "E.A");
        assert_eq!(Value::Enum(a.clone()), ty.make(0, &[]));
        assert_ne!(Value::Enum(a), Value::Enum(b));
    }

    #[test]
    fn deep_cost_counts_real_bytes_and_slot_work() {
        let bools = Value::array(vec![Value::Bool(true); 100]);
        let cost = bools.deep_cost(usize::MAX);
        assert_eq!(
            cost,
            DeepCost {
                heap: 100,
                work: 2400
            }
        );
        let strs = Value::array(vec![Value::str("abcd"); 10]);
        assert_eq!(
            strs.deep_cost(usize::MAX),
            DeepCost {
                heap: 280,
                work: 280
            }
        );
        let nested = Value::array(vec![Value::array(vec![Value::Vec3(Vec3::ONE); 2])]);
        assert_eq!(
            nested.deep_cost(usize::MAX),
            DeepCost {
                heap: 24 + 24,
                work: 24 + 48
            }
        );
        // The walk stops once the bytes exceed the limit.
        let many = Value::array(vec![Value::str("x"); 1000]);
        assert!(many.deep_cost(100).heap > 100);
    }

    #[test]
    fn deep_clone_copies_nested_arrays() {
        let inner = Value::array(vec![Value::Int(1)]);
        let outer = Value::array(vec![inner.clone()]);
        let copy = outer.deep_clone();
        inner.as_array().unwrap().borrow_mut().push(Value::Int(2));
        assert_eq!(copy.to_string(), "[[1]]");
        assert_eq!(outer.to_string(), "[[1, 2]]");
    }
}
