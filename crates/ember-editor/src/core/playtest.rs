//! Play From Here: start the game with the player standing at a chosen
//! spot, so a jump placed seconds ago can be tried at once.
//!
//! The player is the first active entity tagged `player` (what the Player
//! Character preset and the templates tag), else the first active entity
//! with a character controller. It is moved *before* the scripts'
//! `on_start` runs, so a game that remembers where the player started
//! (respawning, checkpoints) treats the chosen spot as the start; the
//! physics world sees the move as a teleport. The edited scene is never
//! touched.

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{CharacterController, EntityId, Transform, World};

use super::{EditorCore, EditorResult, invalid};

/// Gap left between the ground and the player's lowest point, so it never
/// starts inside the floor.
const CLEARANCE: f32 = 0.05;

/// The entity Play From Here moves: the first active entity tagged
/// `player`, else the first active one with a character controller (in
/// ascending id order).
pub fn find_player(world: &World) -> Option<EntityId> {
    let active = |id: &EntityId| world.is_active(*id);
    world
        .find_by_tag("player")
        .into_iter()
        .find(active)
        .or_else(|| {
            world
                .entities()
                .into_iter()
                .filter(active)
                .find(|id| world.has::<CharacterController>(*id))
        })
}

/// Puts `id`'s origin at `pivot` (world space), converting into its
/// parent's space and keeping rotation and scale.
fn set_world_position(world: &mut World, id: EntityId, pivot: Vec3) {
    let parent = world
        .parent(id)
        .map(|p| world.compute_global_transform(p).0);
    if let Some(mut t) = world.get::<Transform>(id).map(|t| *t) {
        t.translation = match parent {
            Some(p) => p.inverse().transform_point3(pivot),
            None => pivot,
        };
        let _ = world.insert(id, t);
    }
    world.update_global_transforms();
}

impl EditorCore {
    /// How far below its origin the player's geometry reaches (1 m when it
    /// has none, the height of the default capsule's half).
    fn feet_below_origin(&mut self, player: EntityId) -> f32 {
        let origin = self.world.compute_global_transform(player).translation();
        let lowest = self
            .subtree_vertices(&[player])
            .into_iter()
            .map(|p| p.y)
            .fold(f32::INFINITY, f32::min);
        if lowest.is_finite() {
            (origin.y - lowest).max(0.0)
        } else {
            1.0
        }
    }

    /// Starts play mode (restarting it when it runs) with the player
    /// ([`find_player`]) standing on the ground point `spot`. Returns the
    /// player, or `None` when the scene has none (the game still starts).
    pub fn start_play_from(&mut self, spot: Vec3) -> EditorResult<Option<EntityId>> {
        if !spot.is_finite() {
            return Err(invalid("the start point must be finite"));
        }
        if self.play.is_some() {
            self.stop_play();
        }
        let player = find_player(&self.world);
        let pivot = player.map(|p| spot + Vec3::Y * (self.feet_below_origin(p) + CLEARANCE));
        self.start_play_with(|world| {
            if let (Some(p), Some(pivot)) = (player, pivot)
                && world.contains(p)
            {
                set_world_position(world, p, pivot);
            }
        })?;
        Ok(player)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{Material, MeshRenderer, Primitive, Tags};

    #[test]
    fn the_player_is_found_by_tag_then_by_controller() {
        let mut w = World::new();
        assert_eq!(find_player(&w), None);
        let walker = w.spawn_named("Walker");
        w.insert(walker, CharacterController::default()).unwrap();
        assert_eq!(find_player(&w), Some(walker));
        let hero = w.spawn_named("Hero");
        w.insert(hero, Tags(vec!["player".into()])).unwrap();
        assert_eq!(find_player(&w), Some(hero), "the tag wins");
        w.set_active(hero, false).unwrap();
        assert_eq!(
            find_player(&w),
            Some(walker),
            "inactive players are skipped"
        );
    }

    #[test]
    fn play_from_here_stands_the_player_on_the_spot_and_keeps_the_scene() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let p = core
            .create_entity(
                "Hero",
                None,
                Some(Transform::from_translation(Vec3::new(50.0, 1.0, 50.0))),
            )
            .unwrap();
        core.edit("look", |w, _| {
            w.insert(p, Tags(vec!["player".into()]))
                .and_then(|_| {
                    w.insert(
                        p,
                        MeshRenderer::primitive(Primitive::Capsule, Material::default()),
                    )
                })
                .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        let spot = Vec3::new(2.0, 3.0, -4.0);
        assert_eq!(core.start_play_from(spot).unwrap(), Some(p));
        let pos = core.active_world().global_transform(p).translation();
        // The capsule's feet (1 m below its origin) rest on the spot.
        assert!(
            pos.abs_diff_eq(spot + Vec3::Y * (1.0 + CLEARANCE), 1e-3),
            "{pos}"
        );
        assert_eq!(
            core.world.global_transform(p).translation(),
            Vec3::new(50.0, 1.0, 50.0),
            "the scene itself is untouched"
        );
        // Again while playing: restarts there.
        assert!(core.start_play_from(Vec3::ZERO).unwrap().is_some());
        assert!(core.is_playing());
        assert!(core.start_play_from(Vec3::NAN).is_err());
    }
}
