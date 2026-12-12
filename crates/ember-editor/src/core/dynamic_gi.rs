//! Dynamic GI in one click: an irradiance volume covering the whole level that relights
//! while the game runs, and quality presets for its cost.
//!
//! Screen-space GI only bounces light from what is on screen; a technical artist coming
//! from Unreal's Lumen expects bounce light from off-screen surfaces that follows moving
//! lights. Ember's dynamic irradiance volumes do that (each probe captures the surfaces
//! around it once and relights them on the GPU, see `docs/renderer.md`), but they had to be
//! placed, sized and tuned by hand. [`EditorCore::add_dynamic_gi`] fits one to the level's
//! bounds with a preset's probe spacing, bounces and capture size and sets the scene's
//! relight budget to the preset's ([`LightingQuality::dynamic_gi`]);
//! [`EditorCore::set_dynamic_gi_quality`] switches an existing setup between presets (the
//! budget, and every dynamic volume's bounces, capture size and update mode). Both are one
//! undo step.

use ember_runtime::core::lighting::{
    GiUpdate, IrradianceVolume, LightingQuality, dynamic_gi_volume,
};
use ember_runtime::core::{EntityId, Name, Transform};

use super::{EditorCore, EditorError, EditorResult};

impl EditorCore {
    /// Adds a dynamic irradiance volume named "Dynamic GI" covering the level (see the
    /// module docs; `Realtime`, or `OnLightChange` at Low) and sets the scene's dynamic GI budget to `quality`'s. Not while
    /// playing; refused for an empty scene. Returns the volume.
    pub fn add_dynamic_gi(&mut self, quality: LightingQuality) -> EditorResult<EntityId> {
        if self.play.is_some() {
            return Err(EditorError::Invalid(
                "stop the game to add dynamic GI to the scene".into(),
            ));
        }
        let (min, max) = self.scene_bounds().ok_or_else(|| {
            EditorError::Invalid("the scene has nothing for dynamic GI to light yet".into())
        })?;
        let (centre, volume) = dynamic_gi_volume(min, max, quality)
            .ok_or_else(|| EditorError::Invalid("the scene's bounds are not finite".into()))?;
        self.edit(&format!("Add dynamic GI ({})", quality.label()), |w, s| {
            let id = w.spawn_named("Dynamic GI");
            w.insert(id, Transform::from_translation(centre))
                .and_then(|()| w.insert(id, volume))
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            s.environment.dynamic_gi = quality.dynamic_gi();
            Ok(id)
        })
    }

    /// Applies dynamic GI quality preset `quality`: the scene's relight budget, and the
    /// bounces, capture size and update mode of every dynamic irradiance volume (their
    /// boxes and probe counts stay). One undo step. Returns how many volumes changed.
    pub fn set_dynamic_gi_quality(&mut self, quality: LightingQuality) -> EditorResult<usize> {
        let q = quality.dynamic_volume();
        self.edit(
            &format!("Dynamic GI quality {}", quality.label()),
            |w, s| {
                s.environment.dynamic_gi = quality.dynamic_gi();
                let ids: Vec<EntityId> = w
                    .entities()
                    .into_iter()
                    .filter(|&id| {
                        w.get::<IrradianceVolume>(id)
                            .is_some_and(|v| v.update != GiUpdate::Static)
                    })
                    .collect();
                let mut changed = 0;
                for id in ids {
                    if let Some(mut v) = w.get_mut::<IrradianceVolume>(id)
                        && (v.bounces, v.resolution, v.update)
                            != (q.bounces, q.resolution, q.update)
                    {
                        v.bounces = q.bounces;
                        v.resolution = q.resolution;
                        v.update = q.update;
                        changed += 1;
                    }
                }
                Ok(changed)
            },
        )
    }

    /// The scene's (or the running game's) dynamic GI preset, if its budget is one.
    #[must_use]
    pub fn dynamic_gi_quality(&self) -> Option<LightingQuality> {
        match &self.play {
            Some(p) => p.sim.state.settings.environment.dynamic_gi.preset(),
            None => self.settings.environment.dynamic_gi.preset(),
        }
    }

    /// The dynamic irradiance volumes of the scene shown, with their names.
    #[must_use]
    pub fn dynamic_gi_volumes(&self) -> Vec<(EntityId, String)> {
        let w = self.active_world();
        w.entities()
            .into_iter()
            .filter(|&id| {
                w.get::<IrradianceVolume>(id)
                    .is_some_and(|v| v.update != GiUpdate::Static)
            })
            .map(|id| {
                let name = w.get::<Name>(id).map(|n| n.0.clone()).unwrap_or_default();
                (id, name)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Vec3;
    use ember_runtime::core::{Material, MeshRenderer, Primitive};

    #[test]
    fn one_click_dynamic_gi_covers_the_level_and_presets_retune_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        assert!(
            core.add_dynamic_gi(LightingQuality::Medium).is_err(),
            "empty"
        );
        let floor = core
            .create_entity(
                "Floor",
                None,
                Some(Transform {
                    scale: Vec3::new(20.0, 1.0, 30.0),
                    ..Transform::default()
                }),
            )
            .unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                floor,
                MeshRenderer::primitive(Primitive::Cube, Material::default()),
            )
            .map_err(|e| EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        let gi = core.add_dynamic_gi(LightingQuality::Medium).unwrap();
        assert_eq!(core.history.undo_label(), Some("Add dynamic GI (Medium)"));
        let v: IrradianceVolume = (*core.world.get::<IrradianceVolume>(gi).unwrap()).clone();
        assert_eq!(v.update, GiUpdate::Realtime);
        assert!(v.size.x >= 20.0 && v.size.z >= 30.0, "{:?}", v.size);
        assert_eq!(core.dynamic_gi_quality(), Some(LightingQuality::Medium));
        assert_eq!(
            core.dynamic_gi_volumes(),
            vec![(gi, "Dynamic GI".to_string())]
        );

        assert_eq!(
            core.set_dynamic_gi_quality(LightingQuality::High).unwrap(),
            1
        );
        let v = core.world.get::<IrradianceVolume>(gi).unwrap();
        assert_eq!((v.bounces, v.resolution), (3, 16));
        drop(v);
        core.set_dynamic_gi_quality(LightingQuality::Low).unwrap();
        assert_eq!(
            core.world.get::<IrradianceVolume>(gi).unwrap().update,
            GiUpdate::OnLightChange
        );
        core.undo().unwrap();
        assert_eq!(core.dynamic_gi_quality(), Some(LightingQuality::High));
        core.undo().unwrap();
        assert_eq!(core.dynamic_gi_quality(), Some(LightingQuality::Medium));
        assert_eq!(core.world.get::<IrradianceVolume>(gi).unwrap().bounces, 2);
    }
}
