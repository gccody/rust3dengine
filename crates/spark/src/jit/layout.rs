//! Where the fields of containers are, for machine code that reads arrays
//! and structs without calling into Rust.
//!
//! # Why a probe
//!
//! `Value`, `Array`, `StructValue` and `EnumValue` have defined layouts
//! (`repr(C)`), but the types they are built from do not: the field order
//! of `Vec<T>` (data pointer, capacity, length), where `RefCell<T>` keeps
//! its borrow flag and how it encodes borrows, where `Rc<T>` keeps its
//! strong and weak counts relative to the pointer it stores, and which word
//! of a fat `Rc<[..]>`-style pointer is the length are all implementation
//! details of the standard library. Hard-coding them would turn a future
//! toolchain change into memory corruption.
//!
//! Instead, [`probe`] builds known objects once per process with documented
//! APIs only (`Vec::as_ptr`/`capacity`/`len`, `RefCell::borrow`/
//! `borrow_mut`/`as_ptr`, `Rc::clone`/`downgrade`/`as_ptr`/`get_mut`),
//! looks at their memory to find each field, and checks the result on
//! further objects built independently (every array kind, structs and
//! enums of two sizes). Anything unexpected — a field it cannot locate
//! uniquely, two objects that disagree, a borrow encoding other than
//! "0 free, positive shared, negative exclusive" — makes [`layout`] return
//! `None`, and the JIT then keeps every container access in the safe Rust
//! helpers, as in a build without this module. A unit test fails loudly if
//! the probe stops matching on the toolchain the crate is built with.
//!
//! `SPARK_JIT_INLINE=0` disables the inline container paths the same way
//! (tests use it to run the whole differential suite on the fallback).

use crate::array::Array;
use crate::types::{EnumType, StructType};
use crate::value::{EnumValue, PackedQuat, StructValue, Value};
use glam::{Vec2, Vec3};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

/// Byte offsets machine code uses to read containers (see the module docs).
///
/// "Inner" is the address an `Rc` stores (the start of its allocation),
/// which is what a `Value` holds in its payload; every container offset is
/// relative to it, so machine code needs one load to reach any field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    /// Array (`Rc<RefCell<Array>>`): the `RefCell` borrow flag (`isize`).
    pub arr_flag: i32,
    /// Array: the `Array` discriminant byte (its `ArrayKind`).
    pub arr_tag: i32,
    /// Array: the `Vec` data pointer word.
    pub arr_data: i32,
    /// Array: the `Vec` length word.
    pub arr_len: i32,
    /// Array: the `Vec` capacity word (ahead-of-time code appends in place
    /// below it).
    pub arr_cap: i32,
    /// Array: the `Rc` strong count word (ahead-of-time code copies and
    /// releases shared arrays without a helper; its unique value is
    /// `unique_strong`, as for structs).
    pub arr_strong: i32,
    /// `Value::Struct` / `Value::Enum`: offset in the `Value` of the fat
    /// pointer's address word.
    pub fat_addr: i32,
    /// `Value::Struct` / `Value::Enum`: offset in the `Value` of the fat
    /// pointer's length word (field or payload count).
    pub fat_len: i32,
    /// Struct: the strong count word.
    pub st_strong: i32,
    /// Struct: the weak count word.
    pub st_weak: i32,
    /// Struct: field 0 (fields are consecutive 24-byte `Value`s).
    pub st_fields: i32,
    /// Strong count word of a struct nobody else references.
    pub unique_strong: i64,
    /// Weak count word of a struct no `Weak` points to.
    pub unique_weak: i64,
    /// Enum: payload value 0.
    pub en_payload: i32,
    /// Enum: the `u32` variant tag.
    pub en_tag: i32,
}

/// The probed layout, or `None` if machine code must not read containers
/// (probe mismatch, or `SPARK_JIT_INLINE=0`). Probed once per process.
pub(super) fn layout() -> Option<&'static Layout> {
    static LAYOUT: OnceLock<Option<Layout>> = OnceLock::new();
    LAYOUT
        .get_or_init(|| {
            let off = std::env::var("SPARK_JIT_INLINE").is_ok_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "off" | "false"
                )
            });
            if off {
                return None;
            }
            let l = probe();
            if l.is_none() {
                log::debug!("spark jit: container layout probe failed; containers use helpers");
            }
            l
        })
        .as_ref()
}

