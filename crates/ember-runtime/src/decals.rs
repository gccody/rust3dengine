//! Maps [`Decal`] entities onto the renderer's [`DecalDesc`]s.
//!
//! Kept apart from `render.rs` so the rules can be tested without a GPU: which decals draw
//! (active entities whose decal paints something), in which order (ascending entity id, so
//! equal [`Decal::sort`] values layer the same way every run), and what happens when a
//! texture does not load (a decal whose colour texture is missing is skipped rather than
//! drawn as a solid box over the scene; a missing normal, surface or emission map only
//! drops that map).

use ember_core::glam::{Mat4, Vec3};
use ember_core::world::Uid;
use ember_core::{Decal, EntityId, IdSet, World};
use ember_renderer::{DecalDesc, TextureHandle};

/// The active, visible decals of `world` in ascending entity order, sanitised.
/// `inactive` is [`World::inactive_entities`] (computed once per frame by the caller).
pub fn gather(world: &World, inactive: &IdSet) -> Vec<(EntityId, Decal)> {
    let mut out: Vec<(EntityId, Decal)> = world
        .ecs()
        .query::<(&Uid, &Decal)>()
        .iter()
        .filter(|(u, _)| !inactive.contains(&u.0))
        .map(|(u, d)| (u.0, d.sanitized()))
        .filter(|(_, d)| d.is_visible())
        .collect();
    out.sort_by_key(|(id, _)| *id);
    out
}

/// A loaded texture slot of a decal: `Ok(None)` when the decal has none, `Err(())` when it
/// names one that failed to load.
pub type TextureSlot = Result<Option<TextureHandle>, ()>;

/// The loaded texture slots of a decal: colour, normal, surface and emission map.
pub type TextureSlots = [TextureSlot; 4];

/// The renderer description of a sanitised decal placed by the entity matrix `global`, or
/// `None` when it cannot draw (its colour texture failed to load, or nothing is left once
/// a failed normal map is dropped).
pub fn describe(decal: &Decal, global: Mat4, textures: TextureSlots) -> Option<DecalDesc> {
    let [texture, normal_texture, surface_texture, emission_texture] = textures;
    let texture = texture.ok()?;
    let normal_texture = normal_texture.unwrap_or(None);
    let paints = decal.color.w > 0.0
        && (decal.affect_color || decal.affect_surface || decal.emission_linear() != Vec3::ZERO);
    let bends = normal_texture.is_some() && decal.normal_strength > 0.0;
    if !paints && !bends {
        return None;
    }
    Some(DecalDesc {
        transform: decal.box_matrix(global),
        color: decal.color,
        texture,
        normal_texture,
        normal_strength: decal.normal_strength,
        angle_fade: decal.angle_fade_cos(),
        depth_fade: decal.depth_fade,
        affect_color: decal.affect_color,
        affect_surface: decal.affect_surface,
        roughness: decal.roughness,
        metallic: decal.metallic,
        surface_texture: surface_texture.unwrap_or(None),
        emission: decal.emission_linear(),
        emission_texture: emission_texture.unwrap_or(None),
        sort: decal.sort,
        cull_mask: decal.cull_mask,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::glam::{Vec3, Vec4};
    use ember_core::{Inactive, Transform};

    #[test]
    fn gathers_active_visible_decals_in_entity_order() {
        let mut world = World::new();
        let ids: Vec<EntityId> = (0..4).map(|i| world.spawn_named(format!("d{i}"))).collect();
        for id in &ids {
            world.insert(*id, Transform::default()).unwrap();
            world.insert(*id, Decal::default()).unwrap();
        }
        world.insert(ids[1], Inactive {}).unwrap();
        world
            .insert(
                ids[2],
                Decal {
                    color: Vec4::new(1.0, 1.0, 1.0, 0.0),
                    ..Decal::default()
                },
            )
            .unwrap();
        world
            .insert(
                ids[3],
                Decal {
                    size: Vec3::new(f32::NAN, 2.0, 2.0),
                    ..Decal::default()
                },
            )
            .unwrap();
        let got = gather(&world, &world.inactive_entities());
        let got_ids: Vec<EntityId> = got.iter().map(|(id, _)| *id).collect();
        assert_eq!(got_ids, vec![ids[0], ids[3]]);
        assert_eq!(got[1].1.size, Vec3::new(1.0, 2.0, 2.0), "sanitised");
    }

    #[test]
    fn missing_textures_skip_or_degrade() {
        let d = Decal {
            size: Vec3::new(2.0, 1.0, 0.5),
            texture: Some("t.png".into()),
            sort: 3,
            cull_mask: 0b101,
            ..Decal::default()
        };
        let global = Mat4::from_translation(Vec3::X);
        let desc = describe(&d, global, [Ok(None); 4]).unwrap();
        assert_eq!(desc.transform, d.box_matrix(global));
        assert_eq!(desc.sort, 3);
        assert_eq!(desc.cull_mask, 0b101);
        assert!((desc.angle_fade - d.angle_fade_cos()).abs() < 1e-6);
        // A colour texture that failed: skipped instead of a solid box.
        assert!(describe(&d, global, [Err(()), Ok(None), Ok(None), Ok(None)]).is_none());
        // A normal-only decal whose normal map failed has nothing left to draw.
        let dent = Decal {
            affect_color: false,
            normal_texture: Some("n.png".into()),
            ..Decal::default()
        };
        assert!(describe(&dent, global, [Ok(None), Err(()), Ok(None), Ok(None)]).is_none());
        // A painting decal keeps its colour when only the normal map failed.
        let both = Decal {
            normal_texture: Some("n.png".into()),
            ..Decal::default()
        };
        let desc = describe(&both, global, [Ok(None), Err(()), Ok(None), Ok(None)]).unwrap();
        assert_eq!(desc.normal_texture, None);
        // Failed surface and emission maps drop to the constants.
        let desc = describe(&both, global, [Ok(None), Ok(None), Err(()), Err(())]).unwrap();
        assert_eq!((desc.surface_texture, desc.emission_texture), (None, None));
    }

    #[test]
    fn surface_and_emission_reach_the_renderer() {
        let global = Mat4::IDENTITY;
        let wet = Decal {
            affect_color: false,
            affect_surface: true,
            roughness: 0.1,
            metallic: 0.3,
            ..Decal::default()
        };
        let desc = describe(&wet, global, [Ok(None); 4]).expect("surface-only draws");
        assert!(desc.affect_surface && !desc.affect_color);
        assert_eq!((desc.roughness, desc.metallic), (0.1, 0.3));
        assert_eq!(desc.emission, Vec3::ZERO);
        let glow = Decal {
            affect_color: false,
            emission: Vec3::new(1.0, 0.5, 0.0),
            emission_strength: 4.0,
            ..Decal::default()
        };
        let desc = describe(&glow, global, [Ok(None); 4]).expect("emission-only draws");
        assert_eq!(desc.emission, Vec3::new(4.0, 2.0, 0.0));
        // Neither colour, surface, emission nor normals: nothing to draw.
        let nothing = Decal {
            affect_color: false,
            ..Decal::default()
        };
        assert!(describe(&nothing, global, [Ok(None); 4]).is_none());
    }
}
