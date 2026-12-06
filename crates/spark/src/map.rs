//! Map storage: a hash index over entries, plus a sorted view of them.
//!
//! Spark promises that `for k, v in m`, `m.keys()`, `m.values()` and
//! printing visit entries in ascending key order, which keeps scripts
//! deterministic. A `BTreeMap` gives that order directly, but every lookup
//! walks a tree of nodes (a cache miss per level on large maps), and a loop
//! step had to search the tree again for the key after the previous one.
//!
//! [`SparkMap`] is laid out like a compact dictionary: the entries live in
//! one dense array in insertion order, and a hash table of 32-bit positions
//! finds a key's entry, so `get`, `set`, `has` and `remove` are one probe.
//!
//! * A script's map has keys of one kind (the compiler enforces it), so the
//!   entries are stored with the bare key (`i64`, `u64` or `Rc<str>`)
//!   instead of an enum that has room for every kind: a 32-byte entry for
//!   `{int: int}` instead of 48. A map that somehow gets keys of several
//!   kinds (only a host can do that) falls back to storing [`MapKey`]s.
//!   Lookups take borrowed keys ([`KeyRef`]), so a lookup by a `str` value
//!   neither copies nor reference-counts the string.
//! * Integer and entity keys that lie close together (ids counting up,
//!   grid coordinates) need no hashing: such a table swaps the hash index
//!   for an array with one slot per possible key, where a lookup is one read
//!   and an insertion one write. It does so while the keys span no more
//!   slots than the hash index would have (so it never costs more memory),
//!   stretches the range as keys arrive, and goes back to hashing when a key
//!   lies too far away (see `Direct`). Its slots are in key order, so a long
//!   unsorted tail is sorted by reading them off instead of sorting.
//! * The sorted order is a separate array of entry positions, `order`,
//!   which covers the first `covered` entries. While keys only ever arrive
//!   in ascending order (ids counting up, say) the array stays empty and
//!   the order is the identity. Other new keys go to an unsorted tail
//!   (entries `covered..`). A loop that finds more than a few tail entries
//!   (about the square root of the map's size) merges them into `order`
//!   first: the entries themselves never move, so the hash table needs no
//!   rebuilding. A tail whose keys arrived in ascending or descending order
//!   (ids counting up after one stray key) is not sorted at all, and the
//!   merge copies whichever side is much longer instead of comparing it
//!   entry by entry.
//! * Removing a key leaves its entry in place without a value, so nothing
//!   moves; adding the key again reuses it. Once removed entries outnumber
//!   live ones they are dropped (order kept) and the table rebuilt to
//!   exactly the size the survivors need, so a map that shrank gives its
//!   memory back. A loop that finds many removed entries does the same
//!   before it sorts.
//! * A slot of the hash table holds an entry's position in 26 bits, so a
//!   table takes at most [`SparkMap::MAX_ENTRIES`] live entries (removed
//!   entries hold positions too, and are dropped when the table needs
//!   room). Scripts are stopped far earlier (by [`crate::MAX_MAP_LEN`]); a
//!   host that inserts past the limit gets its value back from
//!   [`SparkMap::insert`].
//! * A loop step continues after the key the previous step returned, so it
//!   sees exactly what a sorted tree would show at that moment, whatever
//!   the body inserted or removed. Steps find their place through a
//!   position hint checked against that key (a binary search when entries
//!   moved) and walk `order` sequentially, considering the few tail entries
//!   as well.
//!
//! Replacing a value never moves anything. Hashing uses a fixed function
//! (no per-process random seed), and no order ever comes from the hash
//! table, so it cannot leak into results either way.

use crate::types::Type;
use crate::value::{MapKey, Value};
use std::cmp::Ordering;
use std::fmt;
use std::rc::Rc;

/// A borrowed map key: what a lookup needs, without building a [`MapKey`]
/// (which would clone a string's reference count, or copy the string).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyRef<'a> {
    /// A `bool` key.
    Bool(bool),
    /// An `int` key.
    Int(i64),
    /// A `str` key.
    Str(&'a str),
    /// An `entity` key.
    Entity(u64),
}

impl<'a> KeyRef<'a> {
    /// The key a value stands for, if it can be a key.
    #[inline]
    pub(crate) fn from_value(v: &'a Value) -> Option<KeyRef<'a>> {
        Some(match v {
            Value::Int(i) => KeyRef::Int(*i),
            Value::Str(s) => KeyRef::Str(s),
            Value::Bool(b) => KeyRef::Bool(*b),
            Value::Entity(e) => KeyRef::Entity(*e),
            _ => return None,
        })
    }

    /// Borrows an owned key.
    #[inline]
    pub(crate) fn of(k: &'a MapKey) -> KeyRef<'a> {
        match k {
            MapKey::Bool(b) => KeyRef::Bool(*b),
            MapKey::Int(i) => KeyRef::Int(*i),
            MapKey::Str(s) => KeyRef::Str(s),
            MapKey::Entity(e) => KeyRef::Entity(*e),
        }
    }

    /// Whether the key has type `ty`.
    pub(crate) fn fits(self, ty: &Type) -> bool {
        matches!(
            (self, ty),
            (KeyRef::Bool(_), Type::Bool)
                | (KeyRef::Int(_), Type::Int)
                | (KeyRef::Str(_), Type::Str)
                | (KeyRef::Entity(_), Type::Entity)
        )
    }
}

/// `a * b` as 128 bits, folded to 64: one multiplication that mixes every
/// input bit into every output bit.
#[inline]
fn fold(a: u64, b: u64) -> u64 {
    let r = u128::from(a).wrapping_mul(u128::from(b));
    #[allow(clippy::cast_possible_truncation)]
    {
        (r as u64) ^ ((r >> 64) as u64)
    }
}

const K0: u64 = 0xa076_1d64_78bd_642f;
const K1: u64 = 0xe703_7ed1_a0b4_28db;
const K2: u64 = 0x8ebc_6af0_9c88_c6e3;

/// The hash of a 64-bit key (an `int` or an `entity`). The index uses the
/// high bits to pick a slot and the low bits as a tag; two folds put
/// well-mixed bits in both, so keys that differ only in a few bits
/// (consecutive ints, multiples of a power of two) still spread over the
/// whole table. (One fold left the high bits of keys below 2^20
/// clustered.)
#[inline]
fn hash_word(x: u64) -> u64 {
    fold(fold(x ^ K0, K1) ^ K2, K1)
}

/// Reads up to 8 bytes at `i` (little endian, zero padded).
#[inline]
fn read_word(s: &[u8], i: usize) -> u64 {
    match s.get(i..i + 8) {
        Some(w) => u64::from_le_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]),
        None => 0,
    }
}

/// Reads 4 bytes at `i` (little endian).
#[inline]
fn read_half(s: &[u8], i: usize) -> u64 {
    match s.get(i..i + 4) {
        Some(w) => u64::from(u32::from_le_bytes([w[0], w[1], w[2], w[3]])),
        None => 0,
    }
}

/// The hash of a string's bytes: reads of the first and last bytes (a few
/// instructions for short keys), and for long ones a block loop over
/// everything before the last 16 bytes whose result goes into the final
/// mix, so every byte counts. The length goes in too, so `"a"` and `"a\0"`
/// differ.
#[inline]
fn hash_bytes(s: &[u8], salt: u64) -> u64 {
    let len = s.len();
    let mut seed = salt ^ (len as u64);
    let (a, b) = if len >= 16 {
        seed ^= K0;
        let mut i = 0;
        while i + 16 < len {
            let (x, y) = (read_word(s, i), read_word(s, i + 8));
            // The plain words and the old seed are mixed in beside the
            // product: a block that makes one factor zero would otherwise
            // erase the other word and everything before it.
            seed = fold(x ^ K1, y ^ seed) ^ x ^ y.rotate_left(32) ^ seed.rotate_left(17);
            i += 16;
        }
        (read_word(s, len - 16), read_word(s, len - 8))
    } else if len >= 8 {
        (read_word(s, 0), read_word(s, len - 8))
    } else if len >= 4 {
        (read_half(s, 0), read_half(s, len - 4))
    } else if len > 0 {
        // First, middle and last byte.
        let c = |i: usize| u64::from(s.get(i).copied().unwrap_or(0));
        ((c(0) << 16) | (c(len >> 1) << 8) | c(len - 1), 0)
    } else {
        (0, 0)
    };
    fold(a ^ K1 ^ seed, b ^ K2)
}