const W: usize = size_of::<usize>();

/// Reads the machine word at `p + off`.
///
/// # Safety
///
/// `p + off .. p + off + W` must be inside one live allocation that `p`
/// may read, and hold initialized bytes.
unsafe fn word_at(p: *const u8, off: usize) -> usize {
    // SAFETY: forwarded to the caller; unaligned read, so no alignment
    // requirement.
    unsafe { p.add(off).cast::<usize>().read_unaligned() }
}

/// Payload words of a value whose variant has a 16-byte payload of
/// initialized pointer-sized words (a fat `Rc`).
fn fat_words(v: &Value) -> Option<[usize; 2]> {
    if !matches!(v, Value::Struct(_) | Value::Enum(_)) {
        return None;
    }
    let p = std::ptr::from_ref(v).cast::<u8>();
    // SAFETY: `Value` is `repr(C, u8)` and 24 bytes; the struct and enum
    // variants hold a 16-byte fat pointer (address and length words, both
    // initialized) at offset 8, so bytes 8..24 are initialized and inside
    // the value.
    Some(unsafe { [word_at(p, 8), word_at(p, 16)] })
}

/// The address word of a `Value::Array` (its `Rc`'s inner pointer).
fn thin_word(v: &Value) -> Option<usize> {
    if !matches!(v, Value::Array(_)) {
        return None;
    }
    let p = std::ptr::from_ref(v).cast::<u8>();
    // SAFETY: the array variant holds a thin `Rc` (one initialized word) at
    // offset 8 of the 24-byte value.
    Some(unsafe { word_at(p, 8) })
}

/// Index of the only element of `xs` for which `pred` holds.
fn unique_index<T>(xs: &[T], pred: impl Fn(&T) -> bool) -> Option<usize> {
    let mut found = None;
    for (i, x) in xs.iter().enumerate() {
        if pred(x) {
            if found.is_some() {
                return None;
            }
            found = Some(i);
        }
    }
    found
}

/// Offsets of one array object (relative to its inner address).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ArrayLayout {
    flag: i32,
    tag: i32,
    data: i32,
    len: i32,
    cap: i32,
    strong: i32,
    unique_strong: i64,
}

/// `(data pointer, capacity, length)` of the `Vec` behind `a`.
fn vec_parts(a: &Array) -> (usize, usize, usize) {
    macro_rules! parts {
        ($v:expr) => {
            ($v.as_ptr() as usize, $v.capacity(), $v.len())
        };
    }
    match a {
        Array::Values(v) => parts!(v),
        Array::Bool(v) => parts!(v),
        Array::Int(v) => parts!(v),
        Array::Float(v) => parts!(v),
        Array::Vec2(v) => parts!(v),
        Array::Vec3(v) => parts!(v),
        Array::Quat(v) => parts!(v),
        Array::Entity(v) => parts!(v),
    }
}

/// A sample element of storage kind `kind` (distinct per `i`).
fn sample(kind: u8, i: usize) -> Value {
    let f = i as f32 + 0.5;
    match kind {
        1 => Value::Bool(i % 2 == 1),
        2 => Value::Int(i as i64 * 7 - 3),
        3 => Value::Float(f64::from(f) * -1.25),
        4 => Value::Vec2(Vec2::new(f, -f)),
        5 => Value::Vec3(Vec3::new(f, -f, f * 2.0)),
        6 => Value::Quat(PackedQuat {
            x: f,
            y: -f,
            z: f * 3.0,
            w: 1.0,
        }),
        7 => Value::Entity(i as u64 * 1000 + 1),
        _ => Value::str("s"),
    }
}

