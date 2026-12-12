//! Starter Content models that arrive ready to play.
//!
//! A tester dragged the Starter Content *Spikes* into a level and was
//! surprised that walking into them did nothing: a model is only a look.
//! The library's gameplay models now come in as the piece they picture,
//! like Roblox Toolbox items that carry their scripts: the **coin** and the
//! **gem** as a spinning collectible (the Coin piece of Create › Gameplay),
//! the **key** as a pickup named "Key" (doors can wait for it), the **flag**
//! as the Goal, and the **spikes** as a hazard that hurts and knocks back
//! (a trigger covering the plate with the Hazard script). The model
//! replaces the piece's placeholder shapes; everything else (trigger, script,
//! tags) is the same as Create › Gameplay makes, in one undo step. Other
//! models (a crate, a tree) are scenery and import as before.

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::{Collider, ColliderShape, EntityId, Script, Tags, Transform, World};

use super::gameplay_presets::GameplayPreset;
use super::placement::Nest;
use super::{EditorCore, EditorResult, invalid, level};
use crate::script_templates;

/// What a Starter Content model becomes when placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StarterRole {
    /// A collectible coin (the Coin piece); `key` names it "Key" (not
    /// counted as a coin).
    Collectible {
        /// Named "Key" instead of "Coin".
        key: bool,
    },
    /// The finish (the Goal piece).
    Goal,
    /// A hazard: a trigger with the Hazard script.
    Hazard,
}

/// The role of the Starter Content model at project path `path`
/// (`assets/starter/models/<name>.glb`), if it has one.
pub fn starter_role(path: &str) -> Option<StarterRole> {
    let name = path.strip_prefix("assets/starter/models/")?;
    match name {
        "coin.glb" | "gem.glb" => Some(StarterRole::Collectible { key: false }),
        "key.glb" => Some(StarterRole::Collectible { key: true }),
        "flag.glb" => Some(StarterRole::Goal),
        "spikes.glb" => Some(StarterRole::Hazard),
        _ => None,
    }
}

/// "Spikes" for `.../spikes.glb`.
fn title_of(path: &str) -> String {
    let stem = path.rsplit('/').next().unwrap_or(path);
    let stem = stem.split('.').next().unwrap_or(stem);
    let mut c = stem.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_else(|| "Hazard".to_string())
}

/// Where the model sits on its piece.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Anchor {
    /// Its centre at the piece's origin (a floating pickup).
    Centre,
    /// Its bottom centre at this point of the piece.
    Ground(Vec3),
}