/// The kinds of keys a table stores, and what it needs of each: hashing,
/// equality and order against a borrowed key, and conversion to and from
/// the public key types.
trait Key: Clone + Sized {
    /// Whether [`Key::prefix`] is meaningful: an order-preserving map of the
    /// key to a `u64`, which lets the tail be sorted as plain integers.
    const PREFIX: bool;
    /// The hash of a key of this kind (anything else may hash to anything),
    /// under the table's `salt`.
    fn hash_ref(k: KeyRef<'_>, salt: u64) -> u64;
    /// Whether the stored key is `k`.
    fn eq_ref(&self, k: KeyRef<'_>) -> bool;
    /// The order of the stored key against `k`.
    fn cmp_ref(&self, k: KeyRef<'_>) -> Ordering;
    /// The order of two stored keys.
    fn cmp_key(&self, other: &Self) -> Ordering;
    /// The stored key, borrowed.
    fn key_ref(&self) -> KeyRef<'_>;
    /// The stored key as a value.
    fn to_value(&self) -> Value;
    /// The stored key as a public key.
    fn to_key(&self) -> MapKey;
    /// The key a value stands for, if it is of this kind.
    fn from_value(v: &Value) -> Option<Self>;
    /// An order-preserving integer for the key (see [`Key::PREFIX`]).
    fn prefix(&self) -> u64 {
        0
    }
    /// [`Key::prefix`] of a borrowed key, `None` for a key of another kind.
    fn prefix_ref(_k: KeyRef<'_>) -> Option<u64> {
        None
    }
}

impl Key for i64 {
    const PREFIX: bool = true;
    #[inline]
    fn hash_ref(k: KeyRef<'_>, salt: u64) -> u64 {
        match k {
            #[allow(clippy::cast_sign_loss)]
            KeyRef::Int(i) => hash_word(i as u64 ^ salt),
            _ => 0,
        }
    }
    #[inline]
    fn eq_ref(&self, k: KeyRef<'_>) -> bool {
        matches!(k, KeyRef::Int(i) if i == *self)
    }
    #[inline]
    fn cmp_ref(&self, k: KeyRef<'_>) -> Ordering {
        match k {
            KeyRef::Int(i) => self.cmp(&i),
            _ => Ordering::Equal,
        }
    }
    #[inline]
    fn cmp_key(&self, other: &i64) -> Ordering {
        self.cmp(other)
    }
    #[inline]
    fn key_ref(&self) -> KeyRef<'_> {
        KeyRef::Int(*self)
    }
    fn to_value(&self) -> Value {
        Value::Int(*self)
    }
    fn to_key(&self) -> MapKey {
        MapKey::Int(*self)
    }
    fn from_value(v: &Value) -> Option<i64> {
        match v {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
    #[inline]
    fn prefix(&self) -> u64 {
        // Flipping the sign bit makes the signed order the unsigned one.
        #[allow(clippy::cast_sign_loss)]
        {
            (*self as u64) ^ (1 << 63)
        }
    }
    #[inline]
    fn prefix_ref(k: KeyRef<'_>) -> Option<u64> {
        match k {
            KeyRef::Int(i) => Some(i.prefix()),
            _ => None,
        }
    }
}

impl Key for u64 {
    const PREFIX: bool = true;
    #[inline]
    fn hash_ref(k: KeyRef<'_>, salt: u64) -> u64 {
        match k {
            KeyRef::Entity(e) => hash_word(e ^ salt),
            _ => 0,
        }
    }
    #[inline]
    fn eq_ref(&self, k: KeyRef<'_>) -> bool {
        matches!(k, KeyRef::Entity(e) if e == *self)
    }
    #[inline]
    fn cmp_ref(&self, k: KeyRef<'_>) -> Ordering {
        match k {
            KeyRef::Entity(e) => self.cmp(&e),
            _ => Ordering::Equal,
        }
    }
    #[inline]
    fn cmp_key(&self, other: &u64) -> Ordering {
        self.cmp(other)
    }
    #[inline]
    fn key_ref(&self) -> KeyRef<'_> {
        KeyRef::Entity(*self)
    }
    fn to_value(&self) -> Value {
        Value::Entity(*self)
    }
    fn to_key(&self) -> MapKey {
        MapKey::Entity(*self)
    }
    fn from_value(v: &Value) -> Option<u64> {
        match v {
            Value::Entity(e) => Some(*e),
            _ => None,
        }
    }
    #[inline]
    fn prefix(&self) -> u64 {
        *self
    }
    #[inline]
    fn prefix_ref(k: KeyRef<'_>) -> Option<u64> {
        match k {
            KeyRef::Entity(e) => Some(e),
            _ => None,
        }
    }
}

impl Key for Rc<str> {
    const PREFIX: bool = false;
    #[inline]
    fn hash_ref(k: KeyRef<'_>, salt: u64) -> u64 {
        match k {
            KeyRef::Str(s) => hash_bytes(s.as_bytes(), salt),
            _ => 0,
        }
    }
    #[inline]
    fn eq_ref(&self, k: KeyRef<'_>) -> bool {
        matches!(k, KeyRef::Str(s) if s == &**self)
    }
    #[inline]
    fn cmp_ref(&self, k: KeyRef<'_>) -> Ordering {
        match k {
            KeyRef::Str(s) => (**self).cmp(s),
            _ => Ordering::Equal,
        }
    }
    #[inline]
    fn cmp_key(&self, other: &Rc<str>) -> Ordering {
        (**self).cmp(&**other)
    }
    #[inline]
    fn key_ref(&self) -> KeyRef<'_> {
        KeyRef::Str(self)
    }
    fn to_value(&self) -> Value {
        Value::Str(Rc::clone(self))
    }
    fn to_key(&self) -> MapKey {
        MapKey::Str(Rc::clone(self))
    }
    fn from_value(v: &Value) -> Option<Rc<str>> {
        match v {
            Value::Str(s) => Some(Rc::clone(s)),
            _ => None,
        }
    }
}

/// Keys of any kind, ordered bool < int < str < entity.
impl Key for MapKey {
    const PREFIX: bool = false;
    #[inline]
    fn hash_ref(k: KeyRef<'_>, salt: u64) -> u64 {
        match k {
            #[allow(clippy::cast_sign_loss)]
            KeyRef::Int(i) => hash_word(i as u64 ^ salt),
            KeyRef::Entity(e) => hash_word(e ^ salt),
            KeyRef::Bool(b) => hash_word(u64::from(b) ^ salt),
            KeyRef::Str(s) => hash_bytes(s.as_bytes(), salt),
        }
    }
    #[inline]
    fn eq_ref(&self, k: KeyRef<'_>) -> bool {
        KeyRef::of(self) == k
    }
    fn cmp_ref(&self, k: KeyRef<'_>) -> Ordering {
        fn rank(k: KeyRef<'_>) -> u8 {
            match k {
                KeyRef::Bool(_) => 0,
                KeyRef::Int(_) => 1,
                KeyRef::Str(_) => 2,
                KeyRef::Entity(_) => 3,
            }
        }
        match (KeyRef::of(self), k) {
            (KeyRef::Bool(a), KeyRef::Bool(b)) => a.cmp(&b),
            (KeyRef::Int(a), KeyRef::Int(b)) => a.cmp(&b),
            (KeyRef::Str(a), KeyRef::Str(b)) => a.cmp(b),
            (KeyRef::Entity(a), KeyRef::Entity(b)) => a.cmp(&b),
            (a, b) => rank(a).cmp(&rank(b)),
        }
    }
    fn cmp_key(&self, other: &MapKey) -> Ordering {
        self.cmp(other)
    }
    #[inline]
    fn key_ref(&self) -> KeyRef<'_> {
        KeyRef::of(self)
    }
    fn to_value(&self) -> Value {
        MapKey::to_value(self)
    }
    fn to_key(&self) -> MapKey {
        self.clone()
    }
    fn from_value(v: &Value) -> Option<MapKey> {
        MapKey::from_value(v)
    }
}

/// Sorts `v` by the `bits` bits starting at bit `low` (the rest is payload):
/// least-significant-digit radix sort with the fewest passes that keep the
/// digits at 11 bits or less (the counters of a pass stay in the L1 cache),
/// counting every digit in a single read, and skipping digits on which every
/// element agrees.
fn radix_sort(v: &mut Vec<u64>, low: u32, bits: u32) {
    if v.len() < 2 || bits == 0 {
        return;
    }
    let passes = bits.div_ceil(11);
    let width = bits.div_ceil(passes);
    let radix = 1usize << width;
    let mask = (radix - 1) as u64;
    let digit = |x: u64, pass: u32| ((x >> (low + pass * width)) & mask) as usize;
    let mut counts = vec![0u32; passes as usize * radix];
    for &x in v.iter() {
        for pass in 0..passes {
            counts[pass as usize * radix + digit(x, pass)] += 1;
        }
    }
    let mut tmp = vec![0u64; v.len()];
    for pass in 0..passes {
        let count = &mut counts[pass as usize * radix..][..radix];
        if count.iter().any(|&c| c as usize == v.len()) {
            continue;
        }
        let mut sum = 0;
        for c in count.iter_mut() {
            let n = *c;
            *c = sum;
            sum += n;
        }
        for &x in v.iter() {
            let d = digit(x, pass);
            tmp[count[d] as usize] = x;
            count[d] += 1;
        }
        std::mem::swap(v, &mut tmp);
    }
}

// Which way the last sort or merge on this thread took, for the tests that
// have to show a shortcut was the one taken.
#[cfg(test)]
thread_local! {
    static PATH: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

/// Records the way taken (see `PATH`); nothing outside of tests.
#[inline(always)]
fn took(_path: &'static str) {
    #[cfg(test)]
    PATH.with(|p| p.set(_path));
}

/// Whether keys spanning `span` (largest minus smallest) fit beside a
/// position in one 64-bit word: the key part gets the bits above the
/// position's.
fn packs(span: u64) -> bool {
    span < 1 << (64 - POS_BITS)
}

/// One entry; `value` is `None` once the key was removed.
#[derive(Clone)]
pub(crate) struct Entry<K> {
    key: K,
    value: Option<Value>,
}

/// Bits of a slot that hold the entry's position (plus one).
const POS_BITS: u32 = 26;
const POS_MASK: u32 = (1 << POS_BITS) - 1;

/// The hash index: an open-addressing table (linear probing, at most half
/// full) of 4-byte slots. A slot holds the position (plus one) of an entry
/// and the low 6 bits of its key's hash, so a probe skips nearly all the
/// entries that merely share a neighbourhood without touching them. A lookup
/// costs two cache misses on a large map (the slot, the entry), and the
/// table is small enough (4 bytes per slot) to stay in cache longer.
///
/// Slots are never removed one by one (removed entries keep theirs until a
/// compaction rebuilds the table), so there are no tombstones.
#[derive(Clone)]
struct Index {
    /// `0` is an empty slot; otherwise `tag << POS_BITS | (position + 1)`.
    slots: Vec<u32>,
    /// `64 - log2(slots.len())`: a hash's home is its top bits.
    shift: u32,
    /// The number of slots in use.
    len: usize,
}

impl Default for Index {
    fn default() -> Index {
        Index {
            slots: Vec::new(),
            shift: 63,
            len: 0,
        }
    }
}

/// The most entries (live or removed) a table holds: a slot has room for
/// the position of one of them plus one.
const MAX_ENTRIES: usize = POS_MASK as usize;

/// A probe sequence longer than this, on insertion, means the hash function
/// is being fed keys that collide.
const LONG_PROBE: usize = 96;

impl Index {
    /// A table with room for `n` entries.
    fn with_capacity(n: usize) -> Index {
        let size = Index::slots_for(n);
        Index {
            slots: vec![0; size],
            shift: 64 - size.trailing_zeros(),
            len: 0,
        }
    }

    /// The number of slots of a table with room for `n` entries.
    fn slots_for(n: usize) -> usize {
        (n.saturating_mul(2) + 1).max(8).next_power_of_two()
    }

    /// The tag a slot keeps of `hash`.
    #[inline]
    fn tag(hash: u64) -> u32 {
        #[allow(clippy::cast_possible_truncation)]
        {
            (hash as u32) & 0x3f
        }
    }

    /// The first slot to look at for `hash`.
    #[inline]
    fn home(&self, hash: u64) -> usize {
        (hash >> self.shift) as usize
    }

    /// The position of the entry for `hash` for which `eq` holds.
    #[inline]
    fn find(&self, hash: u64, mut eq: impl FnMut(usize) -> bool) -> Option<usize> {
        let mask = self.slots.len().wrapping_sub(1);
        let tag = Index::tag(hash);
        let mut i = self.home(hash);
        loop {
            let slot = *self.slots.get(i)?;
            if slot == 0 {
                return None;
            }
            if slot >> POS_BITS == tag {
                let pos = (slot & POS_MASK) as usize - 1;
                if eq(pos) {
                    return Some(pos);
                }
            }
            i = (i + 1) & mask;
        }
    }

    /// Whether adding a slot would pass the load limit.
    #[inline]
    fn is_full(&self) -> bool {
        (self.len + 1) * 2 > self.slots.len()
    }

    /// Adds the entry at `pos`, which has no slot; returns how many slots it
    /// had to skip. There must be room (see [`Index::is_full`]).
    #[inline]
    fn insert(&mut self, hash: u64, pos: usize) -> usize {
        let mask = self.slots.len().wrapping_sub(1);
        let mut i = self.home(hash);
        let mut skipped = 0;
        while let Some(slot) = self.slots.get_mut(i) {
            if *slot == 0 {
                #[allow(clippy::cast_possible_truncation)]
                {
                    *slot = Index::tag(hash) << POS_BITS | (pos as u32 + 1);
                }
                self.len += 1;
                break;
            }
            i = (i + 1) & mask;
            skipped += 1;
        }
        skipped
    }
}

/// The direct-addressed index of a table whose keys are dense integers
/// (ids counting up, grid coordinates, a few thousand values among a few
/// thousand more): the slot of a key is its [`Key::prefix`] minus the
/// smallest one, so a lookup is one array read, with no hash, probe or tag
/// to compare, and an insertion is one write. A table uses it while its keys
/// span at most [`max_span`] positions and falls back to hashing when a key
/// would stretch the range further.
#[derive(Clone, Default)]
struct Direct {
    /// The prefix of the key whose slot is `slots[0]`.
    base: u64,
    /// `position + 1` of the entry of each key in range; `0` for no entry.
    /// Empty when the table does not use direct addressing.
    slots: Vec<u32>,
}

impl Direct {
    /// Whether the table is addressed directly.
    #[inline]
    fn is_active(&self) -> bool {
        !self.slots.is_empty()
    }

    /// The offset of the key with prefix `p` in `slots`, if in range.
    #[inline]
    fn offset(&self, p: u64) -> Option<usize> {
        let off = p.wrapping_sub(self.base);
        if off < self.slots.len() as u64 {
            #[allow(clippy::cast_possible_truncation)]
            Some(off as usize)
        } else {
            None
        }
    }

    /// The position of the entry for prefix `p`.
    #[inline]
    fn find(&self, p: u64) -> Option<usize> {
        match *self.slots.get(self.offset(p)?)? {
            0 => None,
            slot => Some(slot as usize - 1),
        }
    }
}

/// The longest range of keys that is addressed directly for a table of `n`
/// entries: as many slots as the hash index of the same table would have,
/// so direct addressing never costs more memory (and a range that is half
/// full or more costs less).
fn max_span(n: usize) -> u64 {
    Index::slots_for(n) as u64
}

/// The smallest table that looks at its keys for dense ranges.
const MIN_DIRECT: usize = 16;

/// A map's entries with one kind of key (see the module docs).
#[derive(Clone)]
struct Table<K> {
    /// Every key at most once, live or removed, in insertion order.
    entries: Vec<Entry<K>>,
    /// The position in `entries` of every entry, by key hash.
    index: Index,
    /// The positions of `entries[..covered]` in ascending key order; empty
    /// while that order is the identity (`0..covered`).
    order: Vec<u32>,
    /// How many entries (from the front) `order` covers.
    covered: usize,
    /// The number of entries with a value.
    live: usize,
    /// Where in `order` the last loop step found its entry.
    hint: usize,
    /// Mixed into every hash; changes when keys are found to collide.
    salt: u64,
    /// Entries added since the salt last changed.
    added: usize,
    /// How many entries the table takes before it refuses more (see
    /// [`MAX_ENTRIES`]; only tests lower it).
    max_entries: usize,
    /// The index of a table with dense integer keys, which then has no hash
    /// index (see [`Direct`]).
    direct: Direct,
    /// The number of entries at which a table with integer keys looks
    /// again whether they are dense enough for [`Direct`].
    next_check: usize,
}

impl<K> Default for Table<K> {
    fn default() -> Self {
        Table {
            entries: Vec::new(),
            index: Index::default(),
            order: Vec::new(),
            covered: 0,
            live: 0,
            hint: usize::MAX,
            salt: 0,
            added: 0,
            max_entries: MAX_ENTRIES,
            direct: Direct::default(),
            next_check: MIN_DIRECT,
        }
    }
}

impl<K> Table<K> {
    /// The value of the live entry with `hash` for whose key `eq` holds.
    #[inline]
    fn get_where(&self, hash: u64, eq: impl Fn(&K) -> bool) -> Option<&Value> {
        let entries = &self.entries;
        let pos = self
            .index
            .find(hash, |i| entries.get(i).is_some_and(|e| eq(&e.key)))?;
        entries.get(pos)?.value.as_ref()
    }
}

impl Table<i64> {
    /// The value under the int key `i`: the lookup that scripts do most.
    #[inline]
    fn get_int(&self, i: i64) -> Option<&Value> {
        if self.direct.is_active() {
            let pos = self.direct.find(i.prefix())?;
            return self.entries.get(pos)?.value.as_ref();
        }
        #[allow(clippy::cast_sign_loss)]
        let hash = hash_word(i as u64 ^ self.salt);
        self.get_where(hash, |k| *k == i)
    }
}

impl<K: Key> Table<K> {
    /// The position in `entries` of the `i`th entry in key order (`i` below
    /// `covered`).
    #[inline]
    fn at(&self, i: usize) -> usize {
        match self.order.get(i) {
            Some(&p) => p as usize,
            None => i,
        }
    }

    /// The hash of `k` in this table.
    #[inline]
    fn hash(&self, k: KeyRef<'_>) -> u64 {
        K::hash_ref(k, self.salt)
    }

    /// The position of `k`'s entry (live or removed) in the hash index.
    #[inline]
    fn find(&self, hash: u64, k: KeyRef<'_>) -> Option<usize> {
        let entries = &self.entries;
        self.index
            .find(hash, |i| entries.get(i).is_some_and(|e| e.key.eq_ref(k)))
    }

    /// The position of `k`'s entry (live or removed), by whichever index
    /// the table has, and the hash of `k` (`0` when there is no hash index,
    /// see [`Table::push_new`]).
    #[inline]
    fn locate(&self, k: KeyRef<'_>) -> (u64, Option<usize>) {
        if self.direct.is_active() {
            (0, K::prefix_ref(k).and_then(|p| self.direct.find(p)))
        } else {
            let hash = self.hash(k);
            (hash, self.find(hash, k))
        }
    }

    #[inline]
    fn get(&self, k: KeyRef<'_>) -> Option<&Value> {
        self.entries.get(self.locate(k).1?)?.value.as_ref()
    }

    #[inline]
    fn get_mut(&mut self, k: KeyRef<'_>) -> Option<&mut Value> {
        let i = self.locate(k).1?;
        self.entries.get_mut(i)?.value.as_mut()
    }

    /// Rebuilds the position table for room for `capacity` entries, hashing
    /// every key again (after the salt changed, or the entries moved).
    fn rebuild_index(&mut self, capacity: usize) {
        let mut index = Index::with_capacity(capacity.max(self.entries.len()));
        for (i, e) in self.entries.iter().enumerate() {
            index.insert(K::hash_ref(e.key.key_ref(), self.salt), i);
        }
        self.index = index;
    }

    /// Whether the table has room for one more entry, dropping removed
    /// entries (which still hold positions) if it has to.
    #[inline]
    fn has_room(&mut self) -> bool {
        self.entries.len() < self.max_entries || self.make_room()
    }

    /// [`Table::has_room`] for a table at its limit.
    #[cold]
    #[inline(never)]
    fn make_room(&mut self) -> bool {
        if self.live < self.entries.len() {
            self.compact();
        }
        self.entries.len() < self.max_entries
    }

    /// Appends an entry for a key that has none (the table must have room,
    /// see [`Table::has_room`]). `hash` is the key's hash, if the table has
    /// a hash index (see [`Table::locate`]).
    fn push_new(&mut self, mut hash: u64, key: K, value: Value) {
        let pos = self.entries.len();
        if self.covered == pos
            && self
                .covered
                .checked_sub(1)
                .is_none_or(|last| self.entries[self.at(last)].key.cmp_key(&key) == Ordering::Less)
        {
            // Larger than every other key: the order grows by one.
            if !self.order.is_empty() {
                #[allow(clippy::cast_possible_truncation)]
                self.order.push(pos as u32);
            }
            self.covered += 1;
        }
        let prefix = key.prefix();
        let mut direct = self.direct.is_active();
        if direct && !self.direct_reserve(prefix) {
            // The key is too far from the others for a slot of its own.
            took("direct left");
            self.leave_direct();
            direct = false;
            hash = self.hash(key.key_ref());
        } else if !direct && self.index.is_full() {
            // Time to grow the index: dense integer keys get the direct
            // one, which needs no more of a pass over the entries.
            if self.entries.len() >= MIN_DIRECT && self.try_direct(Some(prefix)) {
                took("direct at growth");
                direct = true;
            } else {
                // Rebuilding reads the keys in storage order and writes the
                // slots independently of one another, which is much
                // cheaper than moving slots one by one.
                let capacity = self.entries.len() + 1;
                self.rebuild_index(capacity);
            }
        }
        self.entries.push(Entry {
            key,
            value: Some(value),
        });
        self.live += 1;
        self.added += 1;
        if direct {
            #[allow(clippy::cast_possible_truncation)]
            if let Some(slot) = self
                .direct
                .offset(prefix)
                .and_then(|o| self.direct.slots.get_mut(o))
            {
                *slot = pos as u32 + 1;
            }
        } else {
            let skipped = self.index.insert(hash, pos);
            if skipped > LONG_PROBE && self.added > self.entries.len() / 4 + 64 {
                // Keys that collide under this salt will not under another
                // one (the attacker would have to find keys that collide
                // under all of them). Rate limited, so rebuilding costs
                // O(1) per insert.
                self.salt = self.salt.wrapping_add(0x9e37_79b9_7f4a_7c15);
                self.added = 0;
                let capacity = self.entries.len();
                self.rebuild_index(capacity);
            }
            if self.entries.len() >= self.next_check && self.try_direct(None) {
                took("direct at check");
            }
        }
    }

    /// Makes room in the direct index for the key with prefix `p`, growing
    /// the range upwards (doubling, so ascending keys cost O(1) each) or
    /// downwards (with room to spare). `false` if the range would grow past
    /// [`max_span`].
    fn direct_reserve(&mut self, p: u64) -> bool {
        if self.direct.offset(p).is_some() {
            return true;
        }
        let len = self.direct.slots.len() as u64;
        let limit = max_span(self.entries.len() + 1);
        if p >= self.direct.base {
            let need = (p - self.direct.base).saturating_add(1);
            if need > limit {
                return false;
            }
            let new_len = need.max((2 * len).min(limit));
            #[allow(clippy::cast_possible_truncation)]
            self.direct.slots.resize(new_len as usize, 0);
        } else {
            let need = self.direct.base - p;
            if len.saturating_add(need) > limit {
                return false;
            }
            let room = (len / 4).max(16);
            let add = (need + room)
                .min(self.direct.base)
                .min(limit.saturating_sub(len))
                .max(need);
            #[allow(clippy::cast_possible_truncation)]
            let mut slots = vec![0u32; add as usize];
            slots.extend_from_slice(&self.direct.slots);
            self.direct.slots = slots;
            self.direct.base -= add;
        }
        true
    }

    /// Goes back to the hash index, for keys that are no longer dense.
    fn leave_direct(&mut self) {
        self.direct = Direct::default();
        let n = self.entries.len();
        self.rebuild_index(n + 1);
        self.next_check = n + n / 2 + 16;
    }

    /// Switches a table with integer keys to the direct index if they (and
    /// the key about to be added, with prefix `extra`) are dense enough (see
    /// [`max_span`]), and schedules the next look at them if not. Returns
    /// whether the table is addressed directly now.
    fn try_direct(&mut self, extra: Option<u64>) -> bool {
        let n = self.entries.len();
        if !K::PREFIX {
            self.next_check = usize::MAX;
            return false;
        }
        self.next_check = n + n / 2 + 16;
        let (lo, hi) = self
            .entries
            .iter()
            .map(|e| e.key.prefix())
            .chain(extra)
            .fold((u64::MAX, 0), |(lo, hi), k| (lo.min(k), hi.max(k)));
        if n == 0 && extra.is_none() || hi - lo >= max_span(n + usize::from(extra.is_some())) {
            return false;
        }
        let span = hi - lo + 1;
        // A little room above for keys that keep coming, within the limit.
        let room = (span + span / 8 + 8).min(max_span(n + usize::from(extra.is_some())));
        #[allow(clippy::cast_possible_truncation)]
        let mut slots = vec![0u32; room.max(span) as usize];
        for (i, e) in self.entries.iter().enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            {
                slots[(e.key.prefix() - lo) as usize] = i as u32 + 1;
            }
        }
        self.direct = Direct { base: lo, slots };
        self.index = Index::default();
        self.next_check = usize::MAX;
        true
    }

    /// Stores `value` under `key`, returning the value it replaced (or, for
    /// a table that is full, the value itself, which was not stored).
    fn insert(&mut self, key: K, value: Value) -> Option<Value> {
        let (hash, found) = self.locate(key.key_ref());
        if let Some(i) = found {
            let entry = self.entries.get_mut(i)?;
            let old = entry.value.replace(value);
            if old.is_none() {
                self.live += 1;
            }
            return old;
        }
        if !self.has_room() {
            return Some(value);
        }
        self.push_new(hash, key, value);
        None
    }

    /// Stores `value` under the key `key` stands for. A key that already has
    /// a value just takes the new one; for a new key (one with no entry, or
    /// only a removed one) `before_new` runs first, with the number of live
    /// entries, and may refuse it.
    fn set_with(
        &mut self,
        key: &Value,
        value: Value,
        before_new: impl FnOnce(usize) -> Result<(), String>,
    ) -> Result<(), String> {
        let fault = || crate::builtins::TYPE_FAULT.to_string();
        let k = KeyRef::from_value(key).ok_or_else(fault)?;
        let (hash, found) = self.locate(k);
        match found {
            Some(i) => {
                if let Some(slot) = self.entries.get_mut(i).and_then(|e| e.value.as_mut()) {
                    *slot = value;
                    return Ok(());
                }
                // A removed key coming back is a new entry as far as the
                // limits go.
                before_new(self.live)?;
                if let Some(e) = self.entries.get_mut(i) {
                    e.value = Some(value);
                    self.live += 1;
                }
            }
            None => {
                before_new(self.live)?;
                let owned = K::from_value(key).ok_or_else(fault)?;
                if !self.has_room() {
                    return Err(format!(
                        "map too large (the limit is {} entries)",
                        self.max_entries
                    ));
                }
                self.push_new(hash, owned, value);
            }
        }
        Ok(())
    }

    /// Removes the entry under `k`, returning its value.
    fn remove(&mut self, k: KeyRef<'_>) -> Option<Value> {
        let i = self.locate(k).1?;
        let old = self.entries.get_mut(i)?.value.take()?;
        self.live -= 1;
        let removed = self.entries.len() - self.live;
        if removed > 32 && removed > self.live {
            self.compact();
        }
        Some(old)
    }

    /// Drops removed entries and rebuilds the index for the rest.
    fn compact(&mut self) {
        self.drop_removed();
        self.reindex();
    }

    /// Rebuilds the index, with room for a few more entries, after the
    /// entries moved.
    fn reindex(&mut self) {
        self.hint = usize::MAX;
        self.direct = Direct::default();
        if self.entries.len() >= MIN_DIRECT && self.try_direct(None) {
            took("direct at reindex");
            return;
        }
        let capacity = self.entries.len() + 1;
        self.rebuild_index(capacity);
    }

    /// Drops removed entries, keeping the order of the rest. The index is
    /// stale afterwards (see [`Table::reindex`]).
    fn drop_removed(&mut self) {
        let n = self.entries.len();
        let materialized = !self.order.is_empty();
        let mut new_pos: Vec<u32> = if materialized {
            vec![u32::MAX; n]
        } else {
            Vec::new()
        };
        let (mut read, mut write, mut kept_front) = (0usize, 0usize, 0usize);
        let covered = self.covered;
        self.entries.retain(|e| {
            let keep = e.value.is_some();
            if keep {
                if read < covered {
                    kept_front += 1;
                }
                if materialized {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        new_pos[read] = write as u32;
                    }
                }
                write += 1;
            }
            read += 1;
            keep
        });
        if materialized {
            self.order.retain_mut(|p| match new_pos[*p as usize] {
                u32::MAX => false,
                np => {
                    *p = np;
                    true
                }
            });
        }
        self.covered = kept_front;
        let len = self.entries.len();
        if self.entries.capacity() > len + len / 2 + 16 {
            self.entries.shrink_to(len + len / 8);
        }
    }

