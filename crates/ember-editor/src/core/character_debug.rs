//! What the player's character controller sees while the game runs: its
//! collision shape, whether it stands on walkable ground, the surface
//! under it and the walls it touches. The scene view draws this (View ›
//! Character collision) and `play.characters` returns it.
//!
//! Testers whose player stuck against a stair's side could not tell
//! whether the capsule was hung on the step's edge, standing on it or
//! pressed into the wall next to it. Drawing the capsule coloured by its
//! ground state with the contact point and normals answers that at a
//! glance.

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{CharacterController, Collider, EntityId};
use serde::Serialize;

use super::EditorCore;

/// One character of the running game.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CharacterProbe {
    /// The entity.
    pub id: EntityId,
    /// Its name.
    pub name: String,
    /// Its world position.
    pub position: Vec3,
    /// Its collision shape (in its own space).
    pub collider: Collider,
    /// Moved as a character since play started (the rest is unknown
    /// before).
    pub moved: bool,
    /// On walkable ground after its last move.
    pub grounded: bool,
    /// On ground steeper than its slide angle.
    pub sliding: bool,
    /// Touched a wall in its last move.
    pub on_wall: bool,
    /// Touched a ceiling in its last move.
    pub on_ceiling: bool,
    /// The point of the surface under it, if any is within reach.
    pub ground_point: Option<Vec3>,
    /// That surface's normal.
    pub ground_normal: Option<Vec3>,
    /// The normal of the last wall it touched.
    pub wall_normal: Option<Vec3>,
}

impl EditorCore {
    /// Every active character (an entity with a character controller and a
    /// collider) of the running game, in id order; empty when not playing.
    pub fn character_probes(&self) -> Vec<CharacterProbe> {
        let Some(play) = &self.play else {
            return Vec::new();
        };
        let world = &play.sim.state.world;
        let physics = &play.sim.state.physics;
        let mut ids: Vec<EntityId> = world
            .entities()
            .into_iter()
            .filter(|&e| world.has::<CharacterController>(e) && world.is_active(e))
            .collect();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|id| {
                let collider = world.get::<Collider>(id).map(|c| *c)?;
                let d = physics.character_debug(id);
                Some(CharacterProbe {
                    id,
                    name: world.name(id),
                    position: world.global_transform(id).translation(),
                    collider,
                    moved: d.is_some(),
                    grounded: d.is_some_and(|d| d.grounded),
                    sliding: d.is_some_and(|d| d.sliding),
                    on_wall: d.is_some_and(|d| d.on_wall),
                    on_ceiling: d.is_some_and(|d| d.on_ceiling),
                    ground_point: d.and_then(|d| d.ground).map(|g| g.0),
                    ground_normal: d.and_then(|d| d.ground).map(|g| g.1),
                    wall_normal: d.and_then(|d| d.wall_normal),
                })
            })
            .collect()
    }
}
