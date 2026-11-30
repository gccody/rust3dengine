//! Stable entity identifiers.

use std::fmt;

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

#[cfg(test)]
mod tests {
    use super::*;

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
