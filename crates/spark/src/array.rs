//! Array storage.
//!
//! A Spark array (`[T]`) is shared by reference: [`ArrayRef`] is an
//! `Rc<RefCell<Array>>`, so every copy of the value sees the same elements
//! and a host that holds a borrow makes script accesses fault instead of
//! racing them.
//!
//! [`Array`] decides how the elements are *stored*. An array of `bool`,
//! `int`, `float`, `vec2`, `vec3`, `quat` or `entity` keeps them unboxed in
//! a `Vec` of that payload type (1, 8, 8, 8, 12, 16 and 8 bytes per element)
//! instead of as 24-byte [`Value`]s. A `[bool]` of five million flags then
//! takes 5 MB instead of 120 MB, element reads and writes touch a third of
//! the memory or less, and a reader (the interpreter, later machine code)
//! knows the element type from one tag instead of per element. Every other
//! element type (strings, arrays, maps, structs, enums, `unit`) is stored as
//! `Vec<Value>`.
//!
//! The storage kind is an optimization only. Scripts and hosts see the same
//! values, equality, printing and errors whatever the kind, and every
//! operation accepts every value:
//!
//! * The kind is chosen from the elements: [`Array::from_values`] (and so
//!   `Value::array`, array literals and the builtins that build arrays)
//!   picks the typed kind when all elements are of one plain kind; an empty
//!   array starts as `Values` and adopts the kind of the first element
//!   stored into it. Spark's static types make the elements of an array all
//!   of one type, so in scripts that first choice is final.
//! * A value of another kind arriving in a typed array (only hosts can do
//!   that) *generalizes* it: the elements are converted to `Vec<Value>`
//!   once, and the array stays general from then on.
//!
//! # Layout
//!
//! The layout is fixed so that a JIT can read it without calling into Rust:
//!
//! * [`Array`] is `#[repr(C, u8)]`: a one-byte tag (the [`ArrayKind`]
//!   discriminant, `0..=7`) at offset 0, followed at offset 8 by the `Vec`
//!   of the variant. `size_of::<Array>()` is 32.
//! * Every variant's `Vec<T>` has the same layout (pointer, capacity and
//!   length words; `Vec`'s field *order* is not specified by Rust, so
//!   machine code must discover it once at startup, e.g. by inspecting a
//!   `Vec` with known pointer, capacity and length). The element at index
//!   `i` is at `ptr + i * kind.elem_size()`.
//! * The element payloads are: `bool` (1 byte, 0 or 1), `i64`, `f64`,
//!   [`glam::Vec2`] (`x, y: f32`), [`glam::Vec3`] (`x, y, z: f32`, 12 bytes,
//!   align 4), [`PackedQuat`] (`x, y, z, w: f32`, align 4) and `u64`.
//! * The `RefCell` around it keeps its borrow flag and the `Array` in an
//!   unspecified order: use `RefCell::as_ptr` to find the `Array`. The
//!   flag is 0 when unborrowed, positive while shared borrows exist and
//!   negative while mutably borrowed.

use crate::value::{PackedQuat, Value};
use glam::{Vec2, Vec3};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::fmt;
use std::rc::Rc;

/// Shared, mutable array storage.
pub type ArrayRef = Rc<RefCell<Array>>;

/// How an [`Array`] stores its elements (the tag of [`Array`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ArrayKind {
    /// Boxed [`Value`]s (24 bytes each): any element type.
    Values = 0,
    /// `bool` elements (1 byte each).
    Bool = 1,
    /// `int` elements (`i64`).
    Int = 2,
    /// `float` elements (`f64`).
    Float = 3,
    /// `vec2` elements ([`Vec2`], 8 bytes).
    Vec2 = 4,
    /// `vec3` elements ([`Vec3`], 12 bytes).
    Vec3 = 5,
    /// `quat` elements ([`PackedQuat`], 16 bytes).
    Quat = 6,
    /// `entity` elements (`u64` handles).
    Entity = 7,
}

impl ArrayKind {
    /// The storage kind for elements like `v`: the typed kind of a plain
    /// value, `Values` for everything else.
    #[must_use]
    #[inline]
    pub fn of(v: &Value) -> ArrayKind {
        match v {
            Value::Bool(_) => ArrayKind::Bool,
            Value::Int(_) => ArrayKind::Int,
            Value::Float(_) => ArrayKind::Float,
            Value::Vec2(_) => ArrayKind::Vec2,
            Value::Vec3(_) => ArrayKind::Vec3,
            Value::Quat(_) => ArrayKind::Quat,
            Value::Entity(_) => ArrayKind::Entity,
            _ => ArrayKind::Values,
        }
    }

    /// Bytes one element takes in this storage.
    #[must_use]
    pub const fn elem_size(self) -> usize {
        match self {
            ArrayKind::Values => size_of::<Value>(),
            ArrayKind::Bool => size_of::<bool>(),
            ArrayKind::Int => size_of::<i64>(),
            ArrayKind::Float => size_of::<f64>(),
            ArrayKind::Vec2 => size_of::<Vec2>(),
            ArrayKind::Vec3 => size_of::<Vec3>(),
            ArrayKind::Quat => size_of::<PackedQuat>(),
            ArrayKind::Entity => size_of::<u64>(),
        }
    }
}

