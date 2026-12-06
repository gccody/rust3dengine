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
//! shared reference clones it (`Rc::make_mut`). Arrays and maps keep
//! reference semantics.
//!
//! Spark's static types guarantee that no value can (directly or
//! indirectly) contain itself: an array or map only holds values of a
//! strictly smaller type, and the compiler rejects recursive struct and enum
//! declarations. Reference cycles — and therefore leaks — are impossible.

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

/// Shared, mutable array storage.
pub type ArrayRef = Rc<RefCell<Vec<Value>>>;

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
/// order.
#[derive(Clone)]
pub struct StructValue {
    pub(crate) ty: Rc<StructType>,
    pub(crate) fields: Box<[Value]>,
}

impl StructValue {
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
        fmt::Display::fmt(&Value::Struct(Rc::new(self.clone())), f)
    }
}

/// The payload of an enum value: its type, the variant's tag (index) and the
/// variant's payload.
#[derive(Clone)]
pub struct EnumValue {
    pub(crate) ty: Rc<EnumType>,
    pub(crate) tag: u32,
    pub(crate) payload: Box<[Value]>,
}

impl EnumValue {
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
        fmt::Display::fmt(&Value::Enum(Rc::new(self.clone())), f)
    }
}

/// A Spark runtime value.
///
/// The layout is defined (`repr(C, u8)`): a one-byte tag (the explicit
/// discriminants below) followed by the payload at offset 8. The JIT tier
/// (`crate::jit`) reads and writes the tag and the plain-data payloads of
/// register slots directly, so the discriminants and this layout are part
/// of its contract; the variants that own a heap object are exactly those
/// with a tag of 8 or more.
#[derive(Clone, Debug, Default)]
#[repr(C, u8)]
pub enum Value {
    /// The `unit` value.
    #[default]
    Unit = 0,
    /// `bool`
    Bool(bool) = 1,
    /// `int`
    Int(i64) = 2,
    /// `float`
    Float(f64) = 3,
    /// `vec2`
    Vec2(Vec2) = 4,
    /// `vec3`
    Vec3(Vec3) = 5,
    /// `quat` (see [`PackedQuat`]).
    Quat(PackedQuat) = 6,
    /// `entity` handle (opaque to Spark).
    Entity(u64) = 7,
    /// `str` (immutable, shared).
    Str(Rc<str>) = 8,
    /// `[T]` (mutable, shared by reference).
    Array(ArrayRef) = 9,
    /// `{K: V}` (mutable, shared by reference).
    Map(MapRef) = 10,
    /// A struct (value semantics, copy on write).
    Struct(Rc<StructValue>) = 11,
    /// An enum variant (value semantics, copy on write).
    Enum(Rc<EnumValue>) = 12,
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

    /// Creates an array value from elements.
    #[must_use]
    pub fn array(items: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(items)))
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
            (Value::Enum(e), Type::Enum(t)) => *e.ty == **t,
            _ => matches!(
                (self, ty),
                (Value::Unit, Type::Unit)
                    | (Value::Bool(_), Type::Bool)
                    | (Value::Int(_), Type::Int)
                    | (Value::Float(_), Type::Float)
                    | (Value::Vec2(_), Type::Vec2)
                    | (Value::Vec3(_), Type::Vec3)
                    | (Value::Quat(_), Type::Quat)
                    | (Value::Entity(_), Type::Entity)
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
                Ok(items) => items.iter().all(|v| v.matches_type(elem)),
                Err(_) => false,
            },
            (Value::Map(map), Type::Map(kv)) => match map.try_borrow() {
                Ok(map) => map.iter_unordered().all(|(key, val)| {
                    key.to_value().shallow_matches(&kv.0) && val.matches_type(&kv.1)
                }),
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
                Ok(items) => Value::array(items.iter().map(Value::deep_clone).collect()),
                Err(_) => self.clone(),
            },
            Value::Map(map) => match map.try_borrow() {
                Ok(map) => Value::Map(Rc::new(RefCell::new(
                    map.iter_unordered()
                        .map(|(k, v)| (k.clone(), v.deep_clone()))
                        .collect(),
                ))),
                Err(_) => self.clone(),
            },
            Value::Struct(s) => Value::Struct(Rc::new(StructValue {
                ty: Rc::clone(&s.ty),
                fields: s.fields.iter().map(Value::deep_clone).collect(),
            })),
            Value::Enum(e) => Value::Enum(Rc::new(EnumValue {
                ty: Rc::clone(&e.ty),
                tag: e.tag,
                payload: e.payload.iter().map(Value::deep_clone).collect(),
            })),
            other => other.clone(),
        }
    }

    /// Approximate number of bytes [`Value::deep_clone`] allocates, or a
    /// number larger than `limit` as soon as the count exceeds it (so the
    /// walk itself never does more than about `limit / 32` steps). Used to
    /// charge allocation budgets before copying.
    pub(crate) fn deep_size(&self, limit: usize) -> usize {
        let mut total = 0usize;
        self.add_deep_size(limit, &mut total);
        total
    }

    fn add_deep_size(&self, limit: usize, total: &mut usize) {
        if *total > limit || !self.needs_deep_copy() {
            return;
        }
        let slot = size_of::<Value>();
        let mut walk = |n: usize, items: &mut dyn Iterator<Item = &Value>| {
            *total = total.saturating_add(n.saturating_mul(slot));
            for v in items {
                if *total > limit {
                    return;
                }
                if let Value::Str(s) = v {
                    *total = total.saturating_add(s.len());
                } else {
                    v.add_deep_size(limit, total);
                }
            }
        };
        match self {
            Value::Array(items) => {
                if let Ok(items) = items.try_borrow() {
                    walk(items.len(), &mut items.iter());
                }
            }
            Value::Map(map) => {
                if let Ok(map) = map.try_borrow() {
                    walk(map.len() * 2, &mut map.values());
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
                    (Ok(a), Ok(b)) => all(&a, &b, steps),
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
            Value::Struct(s) => {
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
            Value::Enum(e) => {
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
        }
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