/// Probes one array of storage kind `kind` with `len` elements in a buffer
/// of capacity `cap` (`cap != len`, both small and distinct from any
/// address), checking that elements sit where the layout says.
fn probe_array(kind: u8, cap: usize, len: usize) -> Option<ArrayLayout> {
    let ak = match kind {
        0 => crate::array::ArrayKind::Values,
        1 => crate::array::ArrayKind::Bool,
        2 => crate::array::ArrayKind::Int,
        3 => crate::array::ArrayKind::Float,
        4 => crate::array::ArrayKind::Vec2,
        5 => crate::array::ArrayKind::Vec3,
        6 => crate::array::ArrayKind::Quat,
        _ => crate::array::ArrayKind::Entity,
    };
    let mut arr = Array::with_kind(ak, cap);
    for i in 0..len {
        arr.push(sample(kind, i));
    }
    if arr.kind() != ak {
        return None;
    }
    let (data, vcap, vlen) = vec_parts(&arr);
    if vcap != cap || vlen != len || data < 4096 {
        return None;
    }
    let mut v = Value::from_array(arr);
    let inner = thin_word(&v)?;
    let (strong, unique_strong) = {
        let Value::Array(rc) = &mut v else {
            return None;
        };
        let (strong, _, us, _) = probe_counts(rc, inner)?;
        (strong, us)
    };
    let Value::Array(rc) = &v else { return None };
    let cell = Rc::as_ptr(rc);
    let cell_addr = cell as usize;
    let arr_ptr = rc.as_ptr();
    let arr_addr = arr_ptr as usize;
    let cell_size = size_of::<RefCell<Array>>();
    let arr_size = size_of::<Array>();
    if cell_addr < inner || arr_addr < cell_addr || arr_addr + arr_size > cell_addr + cell_size {
        return None;
    }
    let cbytes = cell.cast::<u8>();
    // The `Array`: tag byte at 0 (`repr(C, u8)`), the `Vec` from offset 8.
    // SAFETY: `arr_ptr` points to the live `Array` inside the cell (no
    // borrow is active, nothing writes it); its first byte is the
    // initialized discriminant.
    let tag = unsafe { *arr_ptr.cast::<u8>() };
    if tag != kind {
        return None;
    }
    let mut vec_words = [0usize; 3];
    for (i, w) in vec_words.iter_mut().enumerate() {
        // SAFETY: bytes `8 + 8 i .. 16 + 8 i` (i < 3) of the 32-byte
        // `Array` are its `Vec`'s three initialized words.
        *w = unsafe { word_at(arr_ptr.cast::<u8>(), 8 + W * i) };
    }
    let di = unique_index(&vec_words, |&w| w == data)?;
    let li = unique_index(&vec_words, |&w| w == len)?;
    let ci = unique_index(&vec_words, |&w| w == cap)?;
    if di == li || di == ci || li == ci {
        return None;
    }
    // The borrow flag: the cell is the `Array` plus exactly one word (so
    // no padding exists to misread); that word must read 0 unborrowed,
    // more than 0 while shared (growing with a second shared borrow) and
    // less than 0 while exclusive.
    if cell_size != arr_size + W {
        return None;
    }
    let flag_off = if arr_addr == cell_addr {
        arr_size
    } else if arr_addr == cell_addr + W {
        0
    } else {
        return None;
    };
    let read = || -> isize {
        // SAFETY: `flag_off .. flag_off + W` is the cell's one word
        // outside the `Array`, an initialized integer (the cell has no
        // padding: its size is the `Array` plus that word); the pointer is
        // derived from the `Rc`, valid for the whole cell. Reading it while
        // a `Ref`/`RefMut` exists is a read of a `Cell`, which shared
        // references to it allow.
        unsafe { word_at(cbytes, flag_off) as isize }
    };
    let free = read();
    let (shared, shared2) = {
        let _a = rc.try_borrow().ok()?;
        let s1 = read();
        let _b = rc.try_borrow().ok()?;
        (s1, read())
    };
    let excl = {
        let _m = rc.try_borrow_mut().ok()?;
        read()
    };
    if free != 0 || shared <= 0 || shared2 <= shared || excl >= 0 || read() != 0 {
        return None;
    }
    let rel = |addr: usize| i32::try_from(addr.checked_sub(inner)?).ok();
    let l = ArrayLayout {
        flag: rel(cell_addr + flag_off)?,
        tag: rel(arr_addr)?,
        data: rel(arr_addr + 8 + W * di)?,
        len: rel(arr_addr + 8 + W * li)?,
        cap: rel(arr_addr + 8 + W * ci)?,
        strong,
        unique_strong,
    };
    // Elements where the layout says, for every kind.
    if !elements_match(kind, data, len) {
        return None;
    }
    Some(l)
}