/// The elements of a Spark array (see the module docs for the storage
/// kinds and the layout).
#[derive(Clone)]
#[repr(C, u8)]
pub enum Array {
    /// Any elements, boxed.
    Values(Vec<Value>) = 0,
    /// `bool` elements.
    Bool(Vec<bool>) = 1,
    /// `int` elements.
    Int(Vec<i64>) = 2,
    /// `float` elements.
    Float(Vec<f64>) = 3,
    /// `vec2` elements.
    Vec2(Vec<Vec2>) = 4,
    /// `vec3` elements.
    Vec3(Vec<Vec3>) = 5,
    /// `quat` elements.
    Quat(Vec<PackedQuat>) = 6,
    /// `entity` elements.
    Entity(Vec<u64>) = 7,
}

const _: () = assert!(size_of::<Array>() == 32);

/// Runs `$e` with `$v` bound to the `Vec` of whichever variant `$a` is.
macro_rules! each {
    ($a:expr, $v:ident => $e:expr) => {
        match $a {
            Array::Values($v) => $e,
            Array::Bool($v) => $e,
            Array::Int($v) => $e,
            Array::Float($v) => $e,
            Array::Vec2($v) => $e,
            Array::Vec3($v) => $e,
            Array::Quat($v) => $e,
            Array::Entity($v) => $e,
        }
    };
}

/// Runs `$e` with `$v` bound to the `Vec` of a typed variant and `$V` to
/// the matching [`Value`] variant; `$values` runs for `Array::Values`.
macro_rules! typed {
    ($a:expr, |$v:ident, $V:ident| $e:expr, $values:pat => $ve:expr) => {
        match $a {
            $values => $ve,
            Array::Bool($v) => {
                macro_rules! $V {
                    ($x:expr) => {
                        Value::Bool($x)
                    };
                }
                $e
            }
            Array::Int($v) => {
                macro_rules! $V {
                    ($x:expr) => {
                        Value::Int($x)
                    };
                }
                $e
            }
            Array::Float($v) => {
                macro_rules! $V {
                    ($x:expr) => {
                        Value::Float($x)
                    };
                }
                $e
            }
            Array::Vec2($v) => {
                macro_rules! $V {
                    ($x:expr) => {
                        Value::Vec2($x)
                    };
                }
                $e
            }
            Array::Vec3($v) => {
                macro_rules! $V {
                    ($x:expr) => {
                        Value::Vec3($x)
                    };
                }
                $e
            }
            Array::Quat($v) => {
                macro_rules! $V {
                    ($x:expr) => {
                        Value::Quat($x)
                    };
                }
                $e
            }
            Array::Entity($v) => {
                macro_rules! $V {
                    ($x:expr) => {
                        Value::Entity($x)
                    };
                }
                $e
            }
        }
    };
}

impl Default for Array {
    fn default() -> Self {
        Array::new()
    }
}

impl Array {
    /// An empty array (its storage kind follows the first element).
    #[must_use]
    pub const fn new() -> Array {
        Array::Values(Vec::new())
    }

    /// An empty array of the given storage kind with room for `cap`
    /// elements.
    #[must_use]
    pub fn with_kind(kind: ArrayKind, cap: usize) -> Array {
        match kind {
            ArrayKind::Values => Array::Values(Vec::with_capacity(cap)),
            ArrayKind::Bool => Array::Bool(Vec::with_capacity(cap)),
            ArrayKind::Int => Array::Int(Vec::with_capacity(cap)),
            ArrayKind::Float => Array::Float(Vec::with_capacity(cap)),
            ArrayKind::Vec2 => Array::Vec2(Vec::with_capacity(cap)),
            ArrayKind::Vec3 => Array::Vec3(Vec::with_capacity(cap)),
            ArrayKind::Quat => Array::Quat(Vec::with_capacity(cap)),
            ArrayKind::Entity => Array::Entity(Vec::with_capacity(cap)),
        }
    }

    /// The storage kind [`Array::from_values`] picks for `items`: the typed
    /// kind when every element is of that plain kind, `Values` otherwise
    /// (and for an empty slice).
    #[must_use]
    pub fn kind_for(items: &[Value]) -> ArrayKind {
        let Some(first) = items.first() else {
            return ArrayKind::Values;
        };
        let kind = ArrayKind::of(first);
        if kind != ArrayKind::Values && items.iter().all(|v| ArrayKind::of(v) == kind) {
            kind
        } else {
            ArrayKind::Values
        }
    }

    /// An array of `items`, stored unboxed when they are all of one plain
    /// kind.
    #[must_use]
    pub fn from_values(items: Vec<Value>) -> Array {
        match Array::kind_for(&items) {
            ArrayKind::Values => Array::Values(items),
            kind => Array::from_slice_as(kind, &items),
        }
    }

