//! Play From Here: start the game with the player standing at a chosen
//! spot, so a jump placed seconds ago can be tried at once.
//!
//! The player is the first active entity tagged `player` (what the Player
//! Character preset and the templates tag), else the first active entity
//! with a character controller. It is moved *before* the scripts'
//! `on_start` runs, so a game that remembers where the player started
//! (respawning, checkpoints) treats the chosen spot as the start; the
//! physics world sees the move as a teleport. Scripts can tell such a run
//! from a normal one (`game.play_from_here()`): the Spawn point template
//! then keeps the player where it stands (and respawns it there), the
//! Title screen template starts the game at once. A script written before
//! that (an older Spawn point placing the player on its pad) cannot undo
//! the placement either: the engine puts the player back on the spot after
//! the first `on_start` pass ([`ember_runtime::state::PlayFrom`]). The
//! edited scene is never touched.

use ember_runtime::core::glam::{Affine3A, Quat, Vec3};
use ember_runtime::core::{
    CharacterController, Collider, ColliderShape, EntityId, Transform, World,
};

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

/// The height of the lowest point of `collider` on an entity whose world
/// transform is `world_from_entity`, scaled the way the physics scales
/// primitive shapes (spheres by the largest scale component, capsules and
/// cylinders radially by the largest horizontal one). `None` for
/// non-finite input.
pub fn collider_bottom(collider: &Collider, world_from_entity: Affine3A) -> Option<f32> {
    let (scale, rotation, _) = world_from_entity.to_scale_rotation_translation();
    let s = if scale.is_finite() {
        scale.abs()
    } else {
        Vec3::ONE
    };
    let offset = if collider.offset.is_finite() {
        collider.offset
    } else {
        Vec3::ZERO
    };
    let centre = world_from_entity.transform_point3(offset);
    let turn = if collider.rotation.is_finite() {
        collider.rotation.normalize()
    } else {
        Quat::IDENTITY
    };
    let r = (rotation * turn).normalize();
    // How far each of the shape's own axes reaches down (|y| of the axis
    // in world space).
    let down = |axis: Vec3| (r * axis).y.abs();
    let fin = |v: f32| if v.is_finite() { v.abs() } else { 0.0 };
    let radial = s.x.max(s.z);
    let depth = match collider.shape {
        ColliderShape::Box { half_extents } => {
            let h = Vec3::new(
                fin(half_extents.x),
                fin(half_extents.y),
                fin(half_extents.z),
            ) * s;
            h.x * down(Vec3::X) + h.y * down(Vec3::Y) + h.z * down(Vec3::Z)
        }
        ColliderShape::Sphere { radius } => fin(radius) * s.max_element(),
        ColliderShape::Capsule {
            half_height,
            radius,
        } => fin(half_height) * s.y * down(Vec3::Y) + fin(radius) * radial,
        ColliderShape::Cylinder {
            half_height,
            radius,
        } => {
            let a = down(Vec3::Y).min(1.0);
            fin(half_height) * s.y * a + fin(radius) * radial * (1.0 - a * a).sqrt()
        }
    };
    let bottom = centre.y - depth;
    bottom.is_finite().then_some(bottom)
}