impl EditorCore {
    /// The bounds `(min, max)` of the model at `path` as it will be placed.
    fn model_bounds(&mut self, path: &str) -> EditorResult<(Vec3, Vec3)> {
        let plan = self.model_import_plan(path)?;
        let mut scratch = World::new();
        let probe = plan.instantiate(&mut scratch, Some(Transform::IDENTITY));
        scratch.update_global_transforms();
        let corners = level::subtree_corners(&scratch, &mut self.level, probe);
        let (lo, hi) = corners.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(lo, hi), p| (lo.min(*p), hi.max(*p)),
        );
        if lo.is_finite() && hi.is_finite() {
            Ok((lo, hi))
        } else {
            Err(invalid(format!("{path} has no geometry")))
        }
    }

    /// Puts the model at `path` under `parent` at `anchor`, removing the
    /// children named in `replaces` (the piece's placeholder shapes). One
    /// undo step.
    fn dress_piece(
        &mut self,
        parent: EntityId,
        path: &str,
        anchor: Anchor,
        replaces: &[&str],
    ) -> EditorResult<EntityId> {
        let (lo, hi) = self.model_bounds(path)?;
        let plan = self.model_import_plan(path)?;
        let offset = match anchor {
            Anchor::Centre => -(lo + hi) * 0.5,
            Anchor::Ground(at) => at - Vec3::new((lo.x + hi.x) * 0.5, lo.y, (lo.z + hi.z) * 0.5),
        };
        // Undo the piece's own scale, so the model keeps its size.
        let scale = self.world.global_transform(parent).to_transform().scale;
        let inv = Vec3::new(1.0 / scale.x, 1.0 / scale.y, 1.0 / scale.z);
        let placement = Transform {
            translation: offset * inv,
            rotation: Quat::IDENTITY,
            scale: inv,
        };
        let replaces: Vec<String> = replaces.iter().map(|s| (*s).to_string()).collect();
        self.edit(&format!("Dress {}", plan.name), move |w, _| {
            for child in w.children(parent) {
                if replaces.iter().any(|r| *r == w.name(child)) {
                    w.despawn(child).map_err(|e| invalid(e.to_string()))?;
                }
            }
            let root = plan.instantiate(w, Some(placement));
            w.set_parent(root, Some(parent))
                .map_err(|e| invalid(e.to_string()))?;
            Ok(root)
        })
    }

    /// Places the Starter Content model at `path` as the gameplay piece it
    /// pictures (see the module docs), standing at `at` in `nest`. One undo
    /// step. Returns `None` for models without a role.
    ///
    /// # Errors
    /// A model that cannot be read, a script that cannot be written.
    pub fn place_starter_piece(
        &mut self,
        path: &str,
        at: Vec3,
        nest: Nest,
    ) -> EditorResult<Option<EntityId>> {
        let Some(role) = starter_role(path) else {
            return Ok(None);
        };
        if !at.is_finite() {
            return Err(invalid("the position must be finite"));
        }
        self.as_one_step(|core| {
            let id = match role {
                StarterRole::Collectible { key } => {
                    let id = core.create_gameplay_in(GameplayPreset::Coin, at, nest)?;
                    core.dress_piece(id, path, Anchor::Centre, &["Disc"])?;
                    if key {
                        core.edit("Name Key", |w, _| {
                            let name = super::unique_instance_name(w, "Key");
                            w.insert(id, ember_runtime::core::Name(name))
                                .map_err(|e| invalid(e.to_string()))?;
                            if let Some(mut t) = w.get_mut::<Tags>(id) {
                                t.0.retain(|t| t != "coin");
                            }
                            Ok(())
                        })?;
                    }
                    id
                }
                StarterRole::Goal => {
                    let id = core.create_gameplay_in(GameplayPreset::Goal, at, nest)?;
                    core.dress_piece(
                        id,
                        path,
                        Anchor::Ground(Vec3::new(0.0, 0.1, -0.8)),
                        &["Pole", "Flag"],
                    )?;
                    id
                }
                StarterRole::Hazard => core.place_hazard(path, at, nest)?,
            };
            Ok(Some(id))
        })
    }

    /// A hazard of the model at `path`: a trigger as big as the model (and
    /// a little higher, so a walking player is inside it) with the Hazard
    /// script.
    fn place_hazard(&mut self, path: &str, at: Vec3, nest: Nest) -> EditorResult<EntityId> {
        const SCRIPT: &str = "scripts/hazard.spk";
        if !self.assets.exists(SCRIPT) {
            let template = script_templates::SCRIPT_TEMPLATES
                .iter()
                .find(|t| t.name == "Hazard")
                .ok_or_else(|| invalid("no Hazard script template"))?;
            self.write_script(SCRIPT, template.source, true)?;
        }
        let (lo, hi) = self.model_bounds(path)?;
        let size = (hi - lo).max(Vec3::splat(0.1));
        let title = title_of(path);
        let id = self.edit(&format!("Create {title}"), move |w, _| {
            let id = w.spawn_named(super::unique_instance_name(w, &title));
            w.insert(id, Transform::from_translation(at))
                .map_err(|e| invalid(e.to_string()))?;
            // From the ground to 0.4 m above the spikes' tips.
            let height = size.y + 0.4;
            w.insert(
                id,
                Collider {
                    shape: ColliderShape::Box {
                        half_extents: Vec3::new(size.x * 0.5, height * 0.5, size.z * 0.5),
                    },
                    offset: Vec3::new(0.0, height * 0.5, 0.0),
                    is_sensor: true,
                    ..Collider::default()
                },
            )
            .map_err(|e| invalid(e.to_string()))?;
            w.insert(id, Script::new(SCRIPT))
                .map_err(|e| invalid(e.to_string()))?;
            w.insert(id, Tags(vec!["hazard".into()]))
                .map_err(|e| invalid(e.to_string()))?;
            super::placement::apply_nest(w, id, nest).map_err(|e| invalid(e.to_string()))?;
            Ok(id)
        })?;
        self.dress_piece(id, path, Anchor::Ground(Vec3::ZERO), &[])?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_follow_the_library_models() {
        assert_eq!(
            starter_role("assets/starter/models/spikes.glb"),
            Some(StarterRole::Hazard)
        );
        assert_eq!(
            starter_role("assets/starter/models/flag.glb"),
            Some(StarterRole::Goal)
        );
        assert_eq!(
            starter_role("assets/starter/models/key.glb"),
            Some(StarterRole::Collectible { key: true })
        );
        assert_eq!(starter_role("assets/starter/models/crate.glb"), None);
        assert_eq!(
            starter_role("assets/models/coin.glb"),
            None,
            "only the library's"
        );
    }

    #[test]
    fn library_models_arrive_as_working_pieces_in_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        for item in [
            "models/spikes.glb",
            "models/coin.glb",
            "models/flag.glb",
            "models/key.glb",
        ] {
            let path = core.add_starter_content(item).unwrap().path;
            let before = core.history.undo_len();
            let n = core.world.len();
            let id = core
                .place_starter_piece(&path, Vec3::new(2.0, 0.0, 0.0), Nest::ROOT)
                .unwrap()
                .unwrap();
            assert_eq!(core.history.undo_len(), before + 1, "{item}: one undo step");
            let w = &core.world;
            let script = w.get::<Script>(id).unwrap().path.clone();
            let trigger = w.get::<Collider>(id).is_some_and(|c| c.is_sensor);
            assert!(trigger, "{item} is a trigger");
            assert!(
                w.children(id).iter().any(|c| !w.children(*c).is_empty()
                    || w.get::<ember_runtime::core::MeshRenderer>(*c).is_some()),
                "{item} wears the model"
            );
            match item {
                "models/spikes.glb" => assert_eq!(script, "scripts/hazard.spk"),
                "models/flag.glb" => {
                    assert_eq!(script, "scripts/goal.spk");
                    assert!(
                        w.find_by_name("Pole").is_none(),
                        "the placeholder pole is gone"
                    );
                }
                "models/key.glb" => assert!(w.name(id).starts_with("Key")),
                _ => assert!(
                    w.find_by_name("Disc").is_none(),
                    "the placeholder disc is gone"
                ),
            }
            core.undo().unwrap();
            assert_eq!(core.world.len(), n, "{item}: undone in one step");
            core.redo().unwrap();
        }
        // A crate is scenery.
        let path = core.add_starter_content("models/crate.glb").unwrap().path;
        assert_eq!(
            core.place_starter_piece(&path, Vec3::ZERO, Nest::ROOT)
                .unwrap(),
            None
        );
    }
}
