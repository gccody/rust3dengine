//! Map storage: a hash index over entries kept in ascending key order.
//!
//! Spark promises that `for k, v in m`, `m.keys()`, `m.values()` and
//! printing visit entries in ascending key order, which keeps scripts
//! deterministic. A `BTreeMap` gives that order directly, but every lookup
//! walks a tree of nodes (a cache miss per level on large maps), and a loop
//! step had to search the tree again for the key after the previous one.
//!
//! [`SparkMap`] is laid out like a compact dictionary: the entries live in
//! one dense array, and a hash table of 32-bit positions finds a key's
//! entry, so `get`, `set`, `has` and `remove` are one probe. The array is
//! what keeps the order:
//!
//! * Its front part is sorted by key. A key larger than every other one
//!   (ids counting up, say) extends it; other new keys go to an unsorted
//!   tail. A loop that finds more than a few tail entries (about the square
//!   root of the map's size) sorts them into place first, which is one
//!   merge (the front is already sorted) plus rebuilding the positions.
//! * Removing a key leaves its entry in place without a value, so nothing
//!   moves; adding the key again reuses it. Once removed entries outnumber
//!   live ones they are dropped (order kept) and the positions rebuilt.
//! * A loop step continues after the key the previous step returned, so it
//!   sees exactly what a sorted tree would show at that moment, whatever
//!   the body inserted or removed. Steps find their place through a
//!   position hint checked against that key (a binary search when entries
//!   moved) and walk the array sequentially, considering the few tail
//!   entries as well.
//!
//! Replacing a value never moves anything. Hashing uses a fixed function
//! (no per-process random seed), and no order ever comes from the hash
//! table, so it cannot leak into results either way.

use crate::value::{MapKey, Value};
use hashbrown::HashTable;
use std::fmt;
use std::hash::{Hash, Hasher};

/// A fast, fixed (unseeded) hasher for [`MapKey`]s: a multiply-rotate fold
/// per word with a strong final mix, so keys that differ only in a few bits
/// (consecutive ints, multiples of a power of two) still spread over the
/// whole table.
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct KeyHasher(u64);

const K: u64 = 0xf135_7aea_2e62_a9c5;

impl KeyHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0 ^ word).wrapping_mul(K).rotate_left(26);
    }
}

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        // splitmix64's finalizer.
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.add(u64::from_le_bytes(*w));
        }
        let mut last = [0u8; 8];
        last[..rest.len()].copy_from_slice(rest);
        // The length keeps "a" and "a\0" apart.
        self.add(u64::from_le_bytes(last) ^ ((rest.len() as u64) << 59));
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

impl Hash for MapKey {
    // Keys of one map always have the same kind (the compiler enforces
    // it), so the kind is not hashed; equal keys still hash equally.
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            MapKey::Bool(b) => state.write_u8(u8::from(*b)),
            #[allow(clippy::cast_sign_loss)]
            MapKey::Int(i) => state.write_u64(*i as u64),
            MapKey::Str(s) => state.write(s.as_bytes()),
            MapKey::Entity(e) => state.write_u64(*e),
        }
    }
}

/// The hash of a key in the position table.
#[inline]
fn hash_key(key: &MapKey) -> u64 {
    let mut h = KeyHasher::default();
    key.hash(&mut h);
    h.finish()
}

/// One entry; `value` is `None` once the key was removed.
#[derive(Clone)]
struct Entry {
    key: MapKey,
    value: Option<Value>,
}

