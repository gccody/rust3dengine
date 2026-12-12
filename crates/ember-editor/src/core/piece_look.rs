//! Look and collision of objects built of parts, set on the object itself.
//!
//! A blockout platform draws and collides through its generated "Deck"
//! child, a coin through its "Disc": the root has no Mesh Renderer or
//! Collider for the inspector to show. A beginner coming from Roblox
//! expects *Solid* (CanCollide), *Visible* and *Transparency* right on the
//! object they placed. [`PieceLook`] reads those settings from the parts
//! (see [`ember_runtime::core::parts`], the same rule the script bindings
//! follow) and [`apply`] writes them to every part, so the inspector's
//! "Parts" card, the RPC method `entity.set_piece_look` and the Spark
//! properties `solid`, `visible`, `alpha` and `color` on the root agree.

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::parts::{collider_parts, mesh_parts};
use ember_runtime::core::{AlphaMode, Collider, EntityId, MeshRenderer, World};

use super::{EditorCore, EditorResult, invalid};

/// The settings of an object's parts. Reading gives the first part's
/// values; `None` means the object has no part of that kind.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PieceLook {
    /// Whether its colliders block (not triggers).
    pub solid: Option<bool>,
    /// Whether its meshes are drawn.
    pub visible: Option<bool>,
    /// How see-through its meshes are: 0 opaque, 1 invisible (Roblox's
    /// Transparency; the material's alpha is `1 - transparency`).
    pub transparency: Option<f32>,
    /// Base colour of its meshes (linear RGB).
    pub color: Option<Vec3>,
}

impl PieceLook {
    /// The current settings of `id`'s parts, or `None` when `id` draws and
    /// collides by itself (its own components are edited as usual) or has
    /// no parts at all.
    pub fn read(world: &World, id: EntityId) -> Option<Self> {
        if !ember_runtime::core::parts::acts_through_parts(world, id) {
            return None;
        }
        let meshes = mesh_parts(world, id);
        let colliders = collider_parts(world, id);
        let mesh = meshes
            .first()
            .and_then(|&p| world.get::<MeshRenderer>(p).map(|m| (*m).clone()));
        let collider = colliders
            .first()
            .and_then(|&p| world.get::<Collider>(p).map(|c| *c));
        Some(Self {
            solid: collider.map(|c| !c.is_sensor),
            visible: mesh.as_ref().map(|m| m.visible),
            transparency: mesh
                .as_ref()
                .map(|m| (1.0 - m.material.base_color.w).clamp(0.0, 1.0)),
            color: mesh.as_ref().map(|m| m.material.base_color.truncate()),
        })
    }
}

/// Writes the settings that are `Some` to every part of `id`. A
/// transparency above zero switches the material to blending (and back
/// to opaque at zero), so the value shows at once. Returns how many parts
/// changed.
///
/// # Errors
/// A non-finite or out-of-range value, or a setting the object has no part
/// for (Solid on an object without colliders).
pub fn apply(world: &mut World, id: EntityId, look: PieceLook) -> Result<usize, String> {
    if let Some(t) = look.transparency
        && !(t.is_finite() && (0.0..=1.0).contains(&t))
    {
        return Err(format!("transparency must be between 0 and 1, got {t}"));
    }
    if let Some(c) = look.color
        && !c.is_finite()
    {
        return Err("the colour must be finite".into());
    }
    let meshes = mesh_parts(world, id);
    let colliders = collider_parts(world, id);
    let name = world.name(id);
    if look.solid.is_some() && colliders.is_empty() {
        return Err(format!("\"{name}\" has no collider to make solid or not"));
    }
    if (look.visible.is_some() || look.transparency.is_some() || look.color.is_some())
        && meshes.is_empty()
    {
        return Err(format!("\"{name}\" draws no mesh"));
    }
    let mut changed = 0;
    if let Some(solid) = look.solid {
        for p in &colliders {
            if let Some(c) = world.get::<Collider>(*p).map(|c| *c)
                && c.is_sensor == solid
            {
                world
                    .insert(
                        *p,
                        Collider {
                            is_sensor: !solid,
                            ..c
                        },
                    )
                    .map_err(|e| e.to_string())?;
                changed += 1;
            }
        }
    }
    for p in &meshes {
        let Some(before) = world.get::<MeshRenderer>(*p).map(|m| (*m).clone()) else {
            continue;
        };
        let mut m = before.clone();
        if let Some(v) = look.visible {
            m.visible = v;
        }
        if let Some(c) = look.color {
            m.material.base_color = c.extend(m.material.base_color.w);
        }
        if let Some(t) = look.transparency {
            m.material.base_color.w = 1.0 - t;
            if t > 0.0 {
                m.material.alpha_mode = AlphaMode::Blend;
            } else if m.material.alpha_mode == AlphaMode::Blend {
                m.material.alpha_mode = AlphaMode::Opaque;
            }
        }
        if m != before {
            world.insert(*p, m).map_err(|e| e.to_string())?;
            changed += 1;
        }
    }
    Ok(changed)
}

