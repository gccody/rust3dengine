//! Ready-made particle effects in the editor: **Create → Effects** and the
//! `effects.create` RPC.
//!
//! A newcomer who wants "a fire here" should not have to learn twenty emitter
//! fields first; the presets ([`EffectPreset`]) are complete effects that read
//! well on the default scene, and creating one is a single undoable step that
//! the edit-mode particle preview plays at once.

use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EffectPreset, EntityId, Transform};

use super::{EditorCore, EditorResult, invalid};

impl EditorCore {
    /// Creates an entity named after `preset` with its particle emitter, at
    /// `position` (world space; under `parent` when given, keeping that world
    /// position). One undo step. Returns the new entity.
    pub fn create_effect(
        &mut self,
        preset: EffectPreset,
        position: Vec3,
        parent: Option<EntityId>,
    ) -> EditorResult<EntityId> {
        if !position.is_finite() {
            return Err(invalid(format!("position must be finite, got {position}")));
        }
        if let Some(p) = parent
            && !self.active_world().contains(p)
        {
            return Err(invalid(format!("entity {p} does not exist")));
        }
        let name = preset.label();
        self.edit(&format!("Create {name}"), |w, _| {
            let id = w.spawn_named(name);
            w.insert(id, Transform::from_translation(position))
                .map_err(|e| invalid(e.to_string()))?;
            w.insert(id, preset.emitter())
                .map_err(|e| invalid(e.to_string()))?;
            if let Some(p) = parent {
                w.set_parent_keep_world(id, Some(p))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            Ok(id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::ParticleEmitter;

    #[test]
    fn effects_are_created_undoably_and_play_in_the_preview() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let fire = core
            .create_effect(EffectPreset::Fire, Vec3::new(1.0, 0.0, 2.0), None)
            .unwrap();
        assert_eq!(core.world.name(fire), "Fire");
        assert_eq!(
            *core.world.get::<ParticleEmitter>(fire).unwrap(),
            EffectPreset::Fire.emitter()
        );
        assert_eq!(
            core.world.global_transform(fire).translation(),
            Vec3::new(1.0, 0.0, 2.0)
        );
        // Under a parent, the world position is kept.
        let torch = core.world.spawn_named("Torch");
        core.world
            .insert(torch, Transform::from_translation(Vec3::new(5.0, 1.0, 0.0)))
            .unwrap();
        let flame = core
            .create_effect(EffectPreset::Fire, Vec3::new(5.0, 2.0, 0.0), Some(torch))
            .unwrap();
        core.world.update_global_transforms();
        assert_eq!(core.world.parent(flame), Some(torch));
        assert!(
            core.world
                .global_transform(flame)
                .translation()
                .distance(Vec3::new(5.0, 2.0, 0.0))
                < 1e-4
        );
        core.undo().unwrap();
        assert!(!core.world.contains(flame));
        // Bad input is refused without a change.
        let before = core.history.undo_len();
        assert!(
            core.create_effect(EffectPreset::Smoke, Vec3::NAN, None)
                .is_err()
        );
        assert!(
            core.create_effect(EffectPreset::Smoke, Vec3::ZERO, Some(EntityId(9999)))
                .is_err()
        );
        assert_eq!(core.history.undo_len(), before);
        // Every preset emits in the edit-mode preview.
        for p in EffectPreset::ALL {
            let id = core.create_effect(p, Vec3::ZERO, None).unwrap();
            core.step_particle_preview(0.5).unwrap();
            assert!(
                ember_runtime::particles::status(&core.world, id).1 > 0,
                "{} shows particles after half a second",
                p.label()
            );
        }
    }
}