    /// An array of copies of `items`, stored unboxed when they are all of
    /// one plain kind.
    #[must_use]
    pub fn from_slice(items: &[Value]) -> Array {
        Array::from_slice_as(Array::kind_for(items), items)
    }

    /// `items` in storage `kind`; elements of another kind generalize the
    /// result to `Values`.
    pub(crate) fn from_slice_as(kind: ArrayKind, items: &[Value]) -> Array {
        let mut out = Array::with_kind(kind, items.len());
        for v in items {
            out.push(v.clone());
        }
        out
    }

    /// The storage kind.
    #[must_use]
    #[inline]
    pub fn kind(&self) -> ArrayKind {
        match self {
            Array::Values(_) => ArrayKind::Values,
            Array::Bool(_) => ArrayKind::Bool,
            Array::Int(_) => ArrayKind::Int,
            Array::Float(_) => ArrayKind::Float,
            Array::Vec2(_) => ArrayKind::Vec2,
            Array::Vec3(_) => ArrayKind::Vec3,
            Array::Quat(_) => ArrayKind::Quat,
            Array::Entity(_) => ArrayKind::Entity,
        }
    }

    /// Bytes one element takes in the current storage.
    #[must_use]
    pub fn elem_size(&self) -> usize {
        self.kind().elem_size()
    }

    /// The storage kind `v` would be stored in by [`Array::push`] or
    /// [`Array::set`]: the current kind if `v` fits it, the kind of `v` for
    /// an empty general array, `Values` otherwise.
    #[must_use]
    #[inline]
    pub fn kind_after_store(&self, v: &Value) -> ArrayKind {
        let own = self.kind();
        let theirs = ArrayKind::of(v);
        match (own, self.is_empty()) {
            (ArrayKind::Values, true) => theirs,
            (ArrayKind::Values, false) => ArrayKind::Values,
            _ if own == theirs => own,
            _ => ArrayKind::Values,
        }
    }