    /// Whether the tail entries (`covered..`) were stored in key order:
    /// `Some(Less)` for ascending, `Some(Greater)` for descending (a tail of
    /// one entry counts as ascending), `None` for neither. Ids counting up
    /// or down are the common case after the first key out of order, and
    /// need no sort. A scan is cheap next to sorting, and costs the inserts
    /// nothing (a flag kept up to date on every insert measurably slowed
    /// them).
    fn tail_run(&self) -> Option<Ordering> {
        let keys = &self.entries[self.covered..];
        let run = |want: Ordering| keys.windows(2).all(|w| w[0].key.cmp_key(&w[1].key) == want);
        if run(Ordering::Less) {
            Some(Ordering::Less)
        } else if run(Ordering::Greater) {
            Some(Ordering::Greater)
        } else {
            None
        }
    }

    /// The positions of the tail entries (`covered..`) in ascending key
    /// order.
    fn sorted_tail(&self) -> Vec<u32> {
        let start = self.covered;
        let entries = &self.entries;
        if let Some(run) = self.tail_run() {
            took("run");
            #[allow(clippy::cast_possible_truncation)]
            let mut tail: Vec<u32> = (start as u32..entries.len() as u32).collect();
            if run == Ordering::Greater {
                tail.reverse();
            }
            return tail;
        }
        #[allow(clippy::cast_possible_truncation)]
        if K::PREFIX {
            // Plain integers sort without chasing the entry for every
            // comparison. Keys within 2^38 of one another (ids, grid
            // coordinates) are packed with their position into one word per
            // entry and sorted by digits; others sort as (key, position)
            // pairs.
            let tail = &entries[start..];
            let (min, max) = tail.iter().fold((u64::MAX, 0), |(lo, hi), e| {
                let k = e.key.prefix();
                (lo.min(k), hi.max(k))
            });
            let span = max.saturating_sub(min);
            if packs(span) {
                took("packed");
                let mut packed: Vec<u64> = tail
                    .iter()
                    .enumerate()
                    .map(|(i, e)| ((e.key.prefix() - min) << POS_BITS) | (start + i) as u64)
                    .collect();
                if packed.len() < 512 {
                    packed.sort_unstable();
                } else {
                    radix_sort(&mut packed, POS_BITS, 64 - span.leading_zeros());
                }
                packed
                    .into_iter()
                    .map(|x| (x & u64::from(POS_MASK)) as u32)
                    .collect()
            } else {
                took("pairs");
                let mut pairs: Vec<(u64, u32)> = tail
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.key.prefix(), (start + i) as u32))
                    .collect();
                pairs.sort_unstable();
                pairs.into_iter().map(|(_, p)| p).collect()
            }
        } else {
            took("compare");
            let mut tail: Vec<u32> = (start as u32..entries.len() as u32).collect();
            tail.sort_unstable_by(|&a, &b| {
                entries[a as usize].key.cmp_key(&entries[b as usize].key)
            });
            tail
        }
    }

    /// Appends the positions of the `r` entries of `order`.
    fn extend_from(&self, out: &mut Vec<u32>, r: std::ops::Range<usize>) {
        if self.order.is_empty() {
            #[allow(clippy::cast_possible_truncation)]
            out.extend(r.map(|i| i as u32));
        } else {
            out.extend_from_slice(&self.order[r]);
        }
    }

    /// The positions of all entries in ascending key order: `order` merged
    /// with the sorted tail.
    fn merged_order(&self) -> Vec<u32> {
        if self.direct.is_active()
            && self.direct.slots.len() < 16 * (self.entries.len() - self.covered)
        {
            // The slots of a directly addressed table are in key order:
            // reading them all is cheaper than sorting a long tail.
            took("direct scan");
            let mut order = Vec::with_capacity(self.entries.len());
            order.extend(
                self.direct
                    .slots
                    .iter()
                    .filter(|&&s| s != 0)
                    .map(|&s| s - 1),
            );
            return order;
        }
        let tail = self.sorted_tail();
        if self.covered == 0 {
            return tail;
        }
        let entries = &self.entries;
        let key = |p: u32| &entries[p as usize].key;
        let mut out = Vec::with_capacity(entries.len());
        if tail.len() * 16 < self.covered {
            // A few new keys: find each one's place in the covered order by
            // binary search and copy the runs in between.
            took("few tail");
            let mut lo = 0;
            for &t in &tail {
                let (mut a, mut b) = (lo, self.covered);
                while a < b {
                    let mid = (a + b) / 2;
                    if key(self.at(mid) as u32).cmp_key(key(t)) == Ordering::Less {
                        a = mid + 1;
                    } else {
                        b = mid;
                    }
                }
                self.extend_from(&mut out, lo..a);
                out.push(t);
                lo = a;
            }
            self.extend_from(&mut out, lo..self.covered);
        } else if self.covered * 16 < tail.len() {
            // A few covered keys in a long sorted tail: the other way
            // round, so the long side is copied, not compared one by one.
            took("few covered");
            let mut lo = 0;
            for i in 0..self.covered {
                #[allow(clippy::cast_possible_truncation)]
                let p = self.at(i) as u32;
                let (mut a, mut b) = (lo, tail.len());
                while a < b {
                    let mid = (a + b) / 2;
                    if key(tail[mid]).cmp_key(key(p)) == Ordering::Less {
                        a = mid + 1;
                    } else {
                        b = mid;
                    }
                }
                out.extend_from_slice(&tail[lo..a]);
                out.push(p);
                lo = a;
            }
            out.extend_from_slice(&tail[lo..]);
        } else {
            took("zip");
            let (mut i, mut j) = (0, 0);
            while i < self.covered && j < tail.len() {
                #[allow(clippy::cast_possible_truncation)]
                let p = self.at(i) as u32;
                if key(p).cmp_key(key(tail[j])) == Ordering::Less {
                    out.push(p);
                    i += 1;
                } else {
                    out.push(tail[j]);
                    j += 1;
                }
            }
            self.extend_from(&mut out, i..self.covered);
            out.extend_from_slice(&tail[j..]);
        }
        out
    }

    /// Merges the tail into the order.
    fn sort(&mut self) {
        if self.covered == self.entries.len() {
            return;
        }
        if self.entries.len() - self.live > self.live / 8 + 16 {
            // Sorting the removed entries too would be wasted work.
            self.compact();
            if self.covered == self.entries.len() {
                return;
            }
        }
        let merged = self.merged_order();
        self.covered = merged.len();
        // The identity order is kept implicit.
        let identity = merged.iter().enumerate().all(|(i, &p)| p as usize == i);
        self.order = if identity { Vec::new() } else { merged };
    }

    /// The positions of the live entries in ascending key order, sorting
    /// the tail in first.
    fn sorted_positions(&mut self) -> impl Iterator<Item = usize> + '_ {
        self.sort();
        (0..self.covered)
            .map(|i| self.at(i))
            .filter(|&p| self.entries[p].value.is_some())
    }

    /// The position of the first live entry (in ascending key order) whose
    /// key is greater than `after`, or of the first entry when `after` is
    /// `None`: one step of a loop over the map, which may have changed
    /// since the previous step.
    fn next_after(&mut self, after: Option<KeyRef<'_>>) -> Option<usize> {
        let tail = self.entries.len() - self.covered;
        if tail > 8 && tail * tail > self.entries.len() {
            self.sort();
        }
        let covered = self.covered;
        let entries = &self.entries;
        let mut i = match after {
            None => 0,
            Some(k) => {
                if self.hint < covered && entries[self.at(self.hint)].key.eq_ref(k) {
                    self.hint + 1
                } else {
                    // The first position whose key is greater than `k`.
                    let (mut a, mut b) = (0, covered);
                    while a < b {
                        let mid = (a + b) / 2;
                        if entries[self.at(mid)].key.cmp_ref(k) == Ordering::Greater {
                            b = mid;
                        } else {
                            a = mid + 1;
                        }
                    }
                    a
                }
            }
        };
        while i < covered && entries[self.at(i)].value.is_none() {
            i += 1;
        }
        let mut best = (i < covered).then(|| (self.at(i), Some(i)));
        // The unsorted tail is short (see above): look at all of it.
        for (t, e) in entries.iter().enumerate().skip(covered) {
            if e.value.is_some()
                && after.is_none_or(|k| e.key.cmp_ref(k) == Ordering::Greater)
                && best.is_none_or(|(b, _)| e.key.cmp_key(&entries[b].key) == Ordering::Less)
            {
                best = Some((t, None));
            }
        }
        let (pos, idx) = best?;
        self.hint = idx.unwrap_or(usize::MAX);
        Some(pos)
    }
}

