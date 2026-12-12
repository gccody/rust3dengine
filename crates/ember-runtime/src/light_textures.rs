//! IES profiles and cookies of the scene's lights, kept on the GPU.
//!
//! The renderer holds every light texture of a frame in one array
//! (`Renderer::set_light_textures`), so this cache gathers the files the active lights
//! name ([`LightProfile`] on point and spot lights, [`LightCookie`] on spot and
//! directional lights), uploads them when that set or one of the files changes, and
//! hands out each file's [`LightTextureId`]. A file that does not load is reported once
//! (until it changes on disk) and its lights render unshaped, never with a stale or
//! wrong texture.

use std::collections::BTreeMap;
use std::time::SystemTime;

use ember_core::assets::AssetSource;
use ember_core::components::{DirectionalLight, PointLight};
use ember_core::lookdev::{LightCookie, LightProfile, SpotLight};
use ember_core::world::Uid;
use ember_core::{EntityId, World};
use ember_renderer::ies::{IesProfile, MAX_IES_BYTES};
use ember_renderer::image_data::decode_rgba8_limited;
use ember_renderer::{GpuContext, LightTexture, LightTextureId, MAX_LIGHT_TEXTURES, Renderer};

/// Largest cookie image read (it is resampled to 256² anyway).
const MAX_COOKIE_DIMENSION: u32 = 4096;

/// What a light texture file is used as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LightTextureKind {
    /// An `.ies` photometric profile.
    Profile,
    /// A cookie image.
    Cookie,
}

/// A light texture file: its use and project path.
pub type LightTextureKey = (LightTextureKind, String);

/// The light textures on the GPU and the files they came from.
#[derive(Debug, Default)]
pub struct LightTextureCache {
    /// Uploaded files in texture order, with their modification times.
    loaded: Vec<(LightTextureKey, Option<SystemTime>)>,
    /// Files that failed, with the modification time they failed at (retried when it
    /// changes).
    failed: BTreeMap<LightTextureKey, Option<SystemTime>>,
    /// Problems to report (drained by [`Self::take_errors`]).
    errors: Vec<String>,
}

/// The light texture files the active lights of `world` use, in a stable order.
#[must_use]
pub fn wanted(world: &World, is_active: &dyn Fn(EntityId) -> bool) -> Vec<LightTextureKey> {
    let mut out = std::collections::BTreeSet::new();
    let profiles = world
        .ecs()
        .query::<(&Uid, &LightProfile, hecs::Or<&PointLight, &SpotLight>)>()
        .iter()
        .filter_map(|(u, p, _)| Some((u.0, p.file()?)))
        .collect::<Vec<_>>();
    let cookies = world
        .ecs()
        .query::<(&Uid, &LightCookie, hecs::Or<&SpotLight, &DirectionalLight>)>()
        .iter()
        .filter_map(|(u, c, _)| Some((u.0, c.file()?)))
        .collect::<Vec<_>>();
    for (kind, list) in [
        (LightTextureKind::Profile, profiles),
        (LightTextureKind::Cookie, cookies),
    ] {
        out.extend(
            list.into_iter()
                .filter(|(id, _)| is_active(*id))
                .map(|(_, f)| (kind, f)),
        );
    }
    out.into_iter().collect()
}

impl LightTextureCache {
    /// Makes the renderer hold `wanted` (from [`wanted`]): reloads everything when the
    /// set changed or a file changed on disk, otherwise does nothing.
    pub fn update(
        &mut self,
        ctx: &GpuContext,
        renderer: &mut Renderer,
        assets: &dyn AssetSource,
        wanted: &[LightTextureKey],
    ) {
        let wanted: Vec<&LightTextureKey> = wanted
            .iter()
            .filter(|k| {
                self.failed
                    .get(*k)
                    .is_none_or(|t| assets.modified(&k.1) != *t)
            })
            .take(MAX_LIGHT_TEXTURES)
            .collect();
        let same = wanted.len() == self.loaded.len()
            && wanted
                .iter()
                .zip(&self.loaded)
                .all(|(k, (l, t))| *k == l && assets.modified(&k.1) == *t);
        if same {
            return;
        }
        let mut loaded = Vec::new();
        let mut textures = Vec::new();
        for key in wanted {
            let time = assets.modified(&key.1);
            match load(assets, key) {
                Ok(t) => {
                    self.failed.remove(key);
                    textures.push(t);
                    loaded.push((key.clone(), time));
                }
                Err(e) => {
                    self.errors.push(e);
                    self.failed.insert(key.clone(), time);
                }
            }
        }
        match renderer.set_light_textures(ctx, &textures) {
            Ok(()) => self.loaded = loaded,
            Err(e) => {
                self.errors.push(format!("light textures: {e}"));
                self.loaded.clear();
                // Drop the old set too, so no light points at a wrong layer.
                let _ = renderer.set_light_textures(ctx, &[]);
            }
        }
    }