    /// Number of elements.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        each!(self, v => v.len())
    }

    /// Returns `true` if the array has no elements.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The element at `i` (a copy; `None` if out of bounds).
    #[must_use]
    #[inline]
    pub fn get(&self, i: usize) -> Option<Value> {
        typed!(self, |v, V| v.get(i).map(|x| V!(*x)), Array::Values(v) => v.get(i).cloned())
    }

    /// The first element.
    #[must_use]
    pub fn first(&self) -> Option<Value> {
        self.get(0)
    }

    /// The elements, if they are stored as boxed [`Value`]s.
    #[must_use]
    pub fn as_values(&self) -> Option<&[Value]> {
        match self {
            Array::Values(v) => Some(v),
            _ => None,
        }
    }

    /// The elements as a mutable `Vec<Value>`, converting the storage to
    /// boxed values first if needed (the array then stays general). For
    /// hosts that edit arrays in ways [`Array`]'s methods do not cover.
    pub fn values_mut(&mut self) -> &mut Vec<Value> {
        match self {
            Array::Values(v) => v,
            other => {
                // Typed storage becomes general, which the second call then
                // returns.
                other.generalize();
                other.values_mut()
            }
        }
    }

    /// Converts the storage to boxed values (`Values`).
    pub fn generalize(&mut self) {
        if matches!(self, Array::Values(_)) {
            return;
        }
        let items = self.to_vec();
        *self = Array::Values(items);
    }

    /// Copies of the elements as values.
    #[must_use]
    pub fn to_vec(&self) -> Vec<Value> {
        typed!(self, |v, V| v.iter().map(|x| V!(*x)).collect(), Array::Values(v) => v.clone())
    }

    /// The elements in order, as values.
    #[must_use]
    pub fn iter(&self) -> Iter<'_> {
        Iter {
            array: self,
            next: 0,
            end: self.len(),
        }
    }

    /// Replaces the element at `i`; `false` if `i` is out of bounds. A value
    /// that does not fit the storage generalizes it.
    pub fn set(&mut self, i: usize, value: Value) -> bool {
        if i >= self.len() {
            return false;
        }
        if !self.fits(&value) {
            self.generalize();
        }
        match (self, value) {
            (Array::Values(v), x) => v[i] = x,
            (Array::Bool(v), Value::Bool(x)) => v[i] = x,
            (Array::Int(v), Value::Int(x)) => v[i] = x,
            (Array::Float(v), Value::Float(x)) => v[i] = x,
            (Array::Vec2(v), Value::Vec2(x)) => v[i] = x,
            (Array::Vec3(v), Value::Vec3(x)) => v[i] = x,
            (Array::Quat(v), Value::Quat(x)) => v[i] = x,
            (Array::Entity(v), Value::Entity(x)) => v[i] = x,
            _ => return false,
        }
        true
    }

    /// `true` if `v` can be stored without changing the storage kind of a
    /// non-empty array (an empty general array adopts any kind).
    #[inline]
    fn fits(&self, v: &Value) -> bool {
        match self {
            Array::Values(_) => true,
            other => other.kind() == ArrayKind::of(v),
        }
    }

    /// Prepares the storage for `v`: an empty general array adopts the
    /// kind of `v`; a typed array that cannot hold `v` generalizes.
    #[inline]
    fn prepare(&mut self, v: &Value) {
        match self {
            Array::Values(items) => {
                if items.is_empty() {
                    let kind = ArrayKind::of(v);
                    if kind != ArrayKind::Values {
                        *self = Array::with_kind(kind, items.capacity());
                    }
                }
            }
            other => {
                if other.kind() != ArrayKind::of(v) {
                    other.generalize();
                }
            }
        }
    }

    /// Appends `value`.
    #[inline]
    pub fn push(&mut self, value: Value) {
        if let Err(value) = self.push_fitting(value) {
            self.prepare(&value);
            if let Err(value) = self.push_fitting(value) {
                // `prepare` made the storage fit; this is not reached.
                self.values_mut().push(value);
            }
        }
    }

    /// Appends `value` if it fits the storage without a change of kind;
    /// gives it back otherwise. Returns the bytes the element takes.
    #[inline]
    pub(crate) fn push_fitting(&mut self, value: Value) -> Result<usize, Value> {
        macro_rules! typed {
            ($v:expr, $x:expr) => {{
                $v.push($x);
                Ok(size_of_val(&$x))
            }};
        }
        match (self, value) {
            (Array::Values(v), x) if !v.is_empty() || ArrayKind::of(&x) == ArrayKind::Values => {
                v.push(x);
                Ok(size_of::<Value>())
            }
            (Array::Bool(v), Value::Bool(x)) => typed!(v, x),
            (Array::Int(v), Value::Int(x)) => typed!(v, x),
            (Array::Float(v), Value::Float(x)) => typed!(v, x),
            (Array::Vec2(v), Value::Vec2(x)) => typed!(v, x),
            (Array::Vec3(v), Value::Vec3(x)) => typed!(v, x),
            (Array::Quat(v), Value::Quat(x)) => typed!(v, x),
            (Array::Entity(v), Value::Entity(x)) => typed!(v, x),
            (_, x) => Err(x),
        }
    }

    /// Inserts `value` at `i`, shifting the later elements; `false` (and no
    /// change) if `i > len`.
    pub fn insert(&mut self, i: usize, value: Value) -> bool {
        if i > self.len() {
            return false;
        }
        self.prepare(&value);
        match (self, value) {
            (Array::Values(v), x) => v.insert(i, x),
            (Array::Bool(v), Value::Bool(x)) => v.insert(i, x),
            (Array::Int(v), Value::Int(x)) => v.insert(i, x),
            (Array::Float(v), Value::Float(x)) => v.insert(i, x),
            (Array::Vec2(v), Value::Vec2(x)) => v.insert(i, x),
            (Array::Vec3(v), Value::Vec3(x)) => v.insert(i, x),
            (Array::Quat(v), Value::Quat(x)) => v.insert(i, x),
            (Array::Entity(v), Value::Entity(x)) => v.insert(i, x),
            _ => return false,
        }
        true
    }

    /// Removes and returns the last element.
    pub fn pop(&mut self) -> Option<Value> {
        typed!(self, |v, V| v.pop().map(|x| V!(x)), Array::Values(v) => v.pop())
    }

    /// Removes and returns the element at `i`, shifting the later ones
    /// (`None` if out of bounds).
    pub fn remove(&mut self, i: usize) -> Option<Value> {
        if i >= self.len() {
            return None;
        }
        Some(typed!(self, |v, V| V!(v.remove(i)), Array::Values(v) => v.remove(i)))
    }

    /// Removes every element (the storage kind is kept).
    pub fn clear(&mut self) {
        each!(self, v => v.clear());
    }

    /// Returns `true` if an element equals `needle` (`==` on values).
    #[must_use]
    pub fn contains(&self, needle: &Value) -> bool {
        match (self, needle) {
            (Array::Values(v), n) => v.iter().any(|x| x == n),
            (Array::Bool(v), Value::Bool(n)) => v.contains(n),
            (Array::Int(v), Value::Int(n)) => v.contains(n),
            #[allow(clippy::float_cmp)]
            (Array::Float(v), Value::Float(n)) => v.iter().any(|x| x == n),
            (Array::Vec2(v), Value::Vec2(n)) => v.contains(n),
            (Array::Vec3(v), Value::Vec3(n)) => v.contains(n),
            (Array::Quat(v), Value::Quat(n)) => v.contains(n),
            (Array::Entity(v), Value::Entity(n)) => v.contains(n),
            // A typed array holds no value of another kind.
            _ => false,
        }
    }

    /// Bytes the elements take in the current storage (`len *
    /// elem_size`, without spare capacity).
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.len().saturating_mul(self.elem_size())
    }

    /// Reverses the order of the elements in place.
    pub fn reverse(&mut self) {
        each!(self, v => v.reverse());
    }

    /// Sorts the elements in ascending order, in place: numbers by value
    /// (`int`s exactly, mixed with `float`s as `<` compares them), strings
    /// by Unicode code point. The sort is stable, so elements that compare
    /// equal (`-0.0` and `0.0`, say) keep their order; it never depends on
    /// anything but the elements, so it is deterministic.
    ///
    /// # Errors
    ///
    /// Elements without an order (a `NaN`, a `bool`, a vector, ...), or
    /// strings mixed with numbers (only a host can build that array): the
    /// array is left unchanged.
    pub fn sort(&mut self) -> Result<(), String> {
        let order = sortable(self)?;
        match self {
            // Equal ints are indistinguishable: the unstable sort gives the
            // same result, faster.
            Array::Int(v) => v.sort_unstable(),
            Array::Float(v) => v.sort_by(cmp_f64),
            Array::Values(v) => v.sort_by(|a, b| order.cmp(a, b)),
            // `sortable` rejected every other kind.
            _ => {}
        }
        Ok(())
    }

    /// The indices of the elements in the order [`Array::sort`] would put
    /// them (stable: equal elements in ascending index order). The array
    /// itself is not changed.
    ///
    /// # Errors
    ///
    /// As [`Array::sort`].
    pub fn sorted_indices(&self) -> Result<Vec<i64>, String> {
        let by = sortable(self)?;
        let mut order: Vec<usize> = (0..self.len()).collect();
        match self {
            Array::Int(v) => order.sort_by_key(|&i| v[i]),
            Array::Float(v) => order.sort_by(|&i, &j| cmp_f64(&v[i], &v[j])),
            Array::Values(v) => order.sort_by(|&i, &j| by.cmp(&v[i], &v[j])),
            _ => {}
        }
        // Array lengths are far below `i64::MAX` (`MAX_ARRAY_LEN`).
        Ok(order
            .into_iter()
            .map(|i| i64::try_from(i).unwrap_or(i64::MAX))
            .collect())
    }
}