/// The lowest point of the solid (non-sensor) colliders of `root` and its
/// active descendants, `None` when they have none.
pub fn lowest_collider_point(world: &World, root: EntityId) -> Option<f32> {
    std::iter::once(root)
        .chain(world.descendants(root))
        .filter(|id| world.is_active(*id))
        .filter_map(|id| {
            let c = world.get::<Collider>(id).map(|c| *c)?;
            if c.is_sensor {
                return None;
            }
            collider_bottom(&c, world.compute_global_transform(id).0)
        })
        .reduce(f32::min)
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
    /// How far below its origin the player reaches: what stands on the
    /// ground is its colliders (a first-person player may have no body
    /// mesh, only a weapon at chest height), else its meshes; 1 m (the
    /// default capsule's half height) when it has neither.
    fn feet_below_origin(&mut self, player: EntityId) -> f32 {
        let origin = self.world.compute_global_transform(player).translation();
        let lowest = match lowest_collider_point(&self.world, player) {
            Some(y) => y,
            None => self
                .subtree_vertices(&[player])
                .into_iter()
                .map(|p| p.y)
                .fold(f32::INFINITY, f32::min),
        };
        if lowest.is_finite() {
            (origin.y - lowest).max(0.0)
        } else {
            1.0
        }
    }

    /// Starts play mode (restarting it when it runs) with the player
    /// ([`find_player`]) standing on the ground point `spot`; with
    /// `keep_on_restart`, the game's restarts of the scene start there too
    /// (see `ember_runtime::state::PlayFrom`). Returns the player, or
    /// `None` when the scene has none (the game still starts).
    pub fn start_play_from(
        &mut self,
        spot: Vec3,
        keep_on_restart: bool,
    ) -> EditorResult<Option<EntityId>> {
        if !spot.is_finite() {
            return Err(invalid("the start point must be finite"));
        }
        if self.play.is_some() {
            self.stop_play();
        }
        let player = find_player(&self.world);
        let pivot = player.map(|p| spot + Vec3::Y * (self.feet_below_origin(p) + CLEARANCE));
        self.start_play_with(|state| {
            if let (Some(p), Some(pivot)) = (player, pivot)
                && state.world.contains(p)
            {
                set_world_position(&mut state.world, p, pivot);
                // Scripts see `game.play_from_here()`; the engine keeps the
                // player on the spot if an `on_start` moves it anyway.
                state.play_from = Some(ember_runtime::state::PlayFrom {
                    entity: p,
                    scene_entity: p,
                    position: state.world.compute_global_transform(p).translation(),
                    placed: false,
                    keep_on_restart,
                });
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
    fn collider_bottoms_follow_shape_offset_rotation_and_scale() {
        let at = |y: f32| Affine3A::from_translation(Vec3::new(3.0, y, -2.0));
        let capsule = Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.5,
                radius: 0.4,
            },
            ..Collider::default()
        };
        assert!((collider_bottom(&capsule, at(1.0)).unwrap() - 0.1).abs() < 1e-5);
        // Lying on its side: only the radius reaches down.
        let lying = Collider {
            rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
            ..capsule
        };
        assert!((collider_bottom(&lying, at(1.0)).unwrap() - 0.6).abs() < 1e-5);
        // An offset box on a scaled entity.
        let boxed = Collider {
            shape: ColliderShape::Box {
                half_extents: Vec3::splat(0.5),
            },
            offset: Vec3::new(0.0, -1.0, 0.0),
            ..Collider::default()
        };
        let scaled = Affine3A::from_scale_rotation_translation(
            Vec3::splat(2.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 5.0, 0.0),
        );
        assert!((collider_bottom(&boxed, scaled).unwrap() - 2.0).abs() < 1e-5);
        let sphere = Collider {
            shape: ColliderShape::Sphere { radius: f32::NAN },
            ..Collider::default()
        };
        assert_eq!(collider_bottom(&sphere, at(1.0)), Some(1.0));
        assert_eq!(collider_bottom(&capsule, at(f32::NAN)), None);
    }

    #[test]
    fn colliders_decide_where_the_feet_are() {
        let mut w = World::new();
        let p = w.spawn_named("Player");
        w.insert(p, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
            .unwrap();
        assert_eq!(lowest_collider_point(&w, p), None);
        // A first-person player: a capsule on the root, a rifle child.
        w.insert(
            p,
            Collider {
                shape: ColliderShape::Capsule {
                    half_height: 0.5,
                    radius: 0.4,
                },
                ..Collider::default()
            },
        )
        .unwrap();
        let foot = w.spawn_named("Foot");
        w.set_parent(foot, Some(p)).unwrap();
        w.insert(foot, Transform::from_translation(Vec3::new(0.0, -1.2, 0.0)))
            .unwrap();
        w.insert(
            foot,
            Collider {
                is_sensor: true,
                ..Collider::default()
            },
        )
        .unwrap();
        w.update_global_transforms();
        let low = lowest_collider_point(&w, p).unwrap();
        assert!((low - 0.1).abs() < 1e-5, "sensors do not stand: {low}");
        w.insert(foot, Collider::default()).unwrap();
        w.update_global_transforms();
        let low = lowest_collider_point(&w, p).unwrap();
        assert!((low - (-0.7)).abs() < 1e-5, "a solid child counts: {low}");
        w.set_active(foot, false).unwrap();
        assert!((lowest_collider_point(&w, p).unwrap() - 0.1).abs() < 1e-5);
    }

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
        assert_eq!(core.start_play_from(spot, true).unwrap(), Some(p));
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
        assert!(core.start_play_from(Vec3::ZERO, true).unwrap().is_some());
        assert!(core.is_playing());
        assert!(core.start_play_from(Vec3::NAN, true).is_err());
    }

    fn hero(core: &mut EditorCore) -> EntityId {
        let p = core
            .create_entity(
                "Hero",
                None,
                Some(Transform::from_translation(Vec3::new(50.0, 1.0, 50.0))),
            )
            .unwrap();
        core.edit("tag", |w, _| {
            w.insert(p, Tags(vec!["player".into()]))
                .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        p
    }

    /// The game restarting its scene (R in the templates) starts the
    /// player on the Play From Here spot again, scripts still see
    /// `game.play_from_here()`; with the preference off it starts where
    /// the scene puts it.
    #[test]
    fn a_restart_starts_on_the_play_from_here_spot_again() {
        for keep in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut core = EditorCore::open(dir.path(), true).unwrap();
            core.set_audio_enabled(false);
            let p = hero(&mut core);
            let spot = Vec3::new(2.0, 3.0, -4.0);
            assert_eq!(core.start_play_from(spot, keep).unwrap(), Some(p));
            let start = core.active_world().global_transform(p).translation();
            core.step(3, 1.0 / 60.0).unwrap();
            // The game restarts: it loads the scene it runs.
            {
                let play = core.play.as_mut().unwrap();
                let current = play.sim.state.scenes().current().to_string();
                play.sim.state.requested_scene = Some(current);
            }
            core.step(2, 1.0 / 60.0).unwrap();
            let state = &core.play.as_ref().unwrap().sim.state;
            assert_eq!(state.play_from.is_some(), keep);
            let found = state
                .world
                .entities()
                .into_iter()
                .find(|&e| state.world.name(e) == "Hero")
                .unwrap();
            let pos = state.world.global_transform(found).translation();
            if keep {
                assert!(pos.abs_diff_eq(start, 1e-3), "{pos} vs {start}");
            } else {
                assert!(pos.abs_diff_eq(Vec3::new(50.0, 1.0, 50.0), 1e-3), "{pos}");
            }
        }
    }
}