/// Checks that element `i` of an array of kind `kind` built from
/// [`sample`] reads back from `data + i * size` as machine code reads it.
fn elements_match(kind: u8, data: usize, len: usize) -> bool {
    let p = data as *const u8;
    (0..len).all(|i| {
        // SAFETY: `data` is the live buffer of the probed array (alive in
        // the caller), holding `len` initialized elements of the kind's
        // payload type; each read below stays inside element `i`.
        unsafe {
            match (kind, sample(kind, i)) {
                (0, _) => *p.add(24 * i) == 8, // a `Value::Str`: tag 8
                (1, Value::Bool(b)) => *p.add(i) == u8::from(b),
                (2, Value::Int(x)) => p.add(8 * i).cast::<i64>().read_unaligned() == x,
                (3, Value::Float(x)) => {
                    p.add(8 * i).cast::<f64>().read_unaligned().to_bits() == x.to_bits()
                }
                (4, Value::Vec2(v)) => {
                    let q = p.add(8 * i).cast::<f32>();
                    q.read_unaligned() == v.x && q.add(1).read_unaligned() == v.y
                }
                (5, Value::Vec3(v)) => {
                    let q = p.add(12 * i).cast::<f32>();
                    q.read_unaligned() == v.x
                        && q.add(1).read_unaligned() == v.y
                        && q.add(2).read_unaligned() == v.z
                }
                (6, Value::Quat(v)) => {
                    let q = p.add(16 * i).cast::<f32>();
                    q.read_unaligned() == v.x
                        && q.add(1).read_unaligned() == v.y
                        && q.add(2).read_unaligned() == v.z
                        && q.add(3).read_unaligned() == v.w
                }
                (7, Value::Entity(x)) => p.add(8 * i).cast::<u64>().read_unaligned() == x,
                _ => false,
            }
        }
    })
}

/// Offsets of one struct or enum object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FatLayout {
    addr: i32,
    len: i32,
    strong: i32,
    weak: i32,
    unique_strong: i64,
    unique_weak: i64,
    /// Field 0 (struct) or payload 0 (enum).
    items: i32,
    /// Enum tag (`-1` for structs).
    tag: i32,
}

/// Finds the strong and weak count words of the `Rc` whose value starts at
/// `value` and whose allocation starts at `inner`, by watching them change
/// under `clone` and `downgrade`; also checks `Rc::get_mut` agrees with
/// "both counts at their unique values".
fn probe_counts<T: ?Sized>(rc: &mut Rc<T>, inner: usize) -> Option<(i32, i32, i64, i64)> {
    let value = Rc::as_ptr(rc).cast::<u8>() as usize;
    let header = value.checked_sub(inner)?;
    // Exactly two header words (no padding to misread): the counts.
    if header != 2 * W {
        return None;
    }
    let base = Rc::as_ptr(rc).cast::<u8>();
    let offs: Vec<usize> = (0..header / W).map(|i| i * W).collect();
    // SAFETY: the words `inner .. value` are the `Rc` allocation's header
    // (counts), initialized and inside the allocation; the pointer is
    // derived from `Rc::as_ptr`, whose provenance covers the allocation.
    let read = |o: usize| -> usize { unsafe { word_at(base.wrapping_sub(header), o) } };
    Rc::get_mut(rc)?;
    let unique: Vec<usize> = offs.iter().map(|&o| read(o)).collect();
    let cloned: Vec<usize> = {
        let _c = Rc::clone(rc);
        offs.iter().map(|&o| read(o)).collect()
    };
    let weak: Vec<usize> = {
        let _w = Rc::downgrade(rc);
        offs.iter().map(|&o| read(o)).collect()
    };
    let si = unique_index(&offs, |o| {
        let i = o / W;
        cloned[i] == unique[i] + 1 && weak[i] == unique[i]
    })?;
    let wi = unique_index(&offs, |o| {
        let i = o / W;
        weak[i] == unique[i] + 1 && cloned[i] == unique[i]
    })?;
    if si == wi || Rc::get_mut(rc).is_none() || read(offs[si]) != unique[si] {
        return None;
    }
    let rel = |o: usize| i32::try_from(o).ok();
    Some((
        rel(offs[si])?,
        rel(offs[wi])?,
        i64::try_from(unique[si]).ok()?,
        i64::try_from(unique[wi]).ok()?,
    ))
}