/// How the boxed elements of an array that [`sortable`] accepted compare.
/// One rule for the whole array keeps the order total (comparing some
/// pairs of ints exactly and others through `f64` would not be).
#[derive(Clone, Copy)]
enum BoxedOrder {
    /// Strings (or no elements), by code point: UTF-8 byte order.
    Strings,
    /// Ints only, exactly.
    Ints,
    /// Numbers with at least one float: all as `f64`, as `<` widens them.
    Floats,
}

impl BoxedOrder {
    fn cmp(self, a: &Value, b: &Value) -> Ordering {
        let num = |v: &Value| match *v {
            #[allow(clippy::cast_precision_loss)]
            Value::Int(i) => i as f64,
            Value::Float(f) => f,
            _ => 0.0,
        };
        match (self, a, b) {
            (BoxedOrder::Strings, Value::Str(x), Value::Str(y)) => x.cmp(y),
            (BoxedOrder::Ints, Value::Int(x), Value::Int(y)) => x.cmp(y),
            (BoxedOrder::Floats, _, _) => cmp_f64(&num(a), &num(b)),
            // `sortable` let no other pair through.
            _ => Ordering::Equal,
        }
    }
}

/// Checks that [`Array::sort`] can order the elements of `a` (ints, floats
/// without `NaN`, or boxed strings or numbers, not mixed) and picks how
/// boxed elements compare.
fn sortable(a: &Array) -> Result<BoxedOrder, String> {
    let nan = |i: usize| Err(format!("sort: element {i} is NaN, which has no order"));
    match a {
        Array::Int(_) => Ok(BoxedOrder::Ints),
        Array::Float(v) => match v.iter().position(|x| x.is_nan()) {
            Some(i) => nan(i),
            None => Ok(BoxedOrder::Floats),
        },
        Array::Values(v) => {
            let (mut strings, mut ints, mut floats) = (false, false, false);
            for (i, x) in v.iter().enumerate() {
                match x {
                    Value::Str(_) => strings = true,
                    Value::Int(_) => ints = true,
                    Value::Float(f) if f.is_nan() => return nan(i),
                    Value::Float(_) => floats = true,
                    other => {
                        return Err(format!(
                            "sort: `{}` elements have no order (only int, float and str do)",
                            other.kind_name()
                        ));
                    }
                }
                if strings && (ints || floats) {
                    return Err("sort: cannot order strings and numbers together".to_string());
                }
            }
            Ok(if floats {
                BoxedOrder::Floats
            } else if ints {
                BoxedOrder::Ints
            } else {
                BoxedOrder::Strings
            })
        }
        other => {
            let name = match other.kind() {
                ArrayKind::Bool => "bool",
                ArrayKind::Vec2 => "vec2",
                ArrayKind::Vec3 => "vec3",
                ArrayKind::Quat => "quat",
                _ => "entity",
            };
            Err(format!(
                "sort: `{name}` elements have no order (only int, float and str do)"
            ))
        }
    }
}