/// Which table a map has.
#[derive(Clone, Default)]
enum Store {
    /// No entry was ever added: the kind of key is not known yet.
    #[default]
    Empty,
    Int(Table<i64>),
    Entity(Table<u64>),
    Str(Table<Rc<str>>),
    /// Keys of several kinds, or of a kind without a table of its own.
    Mixed(Table<MapKey>),
}

/// Runs `$body` with `$t` bound to the map's table, or `$empty` for a map
/// without one.
macro_rules! on_table {
    ($store:expr, $t:ident => $body:expr, $empty:expr) => {
        match $store {
            Store::Empty => $empty,
            Store::Int($t) => $body,
            Store::Entity($t) => $body,
            Store::Str($t) => $body,
            Store::Mixed($t) => $body,
        }
    };
}

/// The storage behind a Spark map value ([`crate::MapRef`]): a hash index
/// over entries that iterate in ascending key order (see the module docs).
#[derive(Clone, Default)]
pub struct SparkMap {
    store: Store,
}

impl SparkMap {
    /// The most keys a map can hold: a slot of the hash index has 26 bits
    /// for an entry's position (plus one).
    pub const MAX_ENTRIES: usize = MAX_ENTRIES;

    /// An empty map.
    #[must_use]
    pub fn new() -> SparkMap {
        SparkMap::default()
    }

    /// The number of entries.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        on_table!(&self.store, t => t.live, 0)
    }

    /// Whether the map has no entries.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Makes the map able to store a key like `k`: a map starts out
    /// without a table and gets the one for its first key; a key of another
    /// kind turns it into a table for any kind.
    fn prepare(&mut self, k: KeyRef<'_>) {
        let fits = matches!(
            (&self.store, k),
            (Store::Int(_), KeyRef::Int(_))
                | (Store::Entity(_), KeyRef::Entity(_))
                | (Store::Str(_), KeyRef::Str(_))
                | (Store::Mixed(_), _)
        );
        if fits {
            return;
        }
        match (&self.store, k) {
            (Store::Empty, KeyRef::Int(_)) => self.store = Store::Int(Table::default()),
            (Store::Empty, KeyRef::Entity(_)) => self.store = Store::Entity(Table::default()),
            (Store::Empty, KeyRef::Str(_)) => self.store = Store::Str(Table::default()),
            _ => {
                let old = std::mem::take(&mut self.store);
                let mut mixed = Table::default();
                match old {
                    Store::Empty | Store::Mixed(_) => {}
                    Store::Int(mut t) => {
                        for p in t.sorted_positions().collect::<Vec<_>>() {
                            let e = &mut t.entries[p];
                            if let Some(v) = e.value.take() {
                                mixed.insert(MapKey::Int(e.key), v);
                            }
                        }
                    }
                    Store::Entity(mut t) => {
                        for p in t.sorted_positions().collect::<Vec<_>>() {
                            let e = &mut t.entries[p];
                            if let Some(v) = e.value.take() {
                                mixed.insert(MapKey::Entity(e.key), v);
                            }
                        }
                    }
                    Store::Str(mut t) => {
                        for p in t.sorted_positions().collect::<Vec<_>>() {
                            let e = &mut t.entries[p];
                            if let Some(v) = e.value.take() {
                                mixed.insert(MapKey::Str(Rc::clone(&e.key)), v);
                            }
                        }
                    }
                }
                self.store = Store::Mixed(mixed);
            }
        }
    }

    /// Looks `key` up: `None` if it cannot be a key, else the value stored
    /// under it. Like [`SparkMap::get_ref`], with the common kinds of key
    /// matched against the table's kind directly.
    #[inline]
    pub(crate) fn lookup(&self, key: &Value) -> Option<Option<&Value>> {
        Some(match (&self.store, key) {
            (Store::Int(t), Value::Int(i)) => t.get_int(*i),
            (Store::Str(t), Value::Str(s)) => {
                t.get_where(hash_bytes(s.as_bytes(), t.salt), |k| **k == **s)
            }
            (_, key) => self.get_ref(KeyRef::from_value(key)?),
        })
    }

    /// The value stored under `key`.
    #[must_use]
    #[inline]
    pub fn get(&self, key: &MapKey) -> Option<&Value> {
        self.get_ref(KeyRef::of(key))
    }

    /// The value stored under the borrowed key.
    #[inline]
    pub(crate) fn get_ref(&self, k: KeyRef<'_>) -> Option<&Value> {
        match &self.store {
            Store::Empty => None,
            Store::Int(t) => t.get(k),
            Store::Entity(t) => t.get(k),
            Store::Str(t) => t.get(k),
            Store::Mixed(t) => t.get(k),
        }
    }

    /// The value stored under `key`, for in-place updates. (Changing a value
    /// never changes the iteration order.)
    #[must_use]
    #[inline]
    pub fn get_mut(&mut self, key: &MapKey) -> Option<&mut Value> {
        self.get_mut_ref(KeyRef::of(key))
    }

    /// [`SparkMap::get_mut`] with a borrowed key.
    #[inline]
    pub(crate) fn get_mut_ref(&mut self, k: KeyRef<'_>) -> Option<&mut Value> {
        match &mut self.store {
            Store::Empty => None,
            Store::Int(t) => t.get_mut(k),
            Store::Entity(t) => t.get_mut(k),
            Store::Str(t) => t.get_mut(k),
            Store::Mixed(t) => t.get_mut(k),
        }
    }

    /// Whether `key` has an entry.
    #[must_use]
    #[inline]
    pub fn contains_key(&self, key: &MapKey) -> bool {
        self.get(key).is_some()
    }

    /// Stores `value` under `key`, returning the value it replaced.
    ///
    /// A map holds at most [`SparkMap::MAX_ENTRIES`] entries (scripts stop
    /// at [`crate::MAX_MAP_LEN`], far below that, but a host can insert
    /// without such a limit). A new key beyond it is not stored and the
    /// value comes back as `Some`, so nothing is lost silently and
    /// [`SparkMap::len`] shows that the map did not grow; a key that is in
    /// the map is replaced as always.
    #[inline]
    pub fn insert(&mut self, key: MapKey, value: Value) -> Option<Value> {
        self.prepare(KeyRef::of(&key));
        match (&mut self.store, key) {
            (Store::Int(t), MapKey::Int(i)) => t.insert(i, value),
            (Store::Entity(t), MapKey::Entity(e)) => t.insert(e, value),
            (Store::Str(t), MapKey::Str(s)) => t.insert(s, value),
            (Store::Mixed(t), k) => t.insert(k, value),
            _ => None,
        }
    }

    /// Stores `value` under the key `key` stands for (`m[key] = value`).
    /// A key with a value just takes the new one; for a new key (one with
    /// no entry, or only a removed one) `before_new` runs first, with the
    /// current length, and may refuse it. Fails if `key` is not a valid key.
    #[inline]
    pub(crate) fn set_with(
        &mut self,
        key: &Value,
        value: Value,
        before_new: impl FnOnce(usize) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(k) = KeyRef::from_value(key) else {
            return Err(crate::builtins::TYPE_FAULT.to_string());
        };
        self.prepare(k);
        match &mut self.store {
            Store::Int(t) => t.set_with(key, value, before_new),
            Store::Entity(t) => t.set_with(key, value, before_new),
            Store::Str(t) => t.set_with(key, value, before_new),
            Store::Mixed(t) => t.set_with(key, value, before_new),
            Store::Empty => Ok(()),
        }
    }

    /// Removes the entry under `key`, returning its value.
    #[inline]
    pub fn remove(&mut self, key: &MapKey) -> Option<Value> {
        self.remove_ref(KeyRef::of(key))
    }

    /// [`SparkMap::remove`] with a borrowed key.
    #[inline]
    pub(crate) fn remove_ref(&mut self, k: KeyRef<'_>) -> Option<Value> {
        match &mut self.store {
            Store::Empty => None,
            Store::Int(t) => t.remove(k),
            Store::Entity(t) => t.remove(k),
            Store::Str(t) => t.remove(k),
            Store::Mixed(t) => t.remove(k),
        }
    }

    /// Removes every entry.
    pub fn clear(&mut self) {
        self.store = Store::Empty;
    }

    /// Entries in ascending key order.
    #[must_use]
    pub fn iter(&self) -> std::vec::IntoIter<(MapKey, &Value)> {
        macro_rules! ordered {
            ($t:expr) => {{
                let t = $t;
                let merged;
                let n = t.entries.len();
                let order: &[u32] = if t.covered == n {
                    &t.order
                } else {
                    merged = t.merged_order();
                    &merged
                };
                let entry = |p: usize| {
                    let e = &t.entries[p];
                    Some((e.key.to_key(), e.value.as_ref()?))
                };
                if order.is_empty() {
                    (0..n).filter_map(entry).collect::<Vec<_>>()
                } else {
                    order.iter().filter_map(|&p| entry(p as usize)).collect()
                }
            }};
        }
        let entries = match &self.store {
            Store::Empty => Vec::new(),
            Store::Int(t) => ordered!(t),
            Store::Entity(t) => ordered!(t),
            Store::Str(t) => ordered!(t),
            Store::Mixed(t) => ordered!(t),
        };
        entries.into_iter()
    }

    /// Keys in ascending order.
    pub fn keys(&self) -> impl Iterator<Item = MapKey> {
        self.iter().map(|(k, _)| k)
    }

    /// Values in ascending key order.
    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.iter().map(|(_, v)| v)
    }

    /// Entries in storage order, for work whose result does not depend on
    /// the order (sums, "all"/"any" checks, copies).
    pub(crate) fn iter_unordered(&self) -> Unordered<'_> {
        match &self.store {
            Store::Empty => Unordered::Empty,
            Store::Int(t) => Unordered::Int(t.entries.iter()),
            Store::Entity(t) => Unordered::Entity(t.entries.iter()),
            Store::Str(t) => Unordered::Str(t.entries.iter()),
            Store::Mixed(t) => Unordered::Mixed(t.entries.iter()),
        }
    }

    /// The keys as values, in ascending order (sorting the tail first, so
    /// later loops and calls find the map sorted).
    pub(crate) fn keys_sorted(&mut self) -> Vec<Value> {
        on_table!(&mut self.store, t => {
            let positions: Vec<usize> = t.sorted_positions().collect();
            positions.into_iter().map(|p| t.entries[p].key.to_value()).collect()
        }, Vec::new())
    }

    /// The values (cloned), in ascending key order.
    pub(crate) fn values_sorted(&mut self) -> Vec<Value> {
        on_table!(&mut self.store, t => {
            let positions: Vec<usize> = t.sorted_positions().collect();
            positions.into_iter().filter_map(|p| t.entries[p].value.clone()).collect()
        }, Vec::new())
    }

    /// A copy of the map with `f` applied to every value (keys are shared).
    pub(crate) fn map_values(&self, f: impl Fn(&Value) -> Value) -> SparkMap {
        let mut copy = self.clone();
        on_table!(&mut copy.store, t => {
            for e in &mut t.entries {
                if let Some(v) = &mut e.value {
                    *v = f(v);
                }
            }
        }, ());
        copy
    }

    /// One step of a loop over the map: the first entry in ascending key
    /// order after `after` (the first entry for `None`), as a key and a
    /// value. The map may have changed since the previous step.
    pub(crate) fn entry_after(&mut self, after: Option<KeyRef<'_>>) -> Option<(Value, Value)> {
        on_table!(&mut self.store, t => {
            let pos = t.next_after(after)?;
            let e = &t.entries[pos];
            Some((e.key.to_value(), e.value.clone()?))
        }, None)
    }

    /// [`SparkMap::entry_after`] for public keys: the first entry after
    /// `after`, as an owned key and a value.
    pub fn next_after(&mut self, after: Option<&MapKey>) -> Option<(MapKey, &Value)> {
        on_table!(&mut self.store, t => {
            let pos = t.next_after(after.map(KeyRef::of))?;
            let e = &t.entries[pos];
            Some((e.key.to_key(), e.value.as_ref()?))
        }, None)
    }
}