/// Probes a struct of `n` int fields.
fn probe_struct(n: usize) -> Option<FatLayout> {
    let ty = Rc::new(StructType::new("Probe".into(), "probe".into(), Vec::new()));
    let vals: Vec<Value> = (0..n).map(|i| Value::Int(i as i64 + 100)).collect();
    let mut v = Value::Struct(StructValue::new(&ty, &vals));
    let words = fat_words(&v)?;
    let li = unique_index(&words, |&w| w == n)?;
    let inner = words[1 - li];
    let Value::Struct(rc) = &mut v else {
        return None;
    };
    if rc.fields().len() != n {
        return None;
    }
    let items = (rc.fields().as_ptr() as usize).checked_sub(inner)?;
    let (strong, weak, us, uw) = probe_counts(rc, inner)?;
    let l = FatLayout {
        addr: 8 + 8 * (1 - li as i32),
        len: 8 + 8 * li as i32,
        strong,
        weak,
        unique_strong: us,
        unique_weak: uw,
        items: i32::try_from(items).ok()?,
        tag: -1,
    };
    // Field `i` is a `Value::Int(100 + i)` at `items + 24 i`.
    let ok = (0..n).all(|i| {
        let p = (inner + items + 24 * i) as *const u8;
        // SAFETY: field `i` of the live struct (held by `v`): a 24-byte
        // initialized `Value::Int`, tag byte at 0 and `i64` at 8.
        unsafe { *p == 2 && p.add(8).cast::<i64>().read_unaligned() == 100 + i as i64 }
    });
    ok.then_some(l)
}

/// Probes an enum value with variant tag `tag` and `n` payload values.
fn probe_enum(tag: u32, n: usize) -> Option<FatLayout> {
    let ty = Rc::new(EnumType::new("Probe".into(), "probe".into(), Vec::new()));
    let vals: Vec<Value> = (0..n).map(|i| Value::Int(i as i64 + 200)).collect();
    let mut v = Value::Enum(EnumValue::new(&ty, tag, &vals));
    let words = fat_words(&v)?;
    let li = unique_index(&words, |&w| w == n)?;
    let inner = words[1 - li];
    let Value::Enum(rc) = &mut v else {
        return None;
    };
    if rc.payload().len() != n || rc.tag() != tag {
        return None;
    }
    let items = (rc.payload().as_ptr() as usize).checked_sub(inner)?;
    let tag_off = (std::ptr::from_ref(&rc.tag) as usize).checked_sub(inner)?;
    let (strong, weak, us, uw) = probe_counts(rc, inner)?;
    // SAFETY: `inner + tag_off` is the live enum's `u32` tag field.
    let t = unsafe { ((inner + tag_off) as *const u32).read_unaligned() };
    if t != tag {
        return None;
    }
    let ok = (0..n).all(|i| {
        let p = (inner + items + 24 * i) as *const u8;
        // SAFETY: payload value `i` of the live enum: an initialized
        // `Value::Int`.
        unsafe { *p == 2 && p.add(8).cast::<i64>().read_unaligned() == 200 + i as i64 }
    });
    ok.then_some(FatLayout {
        addr: 8 + 8 * (1 - li as i32),
        len: 8 + 8 * li as i32,
        strong,
        weak,
        unique_strong: us,
        unique_weak: uw,
        items: i32::try_from(items).ok()?,
        tag: i32::try_from(tag_off).ok()?,
    })
}