/// The storage behind a Spark map value ([`crate::MapRef`]): a hash index
/// over entries that iterate in ascending key order (see the module docs).
#[derive(Clone, Default)]
pub struct SparkMap {
    /// Every key at most once, live or removed. `entries[..sorted]` is in
    /// strictly ascending key order.
    entries: Vec<Entry>,
    /// The position in `entries` of every entry, by key hash.
    index: HashTable<u32>,
    /// The length of the sorted front of `entries`.
    sorted: usize,
    /// The number of entries with a value.
    live: usize,
    /// Where the last loop step found its entry.
    hint: usize,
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
        self.live
    }

    /// Whether the map has no entries.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// The position of `key`'s entry (live or removed).
    #[inline]
    fn find(&self, key: &MapKey) -> Option<usize> {
        let entries = &self.entries;
        self.index
            .find(hash_key(key), |&i| {
                entries.get(i as usize).is_some_and(|e| e.key == *key)
            })
            .map(|&i| i as usize)
    }

    /// The value stored under `key`.
    #[must_use]
    #[inline]
    pub fn get(&self, key: &MapKey) -> Option<&Value> {
        self.entries.get(self.find(key)?)?.value.as_ref()
    }

    /// The value stored under `key`, for in-place updates. (Changing a value
    /// never changes the iteration order.)
    #[must_use]
    #[inline]
    pub fn get_mut(&mut self, key: &MapKey) -> Option<&mut Value> {
        let i = self.find(key)?;
        self.entries.get_mut(i)?.value.as_mut()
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
        let hash = hash_key(&key);
        let entries = &mut self.entries;
        let found = self.index.find(hash, |&i| {
            entries.get(i as usize).is_some_and(|e| e.key == key)
        });
        if let Some(entry) = found.and_then(|&i| entries.get_mut(i as usize)) {
            let old = entry.value.replace(value);
            if old.is_none() {
                self.live += 1;
            }
            return old;
        }
        let pos = entries.len();
        if self.sorted == pos && entries.last().is_none_or(|e| e.key < key) {
            self.sorted += 1;
        }
        entries.push(Entry {
            key,
            value: Some(value),
        });
        self.live += 1;
        let entries = &self.entries;
        // A map holds at most `MAX_MAP_LEN` (2^24) keys plus as many
        // removed ones, far below 2^32 positions.
        #[allow(clippy::cast_possible_truncation)]
        self.index.insert_unique(hash, pos as u32, |&i| {
            entries.get(i as usize).map_or(0, |e| hash_key(&e.key))
        });
        None
    }

    /// Removes the entry under `key`, returning its value.
    #[inline]
    pub fn remove(&mut self, key: &MapKey) -> Option<Value> {
        let i = self.find(key)?;
        let old = self.entries.get_mut(i)?.value.take()?;
        self.live -= 1;
        let removed = self.entries.len() - self.live;
        if removed > 32 && removed > self.live {
            self.compact();
        }
        Some(old)
    }

    /// Removes every entry.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.index.clear();
        self.sorted = 0;
        self.live = 0;
        self.hint = 0;
    }

    /// Entries in ascending key order.
    #[must_use]
    pub fn iter(&self) -> std::vec::IntoIter<(&MapKey, &Value)> {
        let mut entries: Vec<(&MapKey, &Value)> = self.iter_unordered().collect();
        if self.sorted < self.entries.len() {
            entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
        }
        entries.into_iter()
    }

    /// Keys in ascending order.
    pub fn keys(&self) -> impl Iterator<Item = &MapKey> {
        self.iter().map(|(k, _)| k)
    }

    /// Values in ascending key order.
    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.iter().map(|(_, v)| v)
    }

    /// Entries in storage order, for work whose result does not depend on
    /// the order (sums, "all"/"any" checks, copies).
    pub(crate) fn iter_unordered(&self) -> impl Iterator<Item = (&MapKey, &Value)> {
        self.entries
            .iter()
            .filter_map(|e| Some((&e.key, e.value.as_ref()?)))
    }

    /// Entries in ascending key order, sorting the array first if needed
    /// (so later loops and calls find it sorted).
    pub(crate) fn sorted_entries(&mut self) -> impl Iterator<Item = (&MapKey, &Value)> {
        self.sort();
        self.iter_unordered()
    }

    /// Sorts the whole array, dropping removed entries.
    fn sort(&mut self) {
        if self.sorted == self.entries.len() {
            return;
        }
        self.entries.retain(|e| e.value.is_some());
        // A stable sort merges the sorted front with the sorted tail runs
        // in linear time.
        self.entries.sort_by(|a, b| a.key.cmp(&b.key));
        self.sorted = self.entries.len();
        self.reindex();
    }

    /// Drops removed entries, keeping the order of the rest.
    fn compact(&mut self) {
        let front = self.sorted;
        let mut seen = 0;
        let mut kept_front = 0;
        self.entries.retain(|e| {
            let keep = e.value.is_some();
            if keep && seen < front {
                kept_front += 1;
            }
            seen += 1;
            keep
        });
        self.sorted = kept_front;
        if self.entries.capacity() > 2 * self.entries.len() + 16 {
            self.entries
                .shrink_to(self.entries.len() + self.entries.len() / 2);
        }
        self.reindex();
    }

    /// Rebuilds the position table after entries moved.
    fn reindex(&mut self) {
        self.index.clear();
        let entries = &self.entries;
        self.index.shrink_to(entries.len(), |&i| {
            entries.get(i as usize).map_or(0, |e| hash_key(&e.key))
        });
        for (i, e) in entries.iter().enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            self.index.insert_unique(hash_key(&e.key), i as u32, |&i| {
                entries.get(i as usize).map_or(0, |e| hash_key(&e.key))
            });
        }
        self.hint = 0;
    }

    /// The first entry (in ascending key order) whose key is greater than
    /// `after`, or the first entry when `after` is `None`: one step of a
    /// loop over the map, which may have changed since the previous step.
    pub fn next_after(&mut self, after: Option<&MapKey>) -> Option<(&MapKey, &Value)> {
        let tail = self.entries.len() - self.sorted;
        if tail > 8 && tail * tail > self.entries.len() {
            self.sort();
        }
        let entries = &self.entries;
        let front = &entries[..self.sorted];
        let mut i = match after {
            None => 0,
            Some(k) => match entries.get(self.hint) {
                Some(e) if self.hint < self.sorted && e.key == *k => self.hint + 1,
                _ => front.partition_point(|e| e.key <= *k),
            },
        };
        while front.get(i).is_some_and(|e| e.value.is_none()) {
            i += 1;
        }
        let mut best = front.get(i).map(|_| i);
        // The unsorted tail is short (see above): look at all of it.
        for (t, e) in entries.iter().enumerate().skip(self.sorted) {
            if e.value.is_some()
                && after.is_none_or(|k| e.key > *k)
                && best.is_none_or(|b| e.key < entries[b].key)
            {
                best = Some(t);
            }
        }
        let b = best?;
        self.hint = b;
        let e = &self.entries[b];
        Some((&e.key, e.value.as_ref()?))
    }
}