impl EditorCore {
    /// Sets the look and collision of the parts of the objects `ids` (see
    /// [`apply`]) as one undo step. Objects that draw and collide by
    /// themselves get the same settings on their own components.
    ///
    /// # Errors
    /// An unknown entity, an invalid value or a setting an object has no
    /// part for; nothing changes then.
    pub fn set_piece_look(&mut self, ids: &[EntityId], look: PieceLook) -> EditorResult<usize> {
        for &id in ids {
            if !self.active_world().contains(id) {
                return Err(invalid(format!("entity {id} does not exist")));
            }
        }
        let ids = ids.to_vec();
        self.edit("Set look", move |w, _| {
            let mut n = 0;
            for id in ids {
                n += apply(w, id, look).map_err(invalid)?;
            }
            Ok(n)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{Blockout, BlockoutShape, Transform};

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        (dir, core)
    }

    fn platform(core: &mut EditorCore) -> EntityId {
        core.create_blockout(
            BlockoutShape::Platform {
                width: 4.0,
                depth: 4.0,
                height: 0.5,
            },
            None,
            Transform::default(),
        )
        .unwrap()
    }

    #[test]
    fn platform_reads_and_sets_its_deck() {
        let (_dir, mut core) = project();
        let id = platform(&mut core);
        let w = core.active_world();
        assert!(w.has::<Blockout>(id));
        let look = PieceLook::read(w, id).expect("a platform acts through its deck");
        assert_eq!(look.solid, Some(true));
        assert_eq!(look.visible, Some(true));
        assert_eq!(look.transparency, Some(0.0));
        let n = core
            .set_piece_look(
                &[id],
                PieceLook {
                    solid: Some(false),
                    transparency: Some(0.5),
                    ..PieceLook::default()
                },
            )
            .unwrap();
        assert!(n >= 1);
        let w = core.active_world();
        let look = PieceLook::read(w, id).unwrap();
        assert_eq!(look.solid, Some(false));
        assert_eq!(look.transparency, Some(0.5));
        let deck = crate::core::blockout::parts(w, id)[0];
        assert_eq!(
            w.get::<MeshRenderer>(deck).unwrap().material.alpha_mode,
            AlphaMode::Blend
        );
        // One undo step brings it all back.
        core.undo().unwrap();
        let look = PieceLook::read(core.active_world(), id).unwrap();
        assert_eq!(look.solid, Some(true));
        assert_eq!(look.transparency, Some(0.0));
    }

    #[test]
    fn rebuilding_keeps_the_look() {
        let (_dir, mut core) = project();
        let id = platform(&mut core);
        core.set_piece_look(
            &[id],
            PieceLook {
                visible: Some(false),
                ..PieceLook::default()
            },
        )
        .unwrap();
        core.edit("resize", |w, _| {
            let mut b = *w.get::<Blockout>(id).unwrap();
            b.shape = BlockoutShape::Platform {
                width: 6.0,
                depth: 4.0,
                height: 0.5,
            };
            w.insert(id, b).map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        assert_eq!(
            PieceLook::read(core.active_world(), id).unwrap().visible,
            Some(false)
        );
    }

    #[test]
    fn bad_values_and_missing_parts_fail() {
        let (_dir, mut core) = project();
        let id = platform(&mut core);
        let bad = core.set_piece_look(
            &[id],
            PieceLook {
                transparency: Some(2.0),
                ..PieceLook::default()
            },
        );
        assert!(bad.is_err());
        let empty = core.edit("e", |w, _| Ok(w.spawn_named("Empty"))).unwrap();
        assert!(PieceLook::read(core.active_world(), empty).is_none());
        let err = core
            .set_piece_look(
                &[empty],
                PieceLook {
                    solid: Some(true),
                    ..PieceLook::default()
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("no collider"), "{err}");
    }
}
