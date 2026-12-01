//! Typed errors of the physics API.
//!
//! Most physics work is driven by authored data and reports problems as
//! logged diagnostics (a broken mesh collider must not stop the game); the
//! errors here are for direct calls whose caller can react, such as a script
//! moving a character with a NaN velocity.

use ember_core::EntityId;

/// An invalid request to the physics API.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PhysicsError {
    /// The entity does not exist.
    #[error("entity {0} does not exist")]
    NoSuchEntity(EntityId),
    /// The entity lacks a component the operation needs.
    #[error("entity {0} has no {1} component")]
    MissingComponent(EntityId, &'static str),
    /// A numeric argument is NaN or infinite.
    #[error("{0} must be finite")]
    NonFinite(&'static str),
    /// An argument is out of range or otherwise unusable.
    #[error("{0}")]
    InvalidArgument(String),
}