/// `<` on floats that are not `NaN` (`sortable` checked).
fn cmp_f64(a: &f64, b: &f64) -> Ordering {
    a.partial_cmp(b).unwrap_or(Ordering::Equal)
}

impl PartialEq for Array {
    /// Element-wise `==` on the values, whatever the storage kinds.
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }
        #[allow(clippy::float_cmp)]
        match (self, other) {
            (Array::Values(a), Array::Values(b)) => a == b,
            (Array::Bool(a), Array::Bool(b)) => a == b,
            (Array::Int(a), Array::Int(b)) => a == b,
            (Array::Float(a), Array::Float(b)) => a == b,
            (Array::Vec2(a), Array::Vec2(b)) => a == b,
            (Array::Vec3(a), Array::Vec3(b)) => a == b,
            (Array::Quat(a), Array::Quat(b)) => a == b,
            (Array::Entity(a), Array::Entity(b)) => a == b,
            (a, b) => a.iter().zip(b.iter()).all(|(x, y)| x == y),
        }
    }
}

impl fmt::Debug for Array {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl From<Vec<Value>> for Array {
    fn from(items: Vec<Value>) -> Self {
        Array::from_values(items)
    }
}

impl FromIterator<Value> for Array {
    fn from_iter<I: IntoIterator<Item = Value>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let mut out = Array::with_kind(ArrayKind::Values, iter.size_hint().0);
        for v in iter {
            out.push(v);
        }
        out
    }
}

impl<'a> IntoIterator for &'a Array {
    type Item = Value;
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

/// Iterator over the elements of an [`Array`] as values (see
/// [`Array::iter`]).
#[derive(Clone, Debug)]
pub struct Iter<'a> {
    array: &'a Array,
    next: usize,
    end: usize,
}

impl Iterator for Iter<'_> {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        if self.next >= self.end {
            return None;
        }
        let v = self.array.get(self.next);
        self.next += 1;
        v
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.end - self.next;
        (n, Some(n))
    }
}

impl DoubleEndedIterator for Iter<'_> {
    fn next_back(&mut self) -> Option<Value> {
        if self.next >= self.end {
            return None;
        }
        self.end -= 1;
        self.array.get(self.end)
    }
}

