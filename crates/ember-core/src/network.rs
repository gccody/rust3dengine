//! [`NetworkSync`]: marks an entity as shared in online multiplayer.
//!
//! The host owns the truth about networked entities and sends their state
//! to every client several times a second; clients show it smoothly. An
//! entity can be handed to a player ([`NetworkSync`] does not store who:
//! ownership is runtime state, set with `e.network_owner`), whose game then
//! sends its state instead, so a player's own character answers their
//! input without waiting for the host. The component says *what* is
//! shared; the runtime's `net` module does the sharing (see
//! `docs/multiplayer.md`).

use serde::{Deserialize, Serialize};

/// Fewest state updates per second an entity may send.
pub const MIN_SEND_RATE: f32 = 1.0;
/// Most state updates per second an entity may send.
pub const MAX_SEND_RATE: f32 = 60.0;
/// Most script variables one entity replicates.
pub const MAX_SYNCED_FIELDS: usize = 32;

/// Replicates the entity in online games: its transform, its body's
/// velocity and chosen script variables go from the entity's owner (the
/// host unless handed to a player) to everyone else.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkSync {
    /// Share position, rotation and scale.
    pub transform: bool,
    /// Share the rigid body's velocity (remote copies use it to keep moving
    /// smoothly when an update is late).
    pub velocity: bool,
    /// Names of the entity's script variables to share (`var`s, exported
    /// or not); the owner's values overwrite everyone else's.
    pub fields: Vec<String>,
    /// Remote copies glide between updates instead of jumping.
    pub interpolate: bool,
    /// Updates per second ([`MIN_SEND_RATE`]..=[`MAX_SEND_RATE`]).
    pub send_rate: f32,
    /// A networked spawn disappears when the player owning it leaves.
    pub despawn_with_owner: bool,
}

impl Default for NetworkSync {
    fn default() -> Self {
        Self {
            transform: true,
            velocity: false,
            fields: Vec::new(),
            interpolate: true,
            send_rate: 20.0,
            despawn_with_owner: true,
        }
    }
}

impl NetworkSync {
    /// [`NetworkSync::send_rate`] clamped to its range (non-finite rates
    /// count as the default).
    pub fn rate(&self) -> f32 {
        if self.send_rate.is_finite() {
            self.send_rate.clamp(MIN_SEND_RATE, MAX_SEND_RATE)
        } else {
            NetworkSync::default().send_rate
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_share_the_transform_smoothly() {
        let n = NetworkSync::default();
        assert!(n.transform && n.interpolate && !n.velocity && n.fields.is_empty());
        let parsed: NetworkSync = ron::from_str("(fields: [\"health\"])").unwrap();
        assert_eq!(parsed.fields, ["health"]);
        assert!(parsed.transform, "missing fields keep their defaults");
    }

    #[test]
    fn the_rate_is_clamped() {
        let rate = |r| {
            NetworkSync {
                send_rate: r,
                ..NetworkSync::default()
            }
            .rate()
        };
        assert_eq!(rate(1000.0), MAX_SEND_RATE);
        assert_eq!(rate(0.0), MIN_SEND_RATE);
        assert_eq!(rate(f32::NAN), 20.0);
        assert_eq!(rate(30.0), 30.0);
    }
}
