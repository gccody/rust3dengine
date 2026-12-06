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
//! * The sorted order is a separate array of entry positions, `order`,
//!   which covers the first `covered` entries. While keys only ever arrive
//!   in ascending order (ids counting up, say) the array stays empty and
//!   the order is the identity. Other new keys go to an unsorted tail
//!   (entries `covered..`). A loop that finds more than a few tail entries
//!   (about the square root of the map's size) merges them into `order`
//!   first: the entries themselves never move, so the hash table needs no
//!   rebuilding.
//! * Removing a key leaves its entry in place without a value, so nothing
//!   moves; adding the key again reuses it. Once removed entries outnumber
//!   live ones they are dropped (order kept) and the table rebuilt.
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
/// least-significant-digit radix sort, 8 bits at a time, skipping digits on
/// which every element agrees.
fn radix_sort(v: &mut Vec<u64>, low: u32, bits: u32) {
    let mut tmp = vec![0u64; v.len()];
    let mut shift = low;
    while shift < low + bits {
        let mut count = [0usize; 256];
        for &x in v.iter() {
            count[((x >> shift) & 255) as usize] += 1;
        }
        if count.contains(&v.len()) {
            shift += 8;
            continue;
        }
        let mut sum = 0;
        for c in &mut count {
            let n = *c;
            *c = sum;
            sum += n;
        }
        for &x in v.iter() {
            let d = ((x >> shift) & 255) as usize;
            tmp[count[d]] = x;
            count[d] += 1;
        }
        std::mem::swap(v, &mut tmp);
        shift += 8;
    }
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

/// A probe sequence longer than this, on insertion, means the hash function
/// is being fed keys that collide.
const LONG_PROBE: usize = 96;

impl Index {
    /// A table with room for `n` entries.
    fn with_capacity(n: usize) -> Index {
        let size = (n.saturating_mul(2) + 1).max(8).next_power_of_two();
        Index {
            slots: vec![0; size],
            shift: 64 - size.trailing_zeros(),
            len: 0,
        }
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

    /// The position of `k`'s entry (live or removed).
    #[inline]
    fn find(&self, hash: u64, k: KeyRef<'_>) -> Option<usize> {
        let entries = &self.entries;
        self.index
            .find(hash, |i| entries.get(i).is_some_and(|e| e.key.eq_ref(k)))
    }

    #[inline]
    fn get(&self, k: KeyRef<'_>) -> Option<&Value> {
        self.entries
            .get(self.find(self.hash(k), k)?)?
            .value
            .as_ref()
    }

    #[inline]
    fn get_mut(&mut self, k: KeyRef<'_>) -> Option<&mut Value> {
        let i = self.find(self.hash(k), k)?;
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

    /// Appends an entry for a key that has none.
    fn push_new(&mut self, hash: u64, key: K, value: Value) {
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
        if self.index.is_full() {
            // Rebuilding reads the keys in storage order and writes the
            // slots independently of one another, which is much cheaper
            // than moving slots one by one.
            let capacity = self.entries.len() + 1;
            self.rebuild_index(capacity);
        }
        self.entries.push(Entry {
            key,
            value: Some(value),
        });
        self.live += 1;
        self.added += 1;
        let skipped = self.index.insert(hash, pos);
        if skipped > LONG_PROBE && self.added > self.entries.len() / 4 + 64 {
            // Keys that collide under this salt will not under another one
            // (the attacker would have to find keys that collide under all
            // of them). Rate limited, so rebuilding costs O(1) per insert.
            self.salt = self.salt.wrapping_add(0x9e37_79b9_7f4a_7c15);
            self.added = 0;
            let capacity = self.entries.len();
            self.rebuild_index(capacity);
        }
    }

    /// Stores `value` under `key`, returning the value it replaced.
    fn insert(&mut self, key: K, value: Value) -> Option<Value> {
        let hash = self.hash(key.key_ref());
        if let Some(i) = self.find(hash, key.key_ref()) {
            let entry = self.entries.get_mut(i)?;
            let old = entry.value.replace(value);
            if old.is_none() {
                self.live += 1;
            }
            return old;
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
        let hash = self.hash(k);
        match self.find(hash, k) {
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
                self.push_new(hash, owned, value);
            }
        }
        Ok(())
    }

    /// Removes the entry under `k`, returning its value.
    fn remove(&mut self, k: KeyRef<'_>) -> Option<Value> {
        let i = self.find(self.hash(k), k)?;
        let old = self.entries.get_mut(i)?.value.take()?;
        self.live -= 1;
        let removed = self.entries.len() - self.live;
        if removed > 32 && removed > self.live {
            self.compact();
        }
        Some(old)
    }

    /// Drops removed entries, keeping the order of the rest.
    fn compact(&mut self) {
        let n = self.entries.len();
        let materialized = !self.order.is_empty();
        let mut new_pos: Vec<u32> = if materialized {
            vec![u32::MAX; n]
        } else {
            Vec::new()
        };
        let mut write = 0usize;
        let mut kept_front = 0usize;
        for read in 0..n {
            if self.entries[read].value.is_none() {
                continue;
            }
            if read < self.covered {
                kept_front += 1;
            }
            if materialized {
                #[allow(clippy::cast_possible_truncation)]
                {
                    new_pos[read] = write as u32;
                }
            }
            self.entries.swap(write, read);
            write += 1;
        }
        self.entries.truncate(write);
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
        if self.entries.capacity() > 2 * self.entries.len() + 16 {
            self.entries
                .shrink_to(self.entries.len() + self.entries.len() / 2);
        }
        let capacity = self.entries.len() + self.entries.len() / 4 + 4;
        self.rebuild_index(capacity);
        self.hint = usize::MAX;
    }

    /// The positions of the tail entries (`covered..`) in ascending key
    /// order.
    fn sorted_tail(&self) -> Vec<u32> {
        let start = self.covered;
        let entries = &self.entries;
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
            if span < 1 << (64 - POS_BITS) {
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
                let mut pairs: Vec<(u64, u32)> = tail
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.key.prefix(), (start + i) as u32))
                    .collect();
                pairs.sort_unstable();
                pairs.into_iter().map(|(_, p)| p).collect()
            }
        } else {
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
        } else {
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
            (Store::Int(t), Value::Int(i)) => {
                #[allow(clippy::cast_sign_loss)]
                let hash = hash_word(*i as u64 ^ t.salt);
                t.get_where(hash, |k| k == i)
            }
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

    /// Random inserts, removals and loops whose bodies change the map,
    /// against a `BTreeMap` (the order Spark promises) as the reference.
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
                                .next_after(cursor.as_ref().map(&to_key).as_ref())
                                .map(|(k, v)| (k, v.clone()));
                            assert_eq!(got, want.clone().map(|(k, v)| (to_key(&k), Value::Int(v))));
                            let Some((k, _)) = want else { break };
                            cursor = Some(k);
                            for _ in 0..rng.range_int(0, 3) {
                                let x = make(rng.range_int(0, span));
                                if rng.range_int(0, 2) == 0 {
                                    m.insert(to_key(&x), Value::Int(-1));
                                    r.insert(x, -1);
                                } else {
                                    m.remove(&to_key(&x));
                                    r.remove(&x);
                                }
                            }
                        }
                    }
                }
                assert_eq!(m.len(), r.len());
            }
            let all: Vec<_> = m.iter().map(|(k, v)| (k, v.clone())).collect();
            let want: Vec<_> = r.iter().map(|(k, v)| (to_key(k), Value::Int(*v))).collect();
            assert_eq!(all, want);
            assert_eq!(m.keys_sorted().len(), r.len());
        }
    }

    #[test]
    fn matches_a_sorted_tree_under_random_changes() {
        against_a_tree(|n| n, |k| int(*k));
        against_a_tree(|n| n - 40, |k| int(*k));
        against_a_tree(|n| format!("k{n}"), |k| text(k));
        against_a_tree(|n| u64::try_from(n).unwrap(), |k| MapKey::Entity(*k));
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
        for bits in [1, 8, 9, 20, 38] {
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
}