impl ExactSizeIterator for Iter<'_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Quat;

    /// One sample value of every element kind (plus two general ones).
    fn samples() -> Vec<(ArrayKind, Value, Value)> {
        vec![
            (ArrayKind::Bool, Value::Bool(true), Value::Bool(false)),
            (ArrayKind::Int, Value::Int(7), Value::Int(-3)),
            (ArrayKind::Float, Value::Float(1.5), Value::Float(-0.25)),
            (
                ArrayKind::Vec2,
                Value::Vec2(Vec2::new(1.0, 2.0)),
                Value::Vec2(Vec2::ZERO),
            ),
            (
                ArrayKind::Vec3,
                Value::Vec3(Vec3::new(1.0, 2.0, 3.0)),
                Value::Vec3(Vec3::NEG_Y),
            ),
            (
                ArrayKind::Quat,
                Value::from(Quat::from_rotation_y(0.5)),
                Value::from(Quat::IDENTITY),
            ),
            (ArrayKind::Entity, Value::Entity(9), Value::Entity(0)),
            (ArrayKind::Values, Value::str("a"), Value::str("b")),
            (
                ArrayKind::Values,
                Value::array(vec![Value::Int(1)]),
                Value::array(vec![]),
            ),
        ]
    }

    #[test]
    fn layout_and_sizes() {
        assert_eq!(size_of::<Array>(), 32);
        let sizes = [
            (ArrayKind::Values, 24),
            (ArrayKind::Bool, 1),
            (ArrayKind::Int, 8),
            (ArrayKind::Float, 8),
            (ArrayKind::Vec2, 8),
            (ArrayKind::Vec3, 12),
            (ArrayKind::Quat, 16),
            (ArrayKind::Entity, 8),
        ];
        for (i, (kind, size)) in sizes.into_iter().enumerate() {
            assert_eq!(kind as u8 as usize, i);
            assert_eq!(kind.elem_size(), size);
            assert_eq!(Array::with_kind(kind, 0).kind(), kind);
        }
    }

    #[test]
    fn every_kind_supports_every_operation() {
        for (kind, a, b) in samples() {
            let mut arr = Array::from_values(vec![a.clone(), b.clone(), a.clone()]);
            assert_eq!(arr.kind(), kind, "{a}");
            assert_eq!(arr.len(), 3);
            assert_eq!(arr.get(1), Some(b.clone()));
            assert_eq!(arr.get(3), None);
            assert_eq!(arr.first(), Some(a.clone()));
            assert!(arr.contains(&b));
            assert!(!arr.contains(&Value::Unit));
            assert!(arr.set(0, b.clone()));
            assert!(!arr.set(3, b.clone()));
            assert_eq!(arr.to_vec(), vec![b.clone(), b.clone(), a.clone()]);
            assert!(arr.insert(3, b.clone()));
            assert!(arr.insert(0, a.clone()));
            assert!(!arr.insert(9, a.clone()));
            assert_eq!(arr.len(), 5);
            assert_eq!(arr.remove(0), Some(a.clone()));
            assert_eq!(arr.remove(9), None);
            assert_eq!(arr.pop(), Some(b.clone()));
            assert_eq!(arr.iter().collect::<Vec<_>>(), arr.to_vec());
            assert_eq!(arr.iter().rev().count(), 3);
            assert_eq!(arr.iter().len(), 3);
            assert_eq!(arr.kind(), kind, "operations of the right kind keep it");
            assert_eq!(arr.heap_bytes(), 3 * kind.elem_size());
            arr.clear();
            assert!(arr.is_empty());
            assert_eq!(arr.pop(), None);
            assert_eq!(arr.kind(), kind, "clear keeps the kind");
        }
    }

    #[test]
    fn empty_arrays_adopt_the_first_kind() {
        for (kind, a, _) in samples() {
            let mut arr = Array::new();
            assert_eq!(arr.kind(), ArrayKind::Values);
            arr.push(a.clone());
            assert_eq!(arr.kind(), kind);
            let mut arr = Array::new();
            assert!(arr.insert(0, a.clone()));
            assert_eq!(arr.kind(), kind);
            assert_eq!(Array::from_slice(std::slice::from_ref(&a)).kind(), kind);
        }
        assert_eq!(Array::from_values(Vec::new()).kind(), ArrayKind::Values);
        assert_eq!(
            Array::from_values(vec![Value::Unit]).kind(),
            ArrayKind::Values
        );
    }

    #[test]
    fn foreign_values_generalize() {
        let mut arr = Array::from_values(vec![Value::Int(1), Value::Int(2)]);
        assert_eq!(arr.kind(), ArrayKind::Int);
        arr.push(Value::Float(0.5));
        assert_eq!(arr.kind(), ArrayKind::Values);
        assert_eq!(arr.to_vec()[2], Value::Float(0.5));
        let mut arr = Array::from_values(vec![Value::Bool(true)]);
        assert!(arr.set(0, Value::str("x")));
        assert_eq!(arr.kind(), ArrayKind::Values);
        assert_eq!(arr.get(0), Some(Value::str("x")));
        let mut arr = Array::from_values(vec![Value::Vec3(Vec3::X)]);
        assert!(arr.insert(1, Value::Unit));
        assert_eq!(arr.to_vec(), vec![Value::Vec3(Vec3::X), Value::Unit]);
        // Mixed elements never specialize.
        let mixed = Array::from_values(vec![Value::Int(1), Value::Float(1.0)]);
        assert_eq!(mixed.kind(), ArrayKind::Values);
        // `values_mut` hands out a general vector.
        let mut arr = Array::from_values(vec![Value::Entity(3)]);
        arr.values_mut().push(Value::str("y"));
        assert_eq!(arr.kind(), ArrayKind::Values);
        assert_eq!(arr.len(), 2);
        // A general array that is not empty stays general.
        let mut arr = Array::from_values(vec![Value::str("s")]);
        arr.push(Value::Int(1));
        assert_eq!(arr.kind(), ArrayKind::Values);
    }

    #[test]
    fn kind_after_store_predicts_the_storage() {
        let empty = Array::new();
        assert_eq!(empty.kind_after_store(&Value::Bool(true)), ArrayKind::Bool);
        assert_eq!(empty.kind_after_store(&Value::str("a")), ArrayKind::Values);
        let ints = Array::from_values(vec![Value::Int(1)]);
        assert_eq!(ints.kind_after_store(&Value::Int(2)), ArrayKind::Int);
        assert_eq!(ints.kind_after_store(&Value::Unit), ArrayKind::Values);
        let strs = Array::from_values(vec![Value::str("a")]);
        assert_eq!(strs.kind_after_store(&Value::Int(1)), ArrayKind::Values);
    }

    #[test]
    fn equality_ignores_the_storage_kind() {
        for (_, a, b) in samples() {
            let typed = Array::from_values(vec![a.clone(), b.clone()]);
            let mut general = typed.clone();
            general.generalize();
            assert_eq!(general.kind(), ArrayKind::Values);
            assert_eq!(typed, general);
            assert_eq!(general, typed);
            let other = Array::from_values(vec![b.clone(), a.clone()]);
            assert_ne!(typed, other);
            assert_ne!(typed, Array::from_values(vec![a.clone()]));
        }
        assert_eq!(Array::with_kind(ArrayKind::Int, 4), Array::new());
        let nan = Array::from_values(vec![Value::Float(f64::NAN)]);
        assert_ne!(nan, nan.clone(), "NaN is not equal to itself");
        assert!(!nan.contains(&Value::Float(f64::NAN)));
    }

    #[test]
    fn conversions_and_debug() {
        let arr: Array = vec![Value::Int(1), Value::Int(2)].into();
        assert_eq!(arr.kind(), ArrayKind::Int);
        assert_eq!(format!("{arr:?}"), "[Int(1), Int(2)]");
        let collected: Array = (0..3).map(Value::Int).collect();
        assert_eq!(collected.kind(), ArrayKind::Int);
        let mut sum = 0;
        for v in &collected {
            sum += v.as_int().unwrap();
        }
        assert_eq!(sum, 3);
        assert_eq!(collected.as_values(), None);
        assert_eq!(Array::default().as_values(), Some(&[][..]));
        assert_eq!(collected.elem_size(), 8);
    }

    fn ints(v: &[i64]) -> Array {
        Array::from_values(v.iter().map(|&i| Value::Int(i)).collect())
    }

    #[test]
    fn sorts_numbers_and_strings_stably() {
        let mut a = ints(&[5, -2, 9, 0, -2]);
        assert_eq!(a.sorted_indices().unwrap(), vec![1, 4, 3, 0, 2]);
        a.sort().unwrap();
        assert_eq!(a, ints(&[-2, -2, 0, 5, 9]));
        assert_eq!(a.kind(), ArrayKind::Int);

        // `-0.0 == 0.0`: equal floats keep their order.
        let floats = [0.5, 0.0, -0.0, -3.25, f64::INFINITY, f64::NEG_INFINITY];
        let mut f = Array::from_values(floats.iter().map(|&x| Value::Float(x)).collect());
        assert_eq!(f.sorted_indices().unwrap(), vec![5, 3, 1, 2, 0, 4]);
        f.sort().unwrap();
        let Array::Float(sorted) = &f else {
            panic!("kind changed")
        };
        assert_eq!(
            sorted.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            [f64::NEG_INFINITY, -3.25, 0.0, -0.0, 0.5, f64::INFINITY]
                .iter()
                .map(|x| x.to_bits())
                .collect::<Vec<_>>()
        );

        // Code point order: upper case before lower case, "é" after "z".
        let words = ["pear", "Apple", "é", "apple", "", "pear"];
        let mut w = Array::from_values(words.iter().map(|s| Value::str(s)).collect());
        assert_eq!(w.sorted_indices().unwrap(), vec![4, 1, 3, 0, 5, 2]);
        w.sort().unwrap();
        assert_eq!(
            w.iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            ["", "Apple", "apple", "pear", "pear", "é"]
        );

        // Boxed numbers (a host generalized the array) compare like `<`:
        // ints exactly, all as floats once a float is among them (so
        // `2^53` and `2^53 + 1` are equal and keep their order).
        let big = 1_i64 << 53;
        let mut boxed = Array::Values(vec![Value::Int(big + 1), Value::Int(big)]);
        boxed.sort().unwrap();
        assert_eq!(boxed.to_vec(), [Value::Int(big), Value::Int(big + 1)]);
        let mut mixed = Array::Values(vec![
            Value::Float(2.5),
            Value::Int(big + 1),
            Value::Int(3),
            Value::Float(1.0e16),
            Value::Int(big),
            Value::Float(-1.0),
        ]);
        mixed.sort().unwrap();
        assert_eq!(
            mixed.to_vec(),
            [
                Value::Float(-1.0),
                Value::Float(2.5),
                Value::Int(3),
                Value::Int(big + 1),
                Value::Int(big),
                Value::Float(1.0e16),
            ]
        );

        let mut empty = Array::new();
        empty.sort().unwrap();
        assert!(empty.sorted_indices().unwrap().is_empty());
    }

    #[test]
    fn unordered_elements_are_errors_that_change_nothing() {
        let mut f = Array::from_values(vec![Value::Float(2.0), Value::Float(f64::NAN)]);
        let e = f.sort().unwrap_err();
        assert_eq!(e, "sort: element 1 is NaN, which has no order");
        assert_eq!(f.sorted_indices().unwrap_err(), e);
        assert_eq!(f.get(0), Some(Value::Float(2.0)));

        let mut boxed = Array::Values(vec![Value::Int(1), Value::Float(f64::NAN)]);
        assert!(boxed.sort().unwrap_err().contains("element 1 is NaN"));
        let mut mixed = Array::Values(vec![Value::Int(2), Value::str("a"), Value::Int(1)]);
        assert_eq!(
            mixed.sort().unwrap_err(),
            "sort: cannot order strings and numbers together"
        );
        assert_eq!(mixed.get(0), Some(Value::Int(2)));
        for (kind, a, b) in samples() {
            if matches!(kind, ArrayKind::Int | ArrayKind::Float) || a.as_str().is_some() {
                continue;
            }
            let mut arr = Array::from_values(vec![a, b]);
            let e = arr.sort().unwrap_err();
            assert!(e.contains("have no order"), "{e}");
        }
    }

    #[test]
    fn reverses_every_kind() {
        for (_, a, b) in samples() {
            let mut arr = Array::from_values(vec![a.clone(), b.clone(), b.clone()]);
            let kind = arr.kind();
            arr.reverse();
            assert_eq!(arr, Array::from_values(vec![b.clone(), b, a]));
            assert_eq!(arr.kind(), kind);
        }
    }
}
