//! Entities that outlive scene changes.
//!
//! Games keep some objects across levels — the player with its inventory, a
//! music manager, a score keeper. Unity calls this `DontDestroyOnLoad`,
//! Godot uses autoloads. In Ember an entity carrying [`Persistent`] (and its
//! whole subtree) is carried over by `scene.load` / `Simulation::load_scene`
//! instead of being destroyed: its id, components, running script instance
//! and playing sounds stay as they are, and `on_destroy` / `on_start` do not
//! run for it. Entities of the incoming scene whose ids collide with a
//! persistent entity are given fresh ids (with their internal references
//! remapped), so references *to* persistent entities stay valid.

use serde::{Deserialize, Serialize};

/// Marks an entity (and its descendants) as surviving scene changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Persistent {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_as_an_empty_struct() {
        assert_eq!(ron::to_string(&Persistent {}).unwrap(), "()");
        assert_eq!(ron::from_str::<Persistent>("()").unwrap(), Persistent {});
        assert_eq!(
            serde_json::to_value(Persistent {}).unwrap(),
            serde_json::json!({})
        );
        assert_eq!(
            serde_json::from_value::<Persistent>(serde_json::json!({})).unwrap(),
            Persistent {}
        );
    }
}