#[cfg(test)]
impl<K: Key> Table<K> {
    /// Panics unless the index, the order and the counters agree with the
    /// entries (test helper).
    fn assert_consistent(&self) {
        let n = self.entries.len();
        for (i, e) in self.entries.iter().enumerate() {
            assert_eq!(self.locate(e.key.key_ref()).1, Some(i), "entry {i}");
        }
        assert_eq!(
            self.live,
            self.entries.iter().filter(|e| e.value.is_some()).count()
        );
        assert!(self.covered <= n);
        assert!(self.order.is_empty() || self.order.len() == self.covered);
        if self.direct.is_active() {
            assert_eq!(self.index.len, 0, "a direct table has no hash index");
            assert!(self.index.slots.is_empty());
            let used = self.direct.slots.iter().filter(|&&s| s != 0).count();
            assert_eq!(used, n);
            assert!(self.direct.slots.len() as u64 <= 2 * max_span(n + 1) + 16);
        } else {
            assert_eq!(self.index.len, n);
        }
    }
}

#[cfg(test)]
impl SparkMap {
    /// [`Table::assert_consistent`] of whichever table the map has.
    fn assert_consistent(&self) {
        on_table!(&self.store, t => t.assert_consistent(), ());
    }
}

/// The entries of a map in storage order (see [`SparkMap::iter_unordered`]).
pub(crate) enum Unordered<'a> {
    Empty,
    Int(std::slice::Iter<'a, Entry<i64>>),
    Entity(std::slice::Iter<'a, Entry<u64>>),
    Str(std::slice::Iter<'a, Entry<Rc<str>>>),
    Mixed(std::slice::Iter<'a, Entry<MapKey>>),
}

impl<'a> Iterator for Unordered<'a> {
    type Item = (KeyRef<'a>, &'a Value);

    fn next(&mut self) -> Option<Self::Item> {
        macro_rules! step {
            ($it:expr) => {
                loop {
                    let e = $it.next()?;
                    if let Some(v) = &e.value {
                        return Some((e.key.key_ref(), v));
                    }
                }
            };
        }
        match self {
            Unordered::Empty => None,
            Unordered::Int(it) => step!(it),
            Unordered::Entity(it) => step!(it),
            Unordered::Str(it) => step!(it),
            Unordered::Mixed(it) => step!(it),
        }
    }
}

impl PartialEq for SparkMap {
    fn eq(&self, other: &SparkMap) -> bool {
        self.len() == other.len()
            && self
                .iter_unordered()
                .all(|(k, v)| other.get_ref(k) == Some(v))
    }
}

impl fmt::Debug for SparkMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl FromIterator<(MapKey, Value)> for SparkMap {
    fn from_iter<I: IntoIterator<Item = (MapKey, Value)>>(iter: I) -> SparkMap {
        let mut map = SparkMap::new();
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn int(i: i64) -> MapKey {
        MapKey::Int(i)
    }

    fn text(s: &str) -> MapKey {
        MapKey::Str(Rc::from(s))
    }

    fn walk(m: &mut SparkMap) -> Vec<i64> {
        let mut out = Vec::new();
        let mut cursor: Option<MapKey> = None;
        while let Some((k, _)) = m.next_after(cursor.as_ref()) {
            let MapKey::Int(i) = k else { unreachable!() };
            out.push(i);
            cursor = Some(k);
        }
        out
    }

    /// The table of an `{int: _}` map.
    fn ints(m: &SparkMap) -> &Table<i64> {
        match &m.store {
            Store::Int(t) => t,
            _ => panic!("not an int table"),
        }
    }

    #[test]
    fn iterates_in_ascending_key_order() {
        let mut m: SparkMap = [5, -3, 9, 0, 2]
            .into_iter()
            .map(|i| (int(i), Value::Int(i * 10)))
            .collect();
        assert_eq!(walk(&mut m), [-3, 0, 2, 5, 9]);
        let keys: Vec<_> = m.keys().collect();
        assert_eq!(keys, [int(-3), int(0), int(2), int(5), int(9)]);
        let values: Vec<_> = m.values().cloned().collect();
        assert_eq!(values[0], Value::Int(-30));
        assert_eq!(m.keys_sorted().len(), 5);
        assert_eq!(m.values_sorted()[4], Value::Int(90));
    }

    #[test]
    fn loop_steps_see_changes_like_a_sorted_tree() {
        let mut m: SparkMap = (0..10).map(|i| (int(i * 10), Value::Unit)).collect();
        let mut seen = Vec::new();
        let mut cursor: Option<MapKey> = None;
        while let Some((k, _)) = m.next_after(cursor.as_ref()) {
            let MapKey::Int(i) = k else { unreachable!() };
            seen.push(i);
            // Remove the next key, add one behind the cursor and one ahead.
            m.remove(&int(i + 10));
            m.insert(int(i - 5), Value::Unit);
            if i == 40 {
                m.insert(int(45), Value::Unit);
            }
            cursor = Some(k);
        }
        assert_eq!(seen, [0, 20, 40, 45, 60, 80]);
        // Every key added behind a cursor is there afterwards.
        assert!(m.contains_key(&int(-5)) && m.contains_key(&int(75)));
    }

    #[test]
    fn layout_follows_inserts_and_removals() {
        // Keys counting up keep the whole array sorted, with no order array.
        let mut m: SparkMap = (0..100).map(|i| (int(i), Value::Int(0))).collect();
        let t = ints(&m);
        assert_eq!((t.covered, t.entries.len(), t.order.len()), (100, 100, 0));
        assert_eq!(m.insert(int(7), Value::Int(1)), Some(Value::Int(0)));
        *m.get_mut(&int(8)).unwrap() = Value::Int(2);
        assert_eq!(m.get(&int(8)), Some(&Value::Int(2)));
        // Removing leaves the entry; adding the key again reuses it.
        assert_eq!(m.remove(&int(3)), Some(Value::Int(0)));
        assert_eq!(m.remove(&int(3)), None);
        assert_eq!((m.len(), ints(&m).entries.len()), (99, 100));
        assert!(!m.contains_key(&int(3)) && m.get_mut(&int(3)).is_none());
        assert_eq!(walk(&mut m).len(), 99);
        m.insert(int(3), Value::Int(5));
        let t = ints(&m);
        assert_eq!((m.len(), t.entries.len(), t.covered), (100, 100, 100));
        // Out-of-order keys go to the tail; a few are looked at in place,
        // more are sorted in by the next loop.
        m.insert(int(-1), Value::Unit);
        m.insert(int(50), Value::Unit);
        assert_eq!(ints(&m).covered, 100);
        assert_eq!(walk(&mut m)[..2], [-1, 0]);
        let t = ints(&m);
        assert_eq!(
            (t.covered, t.entries.len()),
            (100, 101),
            "a tail entry is not worth a sort"
        );
        for i in 0..20 {
            m.insert(int(-100 - i), Value::Unit);
        }
        let keys = walk(&mut m);
        let t = ints(&m);
        assert_eq!(t.covered, t.entries.len(), "a long tail is sorted in");
        assert_eq!((keys.len(), keys[0], keys[120]), (121, -119, 99));
        assert!(keys.windows(2).all(|w| w[0] < w[1]), "{keys:?}");
        // Mostly removed: compacted, order kept.
        for i in 0..90 {
            m.remove(&int(i));
        }
        assert!(
            ints(&m).entries.len() <= 60,
            "{} entries kept",
            ints(&m).entries.len()
        );
        assert_eq!(m.len(), 31);
        let keys = walk(&mut m);
        assert_eq!(keys.len(), 31);
        assert!(keys.windows(2).all(|w| w[0] < w[1]), "{keys:?}");
        assert_eq!(m.get(&int(95)), Some(&Value::Int(0)));
    }

    #[test]
    fn nested_loops_over_one_map_are_independent() {
        let mut m: SparkMap = (0..5).map(|i| (int(i), Value::Unit)).collect();
        let mut pairs = 0;
        let mut outer: Option<MapKey> = None;
        while let Some((k, _)) = m.next_after(outer.as_ref()) {
            pairs += walk(&mut m).len();
            outer = Some(k);
        }
        assert_eq!(pairs, 25);
    }

    #[test]
    fn mixed_and_string_keys_order_and_hash_consistently() {
        let mut m = SparkMap::new();
        for s in ["pear", "apple", "fig", "", "apple\0"] {
            m.insert(text(s), Value::Unit);
        }
        let keys: Vec<String> = m
            .keys()
            .map(|k| match k {
                MapKey::Str(s) => s.to_string(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(keys, ["", "apple", "apple\0", "fig", "pear"]);
        assert!(m.contains_key(&text("apple")));
        assert!(!m.contains_key(&text("appl")));
        assert!(m.get_ref(KeyRef::Str("fig")).is_some());
        assert!(
            m.get_ref(KeyRef::Int(1)).is_none(),
            "another kind is absent"
        );
        let mut e = SparkMap::new();
        e.insert(MapKey::Entity(7), Value::Unit);
        e.insert(MapKey::Bool(true), Value::Unit);
        e.insert(MapKey::Int(7), Value::Unit);
        assert_eq!(e.len(), 3, "an int and an entity with one number differ");
        let first = e.iter().next().map(|(k, _)| k);
        assert_eq!(first, Some(MapKey::Bool(true)));
        // The kinds in order: bool < int < entity.
        let all: Vec<_> = e.keys().collect();
        assert_eq!(all, [MapKey::Bool(true), MapKey::Int(7), MapKey::Entity(7)]);
        let mut cursor = None;
        let mut stepped = Vec::new();
        while let Some((k, _)) = e.next_after(cursor.as_ref()) {
            stepped.push(k.clone());
            cursor = Some(k);
        }
        assert_eq!(stepped, all);
    }

    #[test]
    fn a_map_of_another_kind_of_key_keeps_its_entries() {
        let mut m: SparkMap = (0..20).map(|i| (int(i * 3 % 20), Value::Int(i))).collect();
        m.remove(&int(0));
        assert!(matches!(m.store, Store::Int(_)));
        m.insert(text("x"), Value::Int(100));
        assert!(matches!(m.store, Store::Mixed(_)));
        assert_eq!(m.len(), 20);
        assert_eq!(m.get(&int(3)), Some(&Value::Int(1)));
        assert_eq!(m.get(&text("x")), Some(&Value::Int(100)));
        assert_eq!(m.get(&int(0)), None);
        let keys: Vec<_> = m.keys().collect();
        assert_eq!(keys.len(), 20);
        assert_eq!(keys[0], int(1));
        assert_eq!(keys[19], text("x"));
    }

    #[test]
    fn clear_and_equality() {
        let mut a: SparkMap = (0..50).map(|i| (int(i), Value::Int(i))).collect();
        let b: SparkMap = (0..50).rev().map(|i| (int(i), Value::Int(i))).collect();
        assert_eq!(a, b, "equality does not depend on insertion order");
        a.clear();
        assert!(a.is_empty());
        assert!(walk(&mut a).is_empty());
        assert_ne!(a, b);
        a.insert(text("fresh"), Value::Unit);
        assert_eq!(a.len(), 1, "a cleared map takes keys of any kind");
    }

    #[test]
    fn set_with_replaces_inserts_and_refuses() {
        let mut m = SparkMap::new();
        let mut asked = Vec::new();
        for (k, v) in [(1, 10), (2, 20), (1, 11)] {
            m.set_with(&Value::Int(k), Value::Int(v), |len| {
                asked.push(len);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(asked, [0, 1], "only new keys ask");
        assert_eq!(m.get(&int(1)), Some(&Value::Int(11)));
        // A removed key coming back is asked about, and can be refused.
        m.remove(&int(2));
        let refused = m.set_with(&Value::Int(2), Value::Int(0), |_| Err("no".into()));
        assert_eq!(refused, Err("no".to_string()));
        assert_eq!(m.get(&int(2)), None);
        m.set_with(&Value::Int(2), Value::Int(21), |_| Ok(()))
            .unwrap();
        assert_eq!((m.len(), m.get(&int(2))), (2, Some(&Value::Int(21))));
        // Not a key.
        assert!(
            m.set_with(&Value::Float(1.0), Value::Unit, |_| Ok(()))
                .is_err()
        );
        // A key of another kind turns the table into a mixed one.
        m.set_with(&Value::str("s"), Value::Unit, |_| Ok(()))
            .unwrap();
        assert_eq!(m.len(), 3);
    }

    /// Steps a loop over `m` and `r` (a `BTreeMap`, the order Spark
    /// promises) side by side, checking every step, and lets `change` modify
    /// both between steps.
    fn walk_both<K: Ord + Clone + fmt::Debug>(
        m: &mut SparkMap,
        r: &mut BTreeMap<K, i64>,
        to_key: &impl Fn(&K) -> MapKey,
        mut change: impl FnMut(&mut SparkMap, &mut BTreeMap<K, i64>),
    ) {
        let mut cursor: Option<K> = None;
        loop {
            let want = match &cursor {
                None => r.iter().next(),
                Some(c) => r
                    .range((
                        std::ops::Bound::Excluded(c.clone()),
                        std::ops::Bound::Unbounded,
                    ))
                    .next(),
            }
            .map(|(k, v)| (k.clone(), *v));
            let got = m
                .next_after(cursor.as_ref().map(to_key).as_ref())
                .map(|(k, v)| (k, v.clone()));
            assert_eq!(got, want.clone().map(|(k, v)| (to_key(&k), Value::Int(v))));
            let Some((k, _)) = want else { break };
            cursor = Some(k);
            change(m, r);
        }
    }

    /// Everything the map reports about itself equals the tree's.
    fn assert_same<K: Ord + Clone + fmt::Debug>(
        m: &mut SparkMap,
        r: &BTreeMap<K, i64>,
        to_key: &impl Fn(&K) -> MapKey,
    ) {
        m.assert_consistent();
        assert_eq!(m.len(), r.len());
        let all: Vec<_> = m.iter().map(|(k, v)| (k, v.clone())).collect();
        let want: Vec<_> = r.iter().map(|(k, v)| (to_key(k), Value::Int(*v))).collect();
        assert_eq!(all, want);
        let keys: Vec<_> = m
            .keys_sorted()
            .iter()
            .map(|k| MapKey::new(k.clone()).unwrap())
            .collect();
        assert_eq!(keys, r.keys().map(to_key).collect::<Vec<_>>());
        let vals: Vec<_> = m.values_sorted();
        assert_eq!(vals, r.values().map(|v| Value::Int(*v)).collect::<Vec<_>>());
        for (k, v) in r {
            assert_eq!(m.get(&to_key(k)), Some(&Value::Int(*v)));
        }
    }

    /// Random inserts, removals and loops whose bodies change the map,
    /// against a `BTreeMap` as the reference.
    fn against_a_tree<K: Ord + Clone + fmt::Debug>(
        make: impl Fn(i64) -> K,
        to_key: impl Fn(&K) -> MapKey,
    ) {
        let mut rng = crate::rng::Rng::new(7);
        for round in 0..40 {
            let span = [8, 64, 1000][round % 3];
            let mut m = SparkMap::new();
            let mut r: BTreeMap<K, i64> = BTreeMap::new();
            for step in 0..600 {
                let n = rng.range_int(0, span);
                let k = make(n);
                match rng.range_int(0, 10) {
                    0..=4 => assert_eq!(
                        m.insert(to_key(&k), Value::Int(step)),
                        r.insert(k, step).map(Value::Int)
                    ),
                    5..=7 => assert_eq!(m.remove(&to_key(&k)), r.remove(&k).map(Value::Int)),
                    8 => assert_eq!(
                        m.get(&to_key(&k)),
                        r.get(&k).map(|v| Value::Int(*v)).as_ref()
                    ),
                    _ => {
                        // A loop that inserts and removes as it goes.
                        let mut local = crate::rng::Rng::new(rng.next_u64());
                        walk_both(&mut m, &mut r, &to_key, |m, r| {
                            for _ in 0..local.range_int(0, 3) {
                                let x = make(local.range_int(0, span));
                                if local.range_int(0, 2) == 0 {
                                    m.insert(to_key(&x), Value::Int(-1));
                                    r.insert(x, -1);
                                } else {
                                    m.remove(&to_key(&x));
                                    r.remove(&x);
                                }
                            }
                        });
                    }
                }
                assert_eq!(m.len(), r.len());
                if step % 8 == 0 {
                    m.assert_consistent();
                }
            }
            assert_same(&mut m, &r, &to_key);
        }
    }

    #[test]
    fn matches_a_sorted_tree_under_random_changes() {
        against_a_tree(|n| n, |k| int(*k));
        against_a_tree(|n| n - 40, |k| int(*k));
        against_a_tree(|n| format!("k{n}"), |k| text(k));
        against_a_tree(|n| u64::try_from(n).unwrap(), |k| MapKey::Entity(*k));
        // Keys of every kind in one map: the table for any kind.
        against_a_tree(
            |n| match n % 4 {
                0 => MapKey::Bool(n % 8 == 0),
                1 => MapKey::Int(n),
                2 => MapKey::Str(format!("s{n}").into()),
                _ => MapKey::Entity(n as u64),
            },
            MapKey::clone,
        );
    }

    /// Where an ordinary key `n` lies among the extremes: near `i64::MIN`
    /// below -200, near `i64::MAX` from 200 up, else itself. Increasing in
    /// `n`, so runs of `n` are runs of keys.
    fn extreme(n: i64) -> i64 {
        if n < -200 {
            i64::MIN + (n + 100_000)
        } else if n < 200 {
            n
        } else {
            i64::MAX - 100_000 + (n - 200)
        }
    }

    /// Phases of random keys, runs of keys in ascending or descending order
    /// (the shortcuts of the tail), bulk removals and loops that change the
    /// map, against a `BTreeMap`. `make` must be increasing.
    fn shaped_against_a_tree<K: Ord + Clone + fmt::Debug>(
        seed: u64,
        make: impl Fn(i64) -> K,
        to_key: impl Fn(&K) -> MapKey,
    ) {
        let mut rng = crate::rng::Rng::new(seed);
        for round in 0..30 {
            let mut m = SparkMap::new();
            let mut r: BTreeMap<K, i64> = BTreeMap::new();
            let (mut hi, mut lo) = (300i64, -301i64);
            for step in 0..100i64 {
                match rng.range_int(0, 9) {
                    0 | 1 => {
                        for _ in 0..rng.range_int(1, 30) {
                            let k = make(rng.range_int(-300, 300));
                            assert_eq!(
                                m.insert(to_key(&k), Value::Int(step)),
                                r.insert(k, step).map(Value::Int)
                            );
                        }
                    }
                    2 | 3 => {
                        for _ in 0..rng.range_int(1, 40) {
                            let k = make(hi);
                            hi += 1;
                            m.insert(to_key(&k), Value::Int(step));
                            r.insert(k, step);
                        }
                    }
                    4 => {
                        for _ in 0..rng.range_int(1, 40) {
                            let k = make(lo);
                            lo -= 1;
                            m.insert(to_key(&k), Value::Int(step));
                            r.insert(k, step);
                        }
                    }
                    5 => {
                        // Remove a good part of the keys, at random.
                        let keys: Vec<K> = r.keys().cloned().collect();
                        for k in keys {
                            if rng.range_int(0, 3) == 0 {
                                assert_eq!(m.remove(&to_key(&k)), r.remove(&k).map(Value::Int));
                            }
                        }
                    }
                    6 => {
                        // Remove a stretch of neighbours.
                        let keys: Vec<K> = r.keys().cloned().collect();
                        if !keys.is_empty() {
                            let at = usize::try_from(rng.range_int(0, keys.len() as i64)).unwrap();
                            for k in keys.iter().skip(at).take(50) {
                                assert_eq!(m.remove(&to_key(k)), r.remove(k).map(Value::Int));
                            }
                        }
                    }
                    7 => {
                        let mut local = crate::rng::Rng::new(rng.next_u64());
                        let (mut up, mut down) = (hi, lo);
                        walk_both(&mut m, &mut r, &to_key, |m, r| {
                            let x = match local.range_int(0, 6) {
                                0 => make(local.range_int(-300, 300)),
                                1 => {
                                    up += 1;
                                    make(up)
                                }
                                2 => {
                                    down -= 1;
                                    make(down)
                                }
                                _ => return,
                            };
                            if local.range_int(0, 3) == 0 {
                                m.remove(&to_key(&x));
                                r.remove(&x);
                            } else {
                                m.insert(to_key(&x), Value::Int(-1));
                                r.insert(x, -1);
                            }
                        });
                        (hi, lo) = (up, down);
                    }
                    _ => assert_same(&mut m, &r, &to_key),
                }
                assert_eq!(m.len(), r.len(), "round {round} step {step}");
                m.assert_consistent();
            }
            assert_same(&mut m, &r, &to_key);
        }
    }

    #[test]
    fn runs_removals_and_loops_match_a_sorted_tree() {
        shaped_against_a_tree(1, |n| n, |k| int(*k));
        shaped_against_a_tree(2, extreme, |k| int(*k));
        shaped_against_a_tree(3, |n| format!("k{:08}", n + 100_000), |k| text(k));
        shaped_against_a_tree(
            4,
            |n| u64::try_from(n + 100_000).unwrap(),
            |k| MapKey::Entity(*k),
        );
        // Several kinds: ints, then strings, then entities, as the keys
        // increase.
        shaped_against_a_tree(
            5,
            |n| match n {
                ..-100 => MapKey::Int(n),
                -100..100 => MapKey::Str(format!("s{:05}", n + 1_000).into()),
                _ => MapKey::Entity(u64::try_from(n).unwrap()),
            },
            MapKey::clone,
        );
    }

    #[test]
    fn keys_at_the_extremes_of_int_iterate_in_order_through_changes() {
        let mut m = SparkMap::new();
        let mut r: BTreeMap<i64, i64> = BTreeMap::new();
        for k in [i64::MAX, 0, i64::MIN, 7, -7, i64::MAX - 1, i64::MIN + 1] {
            m.insert(int(k), Value::Int(k));
            r.insert(k, k);
        }
        let mut step = 0;
        walk_both(&mut m, &mut r, &int_key, |m, r| {
            // Keys ahead of the cursor (and the extremes themselves) come
            // and go while the loop runs.
            step += 1;
            if step > 300 {
                return;
            }
            for x in [i64::MIN, i64::MAX, i64::MIN + step, i64::MAX - step, step] {
                if (x ^ step) & 1 == 0 {
                    m.insert(int(x), Value::Int(-1));
                    r.insert(x, -1);
                } else {
                    m.remove(&int(x));
                    r.remove(&x);
                }
            }
        });
        assert_same(&mut m, &r, &int_key);
        // Every key at an extreme, in the tail of a map that has a covered
        // front, sorted both ways.
        let mut m: SparkMap = (0..50).map(|i| (int(i), Value::Int(i))).collect();
        let mut r: BTreeMap<i64, i64> = (0..50).map(|i| (i, i)).collect();
        for k in [
            i64::MAX,
            i64::MIN,
            -1,
            i64::MAX - 5,
            i64::MIN + 5,
            1 << 40,
            -(1 << 40),
        ] {
            m.insert(int(k), Value::Int(k));
            r.insert(k, k);
        }
        assert_same(&mut m, &r, &int_key);
    }

    fn int_key(k: &i64) -> MapKey {
        int(*k)
    }

    #[test]
    fn large_random_maps_keep_every_key_findable() {
        let mut rng = crate::rng::Rng::new(3);
        for kind in 0..2 {
            let mut m = SparkMap::new();
            let mut r: BTreeMap<i64, i64> = BTreeMap::new();
            for i in 0..20_000 {
                let k = rng.range_int(-50_000, 50_000);
                if rng.range_int(0, 4) == 0 {
                    assert_eq!(m.remove(&int(k)).is_some(), r.remove(&k).is_some());
                } else {
                    m.insert(int(k), Value::Int(i));
                    r.insert(k, i);
                }
                if kind == 1 && i % 5000 == 4999 {
                    // Sorting in the middle (a loop) must not disturb lookups.
                    assert_eq!(walk(&mut m), r.keys().copied().collect::<Vec<_>>());
                }
            }
            for (k, v) in &r {
                assert_eq!(m.get(&int(*k)), Some(&Value::Int(*v)));
            }
            assert_eq!(m.len(), r.len());
            assert_eq!(walk(&mut m), r.keys().copied().collect::<Vec<_>>());
        }
    }

    #[test]
    fn string_keys_beyond_the_hash_blocks_are_told_apart() {
        let mut m = SparkMap::new();
        let keys: Vec<String> = (0..300)
            .flat_map(|i| {
                [
                    format!("{i}"),
                    format!("{}{i}", "a".repeat(i % 40)),
                    format!("{i}{}", "z".repeat(i % 37)),
                ]
            })
            .collect();
        for (i, k) in keys.iter().enumerate() {
            m.insert(text(k), Value::Int(i64::try_from(i).unwrap()));
        }
        let distinct: std::collections::BTreeSet<_> = keys.iter().collect();
        assert_eq!(m.len(), distinct.len());
        for k in &keys {
            assert!(m.get(&text(k)).is_some(), "{k}");
        }
        assert!(m.get(&text("a".repeat(41).as_str())).is_none());
    }

    /// A key type whose hash collides until the table changes its salt.
    #[derive(Clone)]
    struct Stuck(i64);

    impl Key for Stuck {
        const PREFIX: bool = false;
        fn hash_ref(k: KeyRef<'_>, salt: u64) -> u64 {
            match k {
                KeyRef::Int(i) if salt == 0 => i.min(0) as u64,
                KeyRef::Int(i) => hash_word(i as u64 ^ salt),
                _ => 0,
            }
        }
        fn eq_ref(&self, k: KeyRef<'_>) -> bool {
            matches!(k, KeyRef::Int(i) if i == self.0)
        }
        fn cmp_ref(&self, k: KeyRef<'_>) -> Ordering {
            match k {
                KeyRef::Int(i) => self.0.cmp(&i),
                _ => Ordering::Equal,
            }
        }
        fn cmp_key(&self, other: &Stuck) -> Ordering {
            self.0.cmp(&other.0)
        }
        fn key_ref(&self) -> KeyRef<'_> {
            KeyRef::Int(self.0)
        }
        fn to_value(&self) -> Value {
            Value::Int(self.0)
        }
        fn to_key(&self) -> MapKey {
            MapKey::Int(self.0)
        }
        fn from_value(v: &Value) -> Option<Stuck> {
            i64::from_value(v).map(Stuck)
        }
    }

    #[test]
    fn colliding_keys_change_the_salt() {
        let mut t: Table<Stuck> = Table::default();
        for i in 0..2000 {
            t.insert(Stuck(i), Value::Int(i));
        }
        assert_ne!(t.salt, 0, "a run of 2000 keys with one hash is noticed");
        for i in 0..2000 {
            let k = KeyRef::Int(i);
            assert_eq!(t.get(k), Some(&Value::Int(i)));
        }
        // After the change a lookup of an absent key ends quickly.
        let longest = (0..2000)
            .map(|i| {
                let mut n = 0;
                t.index.find(t.hash(KeyRef::Int(i)), |_| {
                    n += 1;
                    false
                });
                n
            })
            .max()
            .unwrap();
        assert!(longest < 8, "longest run of equal tags: {longest}");
    }

    #[test]
    fn hashes_spread_strided_keys() {
        // Buckets are the top bits of a hash; the tag the low ones.
        let mut homes = std::collections::BTreeSet::new();
        let mut tags = std::collections::BTreeSet::new();
        for i in 0..1024i64 {
            let h = <i64 as Key>::hash_ref(KeyRef::Int(i << 20), 0);
            homes.insert(h >> 54);
            tags.insert(h & 63);
        }
        assert!(homes.len() > 550, "{} buckets used", homes.len());
        assert!(tags.len() > 60, "{} tags used", tags.len());
        let mut homes = std::collections::BTreeSet::new();
        for i in 0..1024 {
            let s = format!("key{i}");
            homes.insert(<Rc<str> as Key>::hash_ref(KeyRef::Str(&s), 0) >> 54);
        }
        assert!(homes.len() > 550, "{} buckets used", homes.len());
    }

    #[test]
    fn every_byte_of_a_long_string_key_reaches_its_hash() {
        // Keys of one length that differ in a single byte anywhere (also
        // well before the last 16 bytes) must not share a hash.
        for len in [16usize, 17, 31, 32, 33, 40, 64, 100] {
            let base = vec![b'a'; len];
            let mut seen = std::collections::BTreeSet::new();
            seen.insert(hash_bytes(&base, 0));
            for at in 0..len {
                for byte in [b'b', b'z', 0x00, 0xff] {
                    let mut key = base.clone();
                    key[at] = byte;
                    assert!(seen.insert(hash_bytes(&key, 0)), "len {len}, byte {at}");
                }
            }
        }
        // 10 000 keys with a varying prefix and a long common suffix spread
        // over the buckets like short keys do.
        let mut homes = std::collections::BTreeSet::new();
        let mut hashes = std::collections::BTreeSet::new();
        for i in 0..10_000 {
            let s = format!("{i:08}_0123456789abcdefghijklmnopqrstuv");
            let h = hash_bytes(s.as_bytes(), 0);
            hashes.insert(h);
            homes.insert(h >> 54);
        }
        assert_eq!(hashes.len(), 10_000);
        assert!(homes.len() > 1000, "{} buckets used", homes.len());
        // A block equal to a mixing constant does not erase what came
        // before or beside it.
        let mut a = K1.to_le_bytes().to_vec();
        a.extend_from_slice(&[1; 8]);
        a.extend_from_slice(&[7; 16]);
        let mut b = K1.to_le_bytes().to_vec();
        b.extend_from_slice(&[2; 8]);
        b.extend_from_slice(&[7; 16]);
        assert_ne!(hash_bytes(&a, 0), hash_bytes(&b, 0));
    }

    #[test]
    fn long_string_keys_with_a_common_suffix_stay_fast() {
        // Would take minutes if the keys shared one probe chain.
        let mut m = SparkMap::new();
        for i in 0..50_000i64 {
            let key = format!("{i:08}_0123456789abcdefghijklmnopqrstuv");
            m.insert(MapKey::Str(key.into()), Value::Int(i));
        }
        let mut sum = 0;
        for i in 0..50_000i64 {
            let key = format!("{i:08}_0123456789abcdefghijklmnopqrstuv");
            if let Some(Value::Int(v)) = m.get(&MapKey::Str(key.into())) {
                sum += v;
            }
        }
        assert_eq!(sum, 49_999 * 50_000 / 2);
    }

    #[test]
    fn radix_sort_orders_by_the_digits_only() {
        let mut rng = crate::rng::Rng::new(11);
        for bits in [1, 8, 9, 11, 12, 20, 22, 23, 33, 38] {
            let mut v: Vec<u64> = (0..3000u64)
                .map(|i| {
                    let key = u64::try_from(rng.range_int(0, 1 << bits.min(40))).unwrap();
                    (key << POS_BITS) | i
                })
                .collect();
            let mut want = v.clone();
            want.sort_by_key(|x| x >> POS_BITS);
            radix_sort(&mut v, POS_BITS, bits + 1);
            assert_eq!(
                v.iter().map(|x| x >> POS_BITS).collect::<Vec<_>>(),
                want.iter().map(|x| x >> POS_BITS).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn compaction_keeps_order_positions_and_lookups() {
        let mut m = SparkMap::new();
        // Mostly descending keys, so the order is a real permutation.
        for i in (0..200).rev() {
            m.insert(int(i * 2), Value::Int(i));
        }
        assert_eq!(walk(&mut m).len(), 200);
        assert!(!ints(&m).order.is_empty());
        for i in 0..150 {
            m.remove(&int(i * 2));
        }
        assert!(ints(&m).entries.len() < 200, "compacted");
        let want: Vec<i64> = (150..200).map(|i| i * 2).collect();
        assert_eq!(walk(&mut m), want);
        for k in &want {
            assert_eq!(m.get(&int(*k)), Some(&Value::Int(k / 2)));
        }
        m.insert(int(1), Value::Unit);
        assert_eq!(walk(&mut m)[0], 1);
    }

    /// The positions of every entry in key order, as `merged_order` says.
    fn merged_keys(t: &Table<i64>) -> Vec<i64> {
        t.merged_order()
            .iter()
            .map(|&p| t.entries[p as usize].key)
            .collect()
    }

    #[test]
    fn an_ascending_or_descending_tail_is_not_sorted() {
        // Keys counting up, one stray key, then counting up again: the tail
        // (the stray key and what follows) arrived in order.
        let mut m: SparkMap = (0..100).map(|i| (int(i), Value::Unit)).collect();
        m.insert(int(-5), Value::Unit);
        assert_eq!(ints(&m).tail_run(), Some(Ordering::Less), "one entry");
        for i in 200..300 {
            m.insert(int(i), Value::Unit);
        }
        let t = ints(&m);
        assert_eq!((t.covered, t.entries.len()), (100, 201));
        assert_eq!(t.tail_run(), Some(Ordering::Less));
        // The tail's positions are the identity: no sort needed.
        assert_eq!(t.sorted_tail(), (100..201).collect::<Vec<u32>>());
        assert_eq!(PATH.with(std::cell::Cell::get), "run");
        let want: Vec<i64> = [-5].into_iter().chain(0..100).chain(200..300).collect();
        assert_eq!(merged_keys(t), want);
        // Breaking the run midway: the tail is sorted the long way.
        m.insert(int(150), Value::Unit);
        assert_eq!(ints(&m).tail_run(), None);
        let _ = ints(&m).sorted_tail();
        assert_eq!(PATH.with(std::cell::Cell::get), "packed");
        let mut want = want;
        want.push(150);
        want.sort_unstable();
        assert_eq!(merged_keys(ints(&m)), want);
        assert_eq!(walk(&mut m), want);
        assert_eq!(ints(&m).tail_run(), Some(Ordering::Less), "empty tail");

        // Counting down after the stray key.
        let mut m: SparkMap = (100..110).map(|i| (int(i), Value::Unit)).collect();
        for i in (0..100).rev() {
            m.insert(int(i), Value::Unit);
        }
        let t = ints(&m);
        assert_eq!((t.covered, t.tail_run()), (10, Some(Ordering::Greater)));
        assert_eq!(t.sorted_tail(), (10..110).rev().collect::<Vec<u32>>());
        assert_eq!(PATH.with(std::cell::Cell::get), "run");
        let want: Vec<i64> = (0..110).collect();
        assert_eq!(merged_keys(t), want);
        // A run that bends in the middle is neither.
        m.insert(int(2000), Value::Unit);
        m.insert(int(500), Value::Unit);
        assert_eq!(ints(&m).tail_run(), None);
        let keys = walk(&mut m);
        assert!(keys.windows(2).all(|w| w[0] < w[1]) && keys.len() == 112);

        // Strings take the same shortcut.
        let mut m: SparkMap = ["a", "b"]
            .into_iter()
            .map(|s| (text(s), Value::Unit))
            .collect();
        for s in ["A", "B", "C"] {
            m.insert(text(s), Value::Unit);
        }
        let Store::Str(t) = &m.store else { panic!() };
        assert_eq!(t.tail_run(), Some(Ordering::Less));
        let keys: Vec<_> = m.keys().collect();
        assert_eq!(keys, ["A", "B", "C", "a", "b"].map(text));
        let mut m: SparkMap = ["m"].into_iter().map(|s| (text(s), Value::Unit)).collect();
        for s in ["c", "a", "b"] {
            m.insert(text(s), Value::Unit);
        }
        let Store::Str(t) = &m.store else { panic!() };
        assert_eq!(t.tail_run(), None);
        let _ = t.sorted_tail();
        assert_eq!(PATH.with(std::cell::Cell::get), "compare");
        assert_eq!(m.keys().collect::<Vec<_>>(), ["a", "b", "c", "m"].map(text));
    }

    #[test]
    fn merging_copies_whichever_side_is_much_longer() {
        // Covered keys are the even numbers; the tail holds odd ones in a
        // scrambled order, so it is neither a run nor already merged.
        let build = |covered: i64, tail: i64| {
            // Covered keys 1000 + i * gap; tail keys alternately below all
            // of them and between them (all different).
            // Spread out so that direct addressing (which sorts by a scan of
            // its slots) is not an option and the merge branches are tested.
            const SPREAD: i64 = 1 << 12;
            let gap = tail + 2;
            let mut m: SparkMap = (0..covered)
                .map(|i| (int((1000 + i * gap) * SPREAD), Value::Unit))
                .collect();
            let mut rng = crate::rng::Rng::new(5);
            let mut keys: Vec<i64> = (1..tail)
                .map(|j| {
                    if j % 2 == 0 {
                        1000 - 1 - j
                    } else {
                        1000 + (j % covered) * gap + 1 + j / covered
                    }
                })
                .collect();
            for i in (1..keys.len()).rev() {
                let j = usize::try_from(rng.range_int(0, i as i64 + 1)).unwrap();
                keys.swap(i, j);
            }
            // The first key below every covered one starts the tail.
            m.insert(int(999 * SPREAD), Value::Unit);
            for k in &keys {
                m.insert(int(*k * SPREAD), Value::Unit);
            }
            m
        };
        // (covered, tail, the way): few tail entries, few covered entries,
        // comparable ones.
        for (covered, tail, way) in [
            (1000, 10, "few tail"),
            (5, 400, "few covered"),
            (100, 100, "zip"),
            (1, 300, "few covered"),
            (300, 1, "few tail"),
        ] {
            let m = build(covered, tail);
            let t = ints(&m);
            assert_eq!(
                (t.covered as i64, t.entries.len() as i64),
                (covered, covered + tail)
            );
            assert_eq!(
                t.tail_run(),
                if tail == 1 {
                    Some(Ordering::Less)
                } else {
                    None
                }
            );
            let mut want: Vec<i64> = t.entries.iter().map(|e| e.key).collect();
            want.sort_unstable();
            assert_eq!(
                merged_keys(t),
                want,
                "{covered} covered, {tail} in the tail"
            );
            assert_eq!(PATH.with(std::cell::Cell::get), way);
            let mut m = m;
            // A short tail is left alone by a loop; sorting merges it.
            assert_eq!(walk(&mut m), want);
            let sorted: Vec<_> = m.keys_sorted();
            assert_eq!(
                sorted,
                want.iter().map(|&k| Value::Int(k)).collect::<Vec<_>>()
            );
            let t = ints(&m);
            assert_eq!(t.covered, t.entries.len());
        }
    }

    #[test]
    fn keys_far_apart_sort_without_packing_with_their_positions() {
        // Keys that differ by 2^38 or more do not fit beside a position in
        // one word, so the tail sorts as (key, position) pairs.
        assert!(packs((1 << 38) - 1) && !packs(1 << 38) && !packs(u64::MAX));
        let far = [
            i64::MAX,
            i64::MIN,
            0,
            -1,
            1 << 40,
            -(1 << 40),
            12345,
            7,
            i64::MAX - 1,
            i64::MIN + 1,
            1 << 38,
        ];
        let mut m = SparkMap::new();
        m.insert(int(10), Value::Unit);
        for k in far {
            m.insert(int(k), Value::Unit);
        }
        let t = ints(&m);
        let prefixes: Vec<u64> = t.entries[t.covered..]
            .iter()
            .map(|e| e.key.prefix())
            .collect();
        let span = prefixes.iter().max().unwrap() - prefixes.iter().min().unwrap();
        assert!(!packs(span), "the far path is the one under test");
        let _ = t.sorted_tail();
        assert_eq!(PATH.with(std::cell::Cell::get), "pairs");
        let mut want: Vec<i64> = far.into_iter().chain([10]).collect();
        want.sort_unstable();
        assert_eq!(merged_keys(t), want);
        assert_eq!(walk(&mut m), want);

        // A long tail (sorted by digits) with the span just under and just
        // over the limit, and an exactly equal one.
        for span in [(1u64 << 38) - 1, 1 << 38, (1 << 38) + 1] {
            let mut rng = crate::rng::Rng::new(span);
            let mut m = SparkMap::new();
            // One huge key is covered; every other key is in the tail, which
            // spans exactly `span`.
            m.insert(int(i64::MAX), Value::Unit);
            let mut want = vec![i64::MAX];
            let low = i64::MIN + 1;
            for k in [0, span as i64]
                .into_iter()
                .chain((0..3000).map(|_| rng.range_int(0, span as i64)))
            {
                if m.insert(int(low + k), Value::Unit).is_none() {
                    want.push(low + k);
                }
            }
            want.sort_unstable();
            let t = ints(&m);
            assert!(t.tail_run().is_none());
            assert_eq!(packs(span), span < 1 << 38);
            let _ = t.sorted_tail();
            assert_eq!(
                PATH.with(std::cell::Cell::get),
                if packs(span) { "packed" } else { "pairs" }
            );
            assert_eq!(merged_keys(t), want, "span {span}");
            assert_eq!(walk(&mut m), want);
        }
    }

    #[test]
    fn a_position_never_spills_into_the_tag() {
        // The last position a slot can hold keeps its tag and is found
        // again, however full the table is claimed to be.
        let last = MAX_ENTRIES - 1;
        let mut index = Index::with_capacity(4);
        for hash in [0u64, u64::MAX, 0x1234_5678_9abc_def0, 0xdead_beef << 20] {
            index.insert(hash, last);
            assert_eq!(index.find(hash, |p| p == last), Some(last), "{hash:#x}");
            assert_eq!(index.find(hash, |p| p == last - 1), None);
            let tag = Index::tag(hash);
            assert!(
                index
                    .slots
                    .iter()
                    .any(|&s| s >> POS_BITS == tag && s & POS_MASK == last as u32 + 1)
            );
            index = Index::with_capacity(4);
        }
        assert_eq!(SparkMap::MAX_ENTRIES, (1 << POS_BITS) - 1);
        assert_eq!(MAX_ENTRIES + 1, 1 << POS_BITS);
    }

    /// A map of `n` int keys whose table takes at most `max` entries.
    fn limited(n: i64, max: usize) -> SparkMap {
        let t: Table<i64> = Table {
            max_entries: max,
            ..Table::default()
        };
        let mut m = SparkMap {
            store: Store::Int(t),
        };
        for i in 0..n {
            assert_eq!(m.insert(int(i * 10), Value::Int(i)), None);
        }
        m
    }

    #[test]
    fn a_table_at_its_limit_refuses_new_keys_and_hands_the_value_back() {
        let mut m = limited(8, 8);
        // A new key is not stored; its value comes back; nothing else moved.
        assert_eq!(m.insert(int(5), Value::Int(55)), Some(Value::Int(55)));
        assert_eq!((m.len(), m.get(&int(5))), (8, None));
        // Keys already there are replaced as usual.
        assert_eq!(m.insert(int(30), Value::Int(-3)), Some(Value::Int(3)));
        assert_eq!(m.get(&int(30)), Some(&Value::Int(-3)));
        // The script path reports it as an error and stores nothing.
        let err = m.set_with(&Value::Int(5), Value::Int(1), |_| Ok(()));
        assert!(err.is_err_and(|e| e.contains("map too large")), "refused");
        assert_eq!(m.len(), 8);
        assert!(walk(&mut m).len() == 8);
        // Removed entries hold positions until dropped: a full table drops
        // them to make room instead of refusing.
        assert!(m.remove(&int(20)).is_some());
        assert_eq!(ints(&m).entries.len(), 8);
        assert_eq!(m.insert(int(5), Value::Int(55)), None);
        assert_eq!((m.len(), ints(&m).entries.len()), (8, 8));
        assert_eq!(m.get(&int(5)), Some(&Value::Int(55)));
        assert_eq!(m.get(&int(20)), None);
        assert_eq!(walk(&mut m), [0, 5, 10, 30, 40, 50, 60, 70]);
        // A removed key coming back needs no room beyond its own entry.
        assert!(m.remove(&int(70)).is_some());
        m.set_with(&Value::Int(70), Value::Int(7), |_| Ok(()))
            .unwrap();
        assert_eq!(m.get(&int(70)), Some(&Value::Int(7)));
        // At the limit again, with more removals than the limit allows to
        // re-add: each insert drops the removed entries once.
        for k in [0, 5, 10, 30, 40] {
            assert!(m.remove(&int(k)).is_some());
        }
        for k in 100..105 {
            assert_eq!(m.insert(int(k), Value::Unit), None);
        }
        assert_eq!(m.insert(int(105), Value::Unit), Some(Value::Unit));
        assert_eq!(walk(&mut m), [50, 60, 70, 100, 101, 102, 103, 104]);
        // The same through a script's insert path on a fresh limited map.
        let mut m = limited(4, 4);
        let ok = m.set_with(&Value::Int(1), Value::Unit, |_| Ok(()));
        assert!(ok.is_err());
        assert!(
            m.set_with(&Value::Int(10), Value::Int(9), |_| Ok(()))
                .is_ok()
        );
    }

    #[test]
    fn compaction_gives_memory_back_and_keeps_every_lookup() {
        let mut m = SparkMap::new();
        for i in 0..10_000i64 {
            m.insert(int((i * 7919) % 100_003), Value::Int(i));
        }
        let before = ints(&m).index.slots.len();
        for i in 0..10_000i64 {
            if i % 10 != 0 {
                m.remove(&int((i * 7919) % 100_003));
            }
        }
        assert_eq!(m.len(), 1000);
        // Dropping removed entries ran on the way (they never outnumber the
        // live ones for long); one more makes the sizes exact.
        let t = ints(&m);
        assert!(t.entries.len() <= 2 * 1000 + 33, "{} kept", t.entries.len());
        let Store::Int(t) = &mut m.store else {
            panic!()
        };
        t.compact();
        let t = ints(&m);
        assert_eq!(t.entries.len(), 1000);
        // The index and the entries are sized for the survivors.
        assert_eq!(
            t.index.slots.len(),
            Index::with_capacity(t.entries.len() + 1).slots.len()
        );
        assert!(t.index.slots.len() < before);
        assert!(t.entries.capacity() <= t.entries.len() + t.entries.len() / 2 + 16);
        for i in (0..10_000i64).step_by(10) {
            assert_eq!(m.get(&int((i * 7919) % 100_003)), Some(&Value::Int(i)));
        }
        // A loop that finds removed entries drops them before it sorts.
        let mut m: SparkMap = (0..2000).rev().map(|i| (int(i), Value::Int(i))).collect();
        for i in 0..1900 {
            m.remove(&int(i * 31 % 2000));
        }
        let live = m.len();
        let keys = walk(&mut m);
        assert_eq!(keys.len(), live);
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
        let t = ints(&m);
        assert_eq!(t.covered, t.entries.len());
        assert!(t.entries.len() <= live + live / 8 + 16);
        for k in &keys {
            assert_eq!(m.get(&int(*k)), Some(&Value::Int(*k)));
        }
    }

    /// The table of an `{int: _}` map, mutably.
    fn ints_mut(m: &mut SparkMap) -> &mut Table<i64> {
        match &mut m.store {
            Store::Int(t) => t,
            _ => panic!("not an int table"),
        }
    }

    fn way() -> &'static str {
        PATH.with(std::cell::Cell::get)
    }

    #[test]
    fn dense_int_keys_get_the_direct_index_and_sparse_ones_do_not() {
        // Ids counting up: direct as soon as there are a few of them.
        let mut m = SparkMap::new();
        for i in 0..1000 {
            m.insert(int(i), Value::Int(i));
            if i == 15 {
                // Sixteen keys: the first look.
                assert_eq!(way(), "direct at check");
                assert!(ints(&m).direct.is_active());
            }
        }
        let t = ints(&m);
        assert!(t.direct.is_active() && t.index.slots.is_empty());
        assert!(t.direct.slots.len() <= 2048, "{}", t.direct.slots.len());
        m.assert_consistent();
        for i in 0..1000 {
            assert_eq!(m.get(&int(i)), Some(&Value::Int(i)));
        }
        assert_eq!(
            (m.get(&int(1000)), m.get(&int(-1)), m.get(&int(i64::MAX))),
            (None, None, None)
        );
        // Keys of another kind are absent, not mistaken for their number.
        assert!(m.get_ref(KeyRef::Str("1")).is_none() && m.get_ref(KeyRef::Entity(1)).is_none());
        assert!(m.get_ref(KeyRef::Bool(true)).is_none());
        // Sparse keys never leave the hash index.
        let mut m = SparkMap::new();
        for i in 0..1000i64 {
            m.insert(int(i << 30), Value::Int(i));
        }
        assert!(!ints(&m).direct.is_active() && !ints(&m).index.slots.is_empty());
        m.assert_consistent();
        for i in 0..1000i64 {
            assert_eq!(m.get(&int(i << 30)), Some(&Value::Int(i)));
        }
        // So do small maps, and strings.
        let m: SparkMap = (0..10).map(|i| (int(i), Value::Unit)).collect();
        assert!(!ints(&m).direct.is_active());
        let mut m = SparkMap::new();
        for i in 0..100 {
            m.insert(text(&i.to_string()), Value::Unit);
        }
        let Store::Str(t) = &m.store else { panic!() };
        assert!(!t.direct.is_active());
    }

    #[test]
    fn a_key_far_from_the_others_sends_the_table_back_to_hashing_and_compaction_returns() {
        let mut m: SparkMap = (0..500).map(|i| (int(i), Value::Int(i))).collect();
        assert!(ints(&m).direct.is_active());
        // Within reach, the range stretches; out of reach, it does not.
        m.insert(int(900), Value::Int(900));
        assert!(
            ints(&m).direct.is_active(),
            "no more slots than a hash index"
        );
        m.assert_consistent();
        m.insert(int(1 << 40), Value::Int(-1));
        assert_eq!(way(), "direct left");
        assert!(!ints(&m).direct.is_active());
        m.assert_consistent();
        for i in (0..500).chain([900]) {
            assert_eq!(m.get(&int(i)), Some(&Value::Int(i)));
        }
        assert_eq!(m.get(&int(1 << 40)), Some(&Value::Int(-1)));
        // The outlier goes; once the removed entry is dropped the rest is
        // dense again.
        assert_eq!(m.remove(&int(1 << 40)), Some(Value::Int(-1)));
        ints_mut(&mut m).compact();
        assert_eq!(way(), "direct at reindex");
        assert!(ints(&m).direct.is_active());
        m.assert_consistent();
        assert_eq!(m.len(), 501);
        assert_eq!(walk(&mut m).len(), 501);
        // A table that fell back is not looked at again for a while (it
        // would be a pass over the entries per insert otherwise).
        let mut m: SparkMap = (0..500).map(|i| (int(i), Value::Unit)).collect();
        m.insert(int(1 << 40), Value::Unit);
        let t = ints(&m);
        assert!(t.next_check > t.entries.len() + 100, "{}", t.next_check);
    }

    #[test]
    fn the_direct_range_stretches_down_and_up_in_both_directions() {
        // Keys counting down from the middle of the int range.
        let mut m = SparkMap::new();
        for i in 0..2000i64 {
            m.insert(int(10_000 - i), Value::Int(i));
        }
        assert!(ints(&m).direct.is_active());
        m.assert_consistent();
        // Through zero into the negatives, and back up past the start.
        for i in 0..1500i64 {
            m.insert(int(-i), Value::Int(-i));
        }
        for i in 10_001..11_000 {
            m.insert(int(i), Value::Int(i));
        }
        assert!(
            ints(&m).direct.is_active(),
            "{}",
            ints(&m).direct.slots.len()
        );
        m.assert_consistent();
        let mut want: Vec<i64> = (8_001..=10_000)
            .chain(-1499..=0)
            .chain(10_001..11_000)
            .collect();
        want.sort_unstable();
        assert_eq!(m.len(), want.len());
        assert_eq!(walk(&mut m), want);
        for k in &want {
            assert!(m.get(&int(*k)).is_some());
        }
        // Entity ids work the same way, down to id 0.
        let mut e = SparkMap::new();
        for i in (0..300u64).rev() {
            e.insert(MapKey::Entity(i), Value::Unit);
        }
        let Store::Entity(t) = &e.store else { panic!() };
        assert!(t.direct.is_active());
        assert_eq!(t.direct.base, 0);
        e.assert_consistent();
        assert!(e.get(&MapKey::Entity(0)).is_some() && e.get(&MapKey::Entity(300)).is_none());
        // The bottom and top of the int range sit next to each other in
        // prefix space only when they are close: here they are not.
        let mut m: SparkMap = (0..100).map(|i| (int(i64::MIN + i), Value::Unit)).collect();
        assert!(ints(&m).direct.is_active());
        m.insert(int(i64::MAX), Value::Unit);
        assert!(!ints(&m).direct.is_active());
        m.assert_consistent();
        assert_eq!(walk(&mut m).len(), 101);
    }

    #[test]
    fn a_range_that_fills_up_moves_to_direct_addressing_at_a_check() {
        // Up to 60 000 of the 100 003 keys of a range: the range costs more
        // than a hash index (131 072 slots from 32 768 entries on) until
        // enough have arrived, and the table looks again every so often.
        let mut m = SparkMap::new();
        let mut direct_at = None;
        for i in 0..60_000i64 {
            m.insert(int(i * 7919 % 100_003), Value::Int(i));
            if direct_at.is_none() && ints(&m).direct.is_active() {
                direct_at = Some(i);
                assert!(
                    way() == "direct at check" || way() == "direct at growth",
                    "{}",
                    way()
                );
            }
        }
        let at = direct_at.expect("the keys are dense enough at the end");
        assert!(at > 32_000, "switched at {at}");
        m.assert_consistent();
        for i in 0..60_000i64 {
            assert_eq!(m.get(&int(i * 7919 % 100_003)), Some(&Value::Int(i)));
        }
    }

    #[test]
    fn a_window_of_keys_that_drifts_matches_a_sorted_tree() {
        // Keys near a centre that moves around: the direct range stretches,
        // falls back, comes back at a compaction.
        let mut rng = crate::rng::Rng::new(77);
        let mut m = SparkMap::new();
        let mut r: BTreeMap<i64, i64> = BTreeMap::new();
        let mut centre = 0i64;
        for step in 0..6000i64 {
            centre += rng.range_int(-6, 7);
            if step % 997 == 0 {
                centre += rng.range_int(-100_000, 100_000);
            }
            let k = centre + rng.range_int(-40, 40);
            match rng.range_int(0, 10) {
                0..=5 => assert_eq!(
                    m.insert(int(k), Value::Int(step)),
                    r.insert(k, step).map(Value::Int)
                ),
                6..=8 => assert_eq!(m.remove(&int(k)), r.remove(&k).map(Value::Int)),
                _ => {
                    assert_eq!(m.get(&int(k)), r.get(&k).map(|v| Value::Int(*v)).as_ref());
                }
            }
            if step % 500 == 499 {
                assert_same(&mut m, &r, &int_key);
            }
        }
        assert_same(&mut m, &r, &int_key);
    }

    #[test]
    fn a_long_tail_of_dense_keys_is_read_off_the_direct_index_in_order() {
        // Dense keys inserted in a scrambled order: the sort is a scan.
        let mut rng = crate::rng::Rng::new(9);
        let mut keys: Vec<i64> = (-500..2500).collect();
        for i in (1..keys.len()).rev() {
            let j = usize::try_from(rng.range_int(0, i as i64 + 1)).unwrap();
            keys.swap(i, j);
        }
        let mut m = SparkMap::new();
        for k in &keys {
            m.insert(int(*k), Value::Int(*k));
        }
        let t = ints(&m);
        assert!(t.direct.is_active());
        assert!(t.entries.len() - t.covered > t.entries.len() / 2);
        let want: Vec<i64> = (-500..2500).collect();
        assert_eq!(merged_keys(t), want);
        assert_eq!(way(), "direct scan");
        assert_eq!(walk(&mut m), want);
        assert_eq!(m.keys_sorted().len(), 3000);
        // A few removed keys (kept in place) are in the scan too, and a loop
        // skips them.
        for k in [-500, 0, 2499, 1234] {
            m.remove(&int(k));
        }
        m.assert_consistent();
        let walked = walk(&mut m);
        assert_eq!(walked.len(), 2996);
        assert!(walked.windows(2).all(|w| w[0] < w[1]));
        // A short tail of a long covered run is merged the usual way.
        let mut m: SparkMap = (0..2000).map(|i| (int(i), Value::Unit)).collect();
        m.insert(int(-3), Value::Unit);
        m.insert(int(-4), Value::Unit);
        let t = ints(&m);
        assert!(t.direct.is_active());
        let _ = merged_keys(t);
        assert_ne!(way(), "direct scan");
        assert_eq!(walk(&mut m)[..3], [-4, -3, 0]);
    }
}