/// Probes the layouts (see the module docs); `None` on any mismatch.
pub(super) fn probe() -> Option<Layout> {
    // The value tags machine code tests for containers.
    let tags_ok = {
        let ty = Rc::new(StructType::new("P".into(), "p".into(), Vec::new()));
        let ety = Rc::new(EnumType::new("E".into(), "p".into(), Vec::new()));
        let tag = |v: &Value| {
            // SAFETY: the first byte of a `repr(C, u8)` value is its
            // initialized discriminant.
            unsafe { *std::ptr::from_ref(v).cast::<u8>() }
        };
        tag(&Value::array(Vec::new())) == super::ctx::TAG_ARRAY
            && tag(&Value::Struct(StructValue::new(&ty, &[]))) == super::ctx::TAG_STRUCT
            && tag(&Value::Enum(EnumValue::new(&ety, 0, &[]))) == super::ctx::TAG_ENUM
            && size_of::<Rc<StructValue>>() == 2 * W
            && size_of::<Rc<EnumValue>>() == 2 * W
            && size_of::<Rc<RefCell<Array>>>() == W
            && W == 8
    };
    if !tags_ok {
        return None;
    }
    // Arrays: every kind, two sizes each, one layout.
    let mut arr: Option<ArrayLayout> = None;
    for kind in 0..=7u8 {
        for (cap, len) in [(13usize, 5usize), (6, 3)] {
            let l = probe_array(kind, cap, len)?;
            match arr {
                None => arr = Some(l),
                Some(a) if a == l => {}
                Some(_) => return None,
            }
        }
    }
    let arr = arr?;
    // Structs and enums: two shapes each, one layout per type, and the fat
    // pointer words agree between them.
    let s = probe_struct(3)?;
    if probe_struct(5)? != s {
        return None;
    }
    let e = probe_enum(7, 2)?;
    if probe_enum(3, 4)? != e {
        return None;
    }
    if (s.addr, s.len) != (e.addr, e.len) || arr.unique_strong != s.unique_strong {
        return None;
    }
    Some(Layout {
        arr_flag: arr.flag,
        arr_tag: arr.tag,
        arr_data: arr.data,
        arr_len: arr.len,
        arr_cap: arr.cap,
        arr_strong: arr.strong,
        fat_addr: s.addr,
        fat_len: s.len,
        st_strong: s.strong,
        st_weak: s.weak,
        st_fields: s.items,
        unique_strong: s.unique_strong,
        unique_weak: s.unique_weak,
        en_payload: e.items,
        en_tag: e.tag,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails loudly (instead of silently running on the helper fallback)
    /// when a toolchain change moves a field the probe looks for.
    #[test]
    fn the_container_layout_probe_matches_this_toolchain() {
        let l = probe().expect(
            "the JIT's container layout probe failed on this toolchain: \
             machine code would fall back to helpers for every container \
             access; update jit/layout.rs",
        );
        // Sanity: everything is inside the first few words of each object.
        for off in [
            l.arr_flag,
            l.arr_tag,
            l.arr_data,
            l.arr_len,
            l.arr_cap,
            l.arr_strong,
            l.st_strong,
            l.st_weak,
            l.st_fields,
            l.en_payload,
            l.en_tag,
        ] {
            assert!((0..256).contains(&off), "{l:?}");
        }
        assert_ne!(l.fat_addr, l.fat_len);
        assert_eq!(probe(), Some(l), "the probe is deterministic");
    }

    #[test]
    fn unique_index_requires_exactly_one_match() {
        assert_eq!(unique_index(&[1, 2, 3], |&x| x == 2), Some(1));
        assert_eq!(unique_index(&[2, 2, 3], |&x| x == 2), None);
        assert_eq!(unique_index(&[1, 3], |&x| x == 2), None);
    }
}