impl PartialEq for SparkMap {
    fn eq(&self, other: &SparkMap) -> bool {
        self.live == other.live && self.iter_unordered().all(|(k, v)| other.get(k) == Some(v))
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
    use std::rc::Rc;

    fn int(i: i64) -> MapKey {
        MapKey::Int(i)
    }

    fn walk(m: &mut SparkMap) -> Vec<i64> {
        let mut out = Vec::new();
        let mut cursor: Option<MapKey> = None;
        while let Some((k, _)) = m.next_after(cursor.as_ref()) {
            let MapKey::Int(i) = k else { unreachable!() };
            out.push(*i);
            cursor = Some(k.clone());
        }
        out
    }

    #[test]
    fn iterates_in_ascending_key_order() {
        let mut m: SparkMap = [5, -3, 9, 0, 2]
            .into_iter()
            .map(|i| (int(i), Value::Int(i * 10)))
            .collect();
        assert_eq!(walk(&mut m), [-3, 0, 2, 5, 9]);
        let keys: Vec<_> = m.keys().cloned().collect();
        assert_eq!(keys, [int(-3), int(0), int(2), int(5), int(9)]);
        let values: Vec<_> = m.values().cloned().collect();
        assert_eq!(values[0], Value::Int(-30));
        assert_eq!(m.sorted_entries().count(), 5);
    }

    #[test]
    fn loop_steps_see_changes_like_a_sorted_tree() {
        let mut m: SparkMap = (0..10).map(|i| (int(i * 10), Value::Unit)).collect();
        let mut seen = Vec::new();
        let mut cursor: Option<MapKey> = None;
        while let Some((k, _)) = m.next_after(cursor.as_ref()) {
            let k = k.clone();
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
        // Keys counting up keep the whole array sorted.
        let mut m: SparkMap = (0..100).map(|i| (int(i), Value::Int(0))).collect();
        assert_eq!((m.sorted, m.entries.len()), (100, 100));
        assert_eq!(m.insert(int(7), Value::Int(1)), Some(Value::Int(0)));
        *m.get_mut(&int(8)).unwrap() = Value::Int(2);
        assert_eq!(m.get(&int(8)), Some(&Value::Int(2)));
        // Removing leaves the entry; adding the key again reuses it.
        assert_eq!(m.remove(&int(3)), Some(Value::Int(0)));
        assert_eq!(m.remove(&int(3)), None);
        assert_eq!((m.len(), m.entries.len()), (99, 100));
        assert!(!m.contains_key(&int(3)) && m.get_mut(&int(3)).is_none());
        assert_eq!(walk(&mut m).len(), 99);
        m.insert(int(3), Value::Int(5));
        assert_eq!((m.len(), m.entries.len(), m.sorted), (100, 100, 100));
        // Out-of-order keys go to the tail; a few are looked at in place,
        // more are sorted in by the next loop.
        m.insert(int(-1), Value::Unit);
        m.insert(int(50), Value::Unit);
        assert_eq!(m.sorted, 100);
        assert_eq!(walk(&mut m)[..2], [-1, 0]);
        assert_eq!(
            (m.sorted, m.entries.len()),
            (100, 101),
            "a tail entry are not worth a sort"
        );
        for i in 0..20 {
            m.insert(int(-100 - i), Value::Unit);
        }
        let keys = walk(&mut m);
        assert_eq!(m.sorted, m.entries.len(), "a long tail is sorted in");
        assert_eq!((keys.len(), keys[0], keys[120]), (121, -119, 99));
        assert!(keys.windows(2).all(|w| w[0] < w[1]), "{keys:?}");
        // Mostly removed: compacted, order kept.
        for i in 0..90 {
            m.remove(&int(i));
        }
        assert!(m.entries.len() <= 60, "{} entries kept", m.entries.len());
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
            let k = k.clone();
            pairs += walk(&mut m).len();
            outer = Some(k);
        }
        assert_eq!(pairs, 25);
    }

    #[test]
    fn mixed_and_string_keys_order_and_hash_consistently() {
        let mut m = SparkMap::new();
        for s in ["pear", "apple", "fig", "", "apple\0"] {
            m.insert(MapKey::Str(Rc::from(s)), Value::Unit);
        }
        let keys: Vec<String> = m
            .keys()
            .map(|k| match k {
                MapKey::Str(s) => s.to_string(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(keys, ["", "apple", "apple\0", "fig", "pear"]);
        assert!(m.contains_key(&MapKey::Str(Rc::from("apple"))));
        assert!(!m.contains_key(&MapKey::Str(Rc::from("appl"))));
        let mut e = SparkMap::new();
        e.insert(MapKey::Entity(7), Value::Unit);
        e.insert(MapKey::Bool(true), Value::Unit);
        e.insert(MapKey::Int(7), Value::Unit);
        assert_eq!(e.len(), 3, "an int and an entity with one number differ");
        let first = e.iter().next().map(|(k, _)| k.clone());
        assert_eq!(first, Some(MapKey::Bool(true)));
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
    }

    /// Random inserts, removals and loops whose bodies change the map,
    /// against a `BTreeMap` (the order Spark promises) as the reference.
    #[test]
    fn matches_a_sorted_tree_under_random_changes() {
        use std::collections::BTreeMap;
        let mut rng = crate::rng::Rng::new(7);
        for round in 0..40 {
            let span = [8, 64, 1000][round % 3];
            let mut m = SparkMap::new();
            let mut r: BTreeMap<i64, i64> = BTreeMap::new();
            for step in 0..600 {
                let k = rng.range_int(0, span);
                match rng.range_int(0, 10) {
                    0..=4 => assert_eq!(
                        m.insert(int(k), Value::Int(step)),
                        r.insert(k, step).map(Value::Int)
                    ),
                    5..=7 => assert_eq!(m.remove(&int(k)), r.remove(&k).map(Value::Int)),
                    8 => assert_eq!(m.get(&int(k)), r.get(&k).map(|v| Value::Int(*v)).as_ref()),
                    _ => {
                        // A loop that inserts and removes as it goes.
                        let mut cursor: Option<i64> = None;
                        loop {
                            let want = match cursor {
                                None => r.iter().next(),
                                Some(c) => r.range(c + 1..).next(),
                            }
                            .map(|(k, v)| (*k, *v));
                            let got = m
                                .next_after(cursor.map(int).as_ref())
                                .map(|(k, v)| (k.clone(), v.clone()));
                            assert_eq!(got, want.map(|(k, v)| (int(k), Value::Int(v))));
                            let Some((k, _)) = want else { break };
                            cursor = Some(k);
                            for _ in 0..rng.range_int(0, 3) {
                                let x = rng.range_int(0, span);
                                if rng.range_int(0, 2) == 0 {
                                    m.insert(int(x), Value::Int(-x));
                                    r.insert(x, -x);
                                } else {
                                    m.remove(&int(x));
                                    r.remove(&x);
                                }
                            }
                        }
                    }
                }
                assert_eq!(m.len(), r.len());
            }
            let all: Vec<_> = m.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            let want: Vec<_> = r.iter().map(|(k, v)| (int(*k), Value::Int(*v))).collect();
            assert_eq!(all, want);
            assert_eq!(m.sorted_entries().count(), r.len());
        }
    }

    #[test]
    fn hasher_spreads_strided_keys() {
        let mut low_bits = std::collections::BTreeSet::new();
        for i in 0..1024i64 {
            low_bits.insert(hash_key(&int(i << 20)) & 1023);
        }
        assert!(low_bits.len() > 550, "{} buckets used", low_bits.len());
    }
}
