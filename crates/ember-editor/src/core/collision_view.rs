//! Every collision shape of the running game, for "Show collision shapes
//! while playing".
//!
//! A beginner who keeps dying on an obby cannot see why: kill zones are
//! often invisible boxes, a spinning bar's collider can be larger than its
//! mesh, a trigger reaches up above its pad. Drawing every active collider
//! while the game runs (solid ones green, triggers blue, the ones that kill
//! or hurt red) answers "what did I touch?" at a glance; Roblox Studio's
//! "Show collisions" and Unity's physics debugger do the same. The scene
//! view draws these (View menu, the play toolbar's toggle and the command
//! palette) and `play.collision_shapes` returns them.

use ember_runtime::core::glam::Mat4;
use ember_runtime::core::{Collider, EntityId, FieldValue, MeshCollider, Script, World};
use serde::Serialize;

use super::EditorCore;

/// Most shapes listed (a level made of thousands of colliders still draws).
pub const MAX_SHAPES: usize = 4096;

/// What touching a shape does, which picks its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShapeRole {
    /// Blocks: floors, walls, platforms.
    Solid,
    /// A trigger that only notices touches (checkpoints, coins, goals).
    Trigger,
    /// Kills or hurts the player: a Kill zone or Hazard script on it or an
    /// object it belongs to, or a script with `kills` switched on (a
    /// Spinner).
    Deadly,
}

/// One collider of the running game.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CollisionShape {
    /// The entity holding the collider.
    pub id: EntityId,
    /// Its name.
    pub name: String,
    /// What touching it does.
    pub role: ShapeRole,
    /// Its collider (shape in the entity's own space).
    pub collider: Collider,
    /// Whether a mesh collider replaces the collider's primitive shape.
    pub mesh: bool,
    /// The entity's global transform.
    #[serde(skip)]
    pub matrix: Mat4,
}

/// Whether a script on `id` or one of its ancestors kills or hurts.
fn deadly(world: &World, id: EntityId) -> bool {
    let mut at = Some(id);
    while let Some(e) = at {
        if let Some(s) = world.get::<Script>(e) {
            for slot in s.slots() {
                let file = slot.path.rsplit('/').next().unwrap_or_default();
                let named = ["kill_zone", "hazard", "kill"]
                    .iter()
                    .any(|k| file.trim_end_matches(".spk").contains(k));
                let kills = matches!(slot.fields.get("kills"), Some(FieldValue::Bool(true)));
                if named || kills {
                    return true;
                }
            }
        }
        at = world.parent(e);
    }
    false
}

impl EditorCore {
    /// Every active collider of the running game in id order (at most
    /// [`MAX_SHAPES`]); empty when not playing.
    pub fn collision_shapes(&self) -> Vec<CollisionShape> {
        let Some(play) = &self.play else {
            return Vec::new();
        };
        let world = &play.sim.state.world;
        let mut ids: Vec<EntityId> = world
            .entities()
            .into_iter()
            .filter(|&e| {
                (world.has::<Collider>(e) || world.has::<MeshCollider>(e)) && world.is_active(e)
            })
            .collect();
        ids.sort_unstable();
        ids.truncate(MAX_SHAPES);
        ids.into_iter()
            .map(|id| {
                let collider = world.get::<Collider>(id).map(|c| *c).unwrap_or_default();
                let role = if deadly(world, id) {
                    ShapeRole::Deadly
                } else if collider.is_sensor {
                    ShapeRole::Trigger
                } else {
                    ShapeRole::Solid
                };
                CollisionShape {
                    id,
                    name: world.name(id),
                    role,
                    collider,
                    mesh: world.has::<MeshCollider>(id),
                    matrix: world.global_transform(id).matrix(),
                }
            })
            .collect()
    }
}