    /// The texture of `file` used as `kind`, when it is on the GPU.
    #[must_use]
    pub fn id(&self, kind: LightTextureKind, file: &str) -> Option<LightTextureId> {
        self.loaded
            .iter()
            .position(|((k, f), _)| *k == kind && f == file)
            .map(|i| LightTextureId(i as u32))
    }

    /// The profile texture of the light `id`, when it has one on the GPU.
    #[must_use]
    pub fn profile_of(&self, world: &World, id: EntityId) -> Option<LightTextureId> {
        let file = world.get::<LightProfile>(id)?.file()?;
        self.id(LightTextureKind::Profile, &file)
    }

    /// The cookie texture of the light `id` and its world size, when it has one on the GPU.
    #[must_use]
    pub fn cookie_of(&self, world: &World, id: EntityId) -> Option<(LightTextureId, f32)> {
        let c = world.get::<LightCookie>(id)?;
        let file = c.file()?;
        Some((self.id(LightTextureKind::Cookie, &file)?, c.size_clamped()))
    }

    /// Problems found since the last call.
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }
}

/// Reads and decodes one light texture file.
pub(crate) fn load(
    assets: &dyn AssetSource,
    (kind, file): &LightTextureKey,
) -> Result<LightTexture, String> {
    if assets.size(file).is_some_and(|s| s > 64 << 20) {
        return Err(format!("{file}: larger than 64 MiB"));
    }
    let bytes = assets.read(file).map_err(|e| format!("{file}: {e}"))?;
    match kind {
        LightTextureKind::Profile => {
            if bytes.len() > MAX_IES_BYTES {
                return Err(format!("{file}: an IES file larger than 1 MiB"));
            }
            IesProfile::parse(&bytes)
                .map(LightTexture::Profile)
                .map_err(|e| format!("{file}: {e}"))
        }
        LightTextureKind::Cookie => decode_rgba8_limited(
            &bytes,
            None,
            MAX_COOKIE_DIMENSION,
            u64::from(MAX_COOKIE_DIMENSION).pow(2) * 4,
        )
        .map(LightTexture::Cookie)
        .map_err(|e| format!("{file}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::components::Transform;

    #[test]
    fn only_active_lights_of_the_right_kind_want_their_files() {
        let mut world = World::new();
        let spot = world.spawn_named("Spot");
        world.insert(spot, Transform::default()).unwrap();
        world.insert(spot, SpotLight::default()).unwrap();
        world
            .insert(
                spot,
                LightCookie {
                    texture: "gobo.png".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert(
                spot,
                LightProfile {
                    ies: "a.ies".into(),
                },
            )
            .unwrap();
        // A point light cannot use a cookie; a profile without a light is unused.
        let point = world.spawn_named("Point");
        world.insert(point, PointLight::default()).unwrap();
        world
            .insert(
                point,
                LightCookie {
                    texture: "unused.png".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert(
                point,
                LightProfile {
                    ies: "b.ies".into(),
                },
            )
            .unwrap();
        let bare = world.spawn_named("Bare");
        world
            .insert(
                bare,
                LightProfile {
                    ies: "c.ies".into(),
                },
            )
            .unwrap();
        let all = wanted(&world, &|_| true);
        assert_eq!(
            all,
            vec![
                (LightTextureKind::Profile, "a.ies".to_string()),
                (LightTextureKind::Profile, "b.ies".to_string()),
                (LightTextureKind::Cookie, "gobo.png".to_string()),
            ]
        );
        let without_point = wanted(&world, &|id| id != point);
        assert_eq!(without_point.len(), 2);
    }
}
