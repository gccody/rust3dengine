//! Stable entity identifiers, and fast hash maps keyed by them.
//!
//! Engine systems look entities up by id many thousand times per frame
//! (hierarchy walks, activation, the renderer's per-entity caches). The
//! standard SipHash hasher costs more than the rest of such a lookup, so maps
//! keyed by [`EntityId`] use [`IdMap`] / [`IdSet`]: a multiply-xorshift hasher
//! seeded randomly per process. The seed keeps the standard maps' properties
//! that matter here: iteration order is unspecified (nothing may depend on
//! it), and scene files cannot pick ids that all collide.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// A stable, serializable entity identifier.
///
/// Unlike the ECS-internal handle, an `EntityId` is never reused within a
/// [`World`](crate::World), survives save/load round trips, and is the value
/// scripts see as their `entity` type. `EntityId::INVALID` (zero) never
/// refers to a live entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EntityId(pub u64);

impl EntityId {
    /// The null entity. Never assigned to a spawned entity.
    pub const INVALID: EntityId = EntityId(0);

    /// Largest id accepted from scene files and `spawn_with_id` (2^52).
    /// Ids stay exactly representable in JSON numbers, and the remaining
    /// headroom guarantees id allocation can never overflow.
    pub const MAX: EntityId = EntityId(1 << 52);

    /// Returns `true` unless this is [`EntityId::INVALID`].
    pub fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl Default for EntityId {
    fn default() -> Self {
        Self::INVALID
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// Hasher of [`IdMap`] and [`IdSet`]: one multiply per word plus a final
/// avalanche, starting from a random per-process seed. Not for data that
/// needs a stable or cryptographic hash.
#[derive(Clone, Copy, Debug)]
pub struct IdHasher(u64);

impl IdHasher {
    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for IdHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let mut h = self.0;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^ (h >> 33)
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.mix(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut w = [0u8; 8];
            w[..rest.len()].copy_from_slice(rest);
            self.mix(u64::from_le_bytes(w) ^ ((rest.len() as u64) << 56));
        }
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }
}

/// Builds [`IdHasher`]s from the process seed.
#[derive(Clone, Copy, Debug, Default)]
pub struct IdBuildHasher;

impl BuildHasher for IdBuildHasher {
    type Hasher = IdHasher;

    #[inline]
    fn build_hasher(&self) -> IdHasher {
        static SEED: OnceLock<u64> = OnceLock::new();
        IdHasher(*SEED.get_or_init(|| {
            std::collections::hash_map::RandomState::new().hash_one(0x45_6d_62_65_72_u64)
        }))
    }
}

/// A hash map keyed by [`EntityId`] with the fast [`IdHasher`].
pub type IdMap<V> = HashMap<EntityId, V, IdBuildHasher>;
/// A hash set of [`EntityId`]s with the fast [`IdHasher`].
pub type IdSet = HashSet<EntityId, IdBuildHasher>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_maps_spread_strided_ids() {
        // Ids that share their low bits (a crafted scene) still land in
        // different buckets: compare the low bits of their hashes.
        let mut low = HashSet::new();
        for k in 0..1024u64 {
            low.insert(IdBuildHasher.hash_one(EntityId(k << 20)) & 0xffff);
        }
        assert!(low.len() > 1000, "only {} distinct buckets", low.len());
        let mut set = IdSet::default();
        assert!(set.insert(EntityId(3)));
        assert!(!set.insert(EntityId(3)));
        let map: IdMap<u8> = [(EntityId(1), 1), (EntityId(2), 2)].into_iter().collect();
        assert_eq!(map[&EntityId(2)], 2);
        assert_eq!(
            IdBuildHasher.hash_one(EntityId(9)),
            IdBuildHasher.hash_one(EntityId(9))
        );
    }

    #[test]
    fn invalid_is_default_and_zero() {
        assert_eq!(EntityId::default(), EntityId::INVALID);
        assert!(!EntityId::INVALID.is_valid());
        assert!(EntityId(7).is_valid());
        assert_eq!(EntityId(7).to_string(), "#7");
    }

    #[test]
    fn serializes_transparently() {
        assert_eq!(serde_json::to_string(&EntityId(42)).unwrap(), "42");
        let id: EntityId = serde_json::from_str("9").unwrap();
        assert_eq!(id, EntityId(9));
    }
}
