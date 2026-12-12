//! Putting a model on a player character in one step.
//!
//! A newcomer who has a walking capsule and an animated glTF character wants the
//! character to *be* the player. By hand that is a dozen steps: import the model, parent
//! it, find where its feet are, scale it to the capsule, hide the capsule, find the clip
//! names, write a script that picks a clip from the speed and turns the model. This module
//! does all of it as one undoable edit when a model is dropped onto a character (or
//! `character.set_model` is called):
//!
//! * the model is measured first in a scratch world (its import settings applied), so it
//!   can stand on the collider's feet, centred on the body and scaled to the collider's
//!   height whatever units it was authored in;
//! * it becomes a child tagged [`CHARACTER_MODEL_TAG`], so dropping another model swaps it
//!   instead of piling models up;
//! * the character's own mesh (the capsule) is removed — it was a placeholder look, the
//!   collider stays;
//! * an animated model gets the *Character animation* template with its idle, walk, run,
//!   jump and fall clips picked by name, and starts on the idle clip in the editor too.

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::{
    Animator, CharacterController, Collider, ColliderShape, EntityId, FieldValue, MeshRenderer,
    RigidBody, Script, Tags, Transform, World,
};
use serde_json::{Value, json};

use super::{EditorCore, EditorError, EditorResult, invalid, level};

/// Tag of the model entity a character wears (what the next dropped model replaces).
pub const CHARACTER_MODEL_TAG: &str = "character_model";

/// Where the Character animation script is written (once; an edited copy is kept).
pub const ANIMATION_SCRIPT: &str = "scripts/character_animation.spk";

/// The Starter Content model a new player character wears.
pub const DEFAULT_CHARACTER: &str = "models/character.glb";

/// Height a character is given when its collider says nothing about it (m).
const DEFAULT_HEIGHT: f32 = 2.0;

/// The clips picked for each state of the Character animation script.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipChoice {
    /// Standing still.
    pub idle: Option<String>,
    /// Walking.
    pub walk: Option<String>,
    /// Running.
    pub run: Option<String>,
    /// Going up after a jump.
    pub jump: Option<String>,
    /// Falling.
    pub fall: Option<String>,
}

impl ClipChoice {
    /// Picks clips from a model's clip names by the words they contain
    /// (case-insensitive), preferring the shortest matching name (`Idle` over
    /// `Idle_Long`). A model with clips but nothing called idle stands with its
    /// first clip.
    #[must_use]
    pub fn pick(clips: &[String]) -> Self {
        let find = |words: &[&str]| -> Option<String> {
            clips
                .iter()
                .filter(|c| {
                    let lower = c.to_lowercase();
                    words.iter().any(|w| lower.contains(w))
                })
                .min_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
                .cloned()
        };
        let idle = find(&["idle", "stand", "breath"]).or_else(|| clips.first().cloned());
        Self {
            idle,
            walk: find(&["walk"]),
            run: find(&["run", "sprint", "jog"]),
            jump: find(&["jump"]),
            fall: find(&["fall", "air"]),
        }
    }

    /// How many states have a clip.
    pub fn count(&self) -> usize {
        self.fields().iter().filter(|(_, c)| c.is_some()).count()
    }

    fn fields(&self) -> [(&'static str, &Option<String>); 5] {
        [
            ("idle_clip", &self.idle),
            ("walk_clip", &self.walk),
            ("run_clip", &self.run),
            ("jump_clip", &self.jump),
            ("fall_clip", &self.fall),
        ]
    }
}

/// What [`EditorCore::set_character_model`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct CharacterModel {
    /// The model's root entity (a child of the character).
    pub model: EntityId,
    /// The clips the animation script plays (all `None` for a model without clips).
    pub clips: ClipChoice,
    /// The model's uniform world scale, matching the character's height.
    pub scale: f32,
    /// The animation script attached to the model, if it is animated.
    pub script: Option<String>,
}

impl CharacterModel {
    /// The RPC result: `{model, clips: {idle, walk, run, jump, fall}, scale, script}`.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let clips: serde_json::Map<String, Value> = self
            .clips
            .fields()
            .iter()
            .map(|(k, v)| {
                (
                    k.trim_end_matches("_clip").to_string(),
                    v.as_ref().map_or(Value::Null, |s| json!(s)),
                )
            })
            .collect();
        json!({
            "model": self.model.0,
            "clips": clips,
            "scale": self.scale,
            "script": self.script,
        })
    }
}

/// The character a model dropped onto `id` dresses: `id` itself when it is a character
/// (an entity with a character controller, or a moving rigid body tagged `player`, like a
/// rolling ball), or the character whose current model `id` is part of — dropping a model
/// onto the old one swaps it. Other children of a character (a weapon socket, a camera)
/// are not the character: a model dropped there is imported as usual.
#[must_use]
pub fn character_drop_target(world: &World, id: EntityId) -> Option<EntityId> {
    if is_character(world, id) {
        return Some(id);
    }
    let mut cur = id;
    for _ in 0..256 {
        let parent = world.parent(cur)?;
        if is_model_root(world, cur) {
            return is_character(world, parent).then_some(parent);
        }
        if is_character(world, parent) {
            return None;
        }
        cur = parent;
    }
    None
}

/// The root of a character's model (tagged [`CHARACTER_MODEL_TAG`]).
fn is_model_root(world: &World, id: EntityId) -> bool {
    world
        .get::<Tags>(id)
        .is_some_and(|t| t.0.iter().any(|t| t == CHARACTER_MODEL_TAG))
}

/// An entity with a character controller, or a moving rigid body tagged `player`.
fn is_character(world: &World, id: EntityId) -> bool {
    world.has::<CharacterController>(id)
        || (moving_body(world, id)
            && world
                .get::<Tags>(id)
                .is_some_and(|t| t.0.iter().any(|t| t == "player")))
}

/// A rigid body that moves (not a fixed one: floors and walls are no characters).
fn moving_body(world: &World, id: EntityId) -> bool {
    world
        .get::<RigidBody>(id)
        .is_some_and(|b| b.body_type != ember_runtime::core::BodyType::Fixed)
}

/// The bottom and height of a collider in its entity's local space (`None` for a tilted
/// collider, whose height says nothing about where the feet are).
fn collider_extent(c: &Collider) -> Option<(f32, f32)> {
    let half = match c.shape {
        ColliderShape::Capsule {
            half_height,
            radius,
        } => half_height + radius,
        ColliderShape::Sphere { radius } => radius,
        ColliderShape::Cylinder { half_height, .. } => half_height,
        ColliderShape::Box { half_extents } => half_extents.y,
    };
    // Only upright colliders tell where the feet are.
    let up = c.rotation * Vec3::Y;
    if !(half.is_finite() && half > 0.0 && up.y > 0.99 && c.offset.is_finite()) {
        return None;
    }
    Some((c.offset.y - half, 2.0 * half))
}

/// Is `id` a placeholder look: a childless capsule mesh with nothing else
/// on it (what Create › Physics › Player Character puts under the body)?
fn is_placeholder_look(world: &World, id: EntityId) -> bool {
    use ember_runtime::core::{MeshSource, Primitive};
    world
        .get::<MeshRenderer>(id)
        .is_some_and(|m| m.mesh == MeshSource::Primitive(Primitive::Capsule))
        && world.children(id).is_empty()
        && world.component_kinds(id).is_ok_and(|kinds| {
            kinds
                .iter()
                .all(|k| matches!(k.name(), "name" | "transform" | "parent" | "mesh_renderer"))
        })
}

impl EditorCore {
    /// The bottom and height of character `id` in its own units: from its collider, else
    /// from its own mesh, else from the model it wears (`None` when nothing tells).
    fn character_extent(&mut self, id: EntityId) -> Option<(f32, f32)> {
        if let Some(e) = self
            .world
            .get::<Collider>(id)
            .and_then(|c| collider_extent(&c))
        {
            return Some(e);
        }
        let to_local = self.world.live_global_transform(id).matrix().inverse();
        let mut corners = level::entity_mesh_corners(&self.world, &mut self.level, id);
        if corners.is_empty() {
            for child in self.world.children(id) {
                if is_model_root(&self.world, child) {
                    corners.extend(level::subtree_corners(&self.world, &mut self.level, child));
                }
            }
        }
        let (lo, hi) = corners
            .iter()
            .map(|c| to_local.transform_point3(*c))
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
                (lo.min(p.y), hi.max(p.y))
            });
        (lo.is_finite() && hi.is_finite() && hi - lo > 1e-4).then_some((lo, hi - lo))
    }

    /// Dresses a new player character in the Starter Content humanoid
    /// ([`DEFAULT_CHARACTER`]: idle, walk, run, jump and fall clips, played
    /// from how it moves), copying the model into the project first. What
    /// Create › Physics › Player Character does, so a first game's hero is a
    /// person rather than a capsule.
    ///
    /// # Errors
    /// Those of [`EditorCore::set_character_model`].
    pub fn dress_default_character(&mut self, id: EntityId) -> EditorResult<CharacterModel> {
        let added = self.add_starter_content(DEFAULT_CHARACTER)?;
        self.set_character_model(id, &added.path)
    }

    /// Puts the glTF/GLB `model` on the character `id` (see the module docs). One undo
    /// step. Edit mode only.
    ///
    /// # Errors
    /// While playing; unknown entity; an entity that is not a character (no character
    /// controller, nor a moving rigid body tagged `player`); a path that is not a readable
    /// model.
    pub fn set_character_model(
        &mut self,
        id: EntityId,
        model: &str,
    ) -> EditorResult<CharacterModel> {
        if self.play.is_some() {
            return Err(EditorError::State(
                "stop the game first: a character's model is set in edit mode".into(),
            ));
        }
        if !self.world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        if !is_character(&self.world, id) {
            return Err(invalid(format!(
                "`{}` is not a character: drop the model onto an entity with a Character Controller (Create > Physics > Player Character), or onto a moving rigid body tagged `player` (a rolling ball)",
                self.world.name(id)
            )));
        }
        if !super::import::is_model_path(model) {
            return Err(invalid(format!("`{model}` is not a .glb or .gltf model")));
        }
        let plan = self.model_import_plan(model)?;

        // Measure the model as it will be placed (import settings applied).
        let mut scratch = World::new();
        let probe = plan.instantiate(&mut scratch, Some(Transform::IDENTITY));
        scratch.update_global_transforms();
        let corners = level::subtree_corners(&scratch, &mut self.level, probe);
        let (lo, hi) = corners.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(lo, hi), p| (lo.min(*p), hi.max(*p)),
        );
        // Where the feet are and how tall the character is, in its own units.
        let (feet, height) = self.character_extent(id).unwrap_or((0.0, DEFAULT_HEIGHT));
        // The character may be scaled, even unevenly (a player stretched to 1 x 2 x 1):
        // the model gets a uniform world scale and its local transform undoes the
        // character's scale, so it keeps its proportions.
        let (world_scale, _, _) = self
            .world
            .live_global_transform(id)
            .matrix()
            .to_scale_rotation_translation();
        let parent_scale = if world_scale.is_finite() && world_scale.min_element() > 1e-6 {
            world_scale
        } else {
            Vec3::ONE
        };
        let measured = lo.is_finite() && hi.is_finite() && hi.y - lo.y > 1e-4;
        let scale = if measured {
            (height * parent_scale.y / (hi.y - lo.y)).clamp(1e-3, 1e3)
        } else {
            parent_scale.y
        };
        let translation = if measured {
            let centre = (lo + hi) * 0.5;
            Vec3::new(-centre.x * scale, -lo.y * scale, -centre.z * scale) / parent_scale
                + Vec3::new(0.0, feet, 0.0)
        } else {
            Vec3::new(0.0, feet, 0.0)
        };
        let placement = Transform {
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::splat(scale) / parent_scale,
        };

        let clips = ClipChoice::pick(&plan.layout.animations);
        let animated = !plan.layout.animations.is_empty();
        if animated && !self.assets.exists(ANIMATION_SCRIPT) {
            self.write_script(
                ANIMATION_SCRIPT,
                crate::script_templates::source("Character animation"),
                false,
            )?;
        }
        let script = animated.then(|| ANIMATION_SCRIPT.to_string());
        let label = format!("Set character model {}", plan.name);
        let model_root = self.edit(&label, |w, _| {
            for child in w.children(id) {
                if is_model_root(w, child) {
                    w.despawn(child).map_err(|e| invalid(e.to_string()))?;
                }
            }
            let root = plan.instantiate(w, Some(placement));
            w.set_parent(root, Some(id))
                .map_err(|e| invalid(e.to_string()))?;
            w.insert(root, Tags(vec![CHARACTER_MODEL_TAG.to_string()]))
                .map_err(|e| invalid(e.to_string()))?;
            if let Some(path) = &script {
                if let Some(idle) = &clips.idle
                    && let Some(mut a) = w.get_mut::<Animator>(root)
                {
                    a.autoplay = idle.clone();
                    a.looping = true;
                }
                let mut s = Script::new(path.clone());
                for (field, clip) in clips.fields() {
                    s.fields.insert(
                        field.to_string(),
                        FieldValue::Str(clip.clone().unwrap_or_default()),
                    );
                }
                w.insert(root, s).map_err(|e| invalid(e.to_string()))?;
            }
            // The placeholder look goes (on the body itself, or the capsule
            // child the Player Character preset makes); the collider stays.
            let _ = w.remove::<MeshRenderer>(id);
            for child in w.children(id) {
                if is_placeholder_look(w, child) {
                    w.despawn(child).map_err(|e| invalid(e.to_string()))?;
                }
            }
            Ok(root)
        })?;
        self.log.info(
            "editor",
            format!(
                "{} now wears {}{}",
                self.world.name(id),
                plan.path,
                if animated {
                    " (animated by scripts/character_animation.spk)"
                } else {
                    ""
                }
            ),
        );
        Ok(CharacterModel {
            model: model_root,
            clips,
            scale,
            script,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn clips_are_picked_by_name() {
        let c = ClipChoice::pick(&names(&[
            "Armature|Idle_Long",
            "Armature|Idle",
            "Armature|Walk",
            "Armature|Run",
            "Armature|Jump",
            "Armature|Falling",
            "Wave",
        ]));
        assert_eq!(c.idle.as_deref(), Some("Armature|Idle"));
        assert_eq!(c.walk.as_deref(), Some("Armature|Walk"));
        assert_eq!(c.run.as_deref(), Some("Armature|Run"));
        assert_eq!(c.jump.as_deref(), Some("Armature|Jump"));
        assert_eq!(c.fall.as_deref(), Some("Armature|Falling"));
        // No idle: stand with the first clip; missing states stay empty.
        let c = ClipChoice::pick(&names(&["wave", "dance"]));
        assert_eq!(c.idle.as_deref(), Some("wave"));
        assert_eq!(c.walk, None);
        assert_eq!(ClipChoice::pick(&[]), ClipChoice::default());
        // Sprint and jog count as running.
        assert_eq!(
            ClipChoice::pick(&names(&["Sprint"])).run.as_deref(),
            Some("Sprint")
        );
    }

    #[test]
    fn collider_extents() {
        let capsule = Collider {
            shape: ColliderShape::Capsule {
                half_height: 0.5,
                radius: 0.5,
            },
            ..Collider::default()
        };
        assert_eq!(collider_extent(&capsule), Some((-1.0, 2.0)));
        let ball = Collider {
            shape: ColliderShape::Sphere { radius: 0.5 },
            offset: Vec3::new(0.0, 0.2, 0.0),
            ..Collider::default()
        };
        let (bottom, h) = collider_extent(&ball).unwrap();
        assert!((bottom + 0.3).abs() < 1e-6 && (h - 1.0).abs() < 1e-6);
        let lying = Collider {
            rotation: Quat::from_rotation_z(1.2),
            ..capsule
        };
        assert_eq!(
            collider_extent(&lying),
            None,
            "a lying capsule says nothing"
        );
    }

    #[test]
    fn models_dress_the_character_or_its_current_model_only() {
        let mut w = World::new();
        let player = w.spawn_named("Player");
        w.insert(player, CharacterController::default()).unwrap();
        let model = w.spawn_named("hero.glb");
        w.insert(model, Tags(vec![CHARACTER_MODEL_TAG.into()]))
            .unwrap();
        w.set_parent(model, Some(player)).unwrap();
        let bone = w.spawn_named("Hips");
        w.set_parent(bone, Some(model)).unwrap();
        assert_eq!(character_drop_target(&w, bone), Some(player));
        assert_eq!(character_drop_target(&w, model), Some(player));
        assert_eq!(character_drop_target(&w, player), Some(player));
        // A weapon socket or a camera under the player is not the player.
        let socket = w.spawn_named("Hand socket");
        w.set_parent(socket, Some(player)).unwrap();
        let sword = w.spawn_named("Sword");
        w.set_parent(sword, Some(socket)).unwrap();
        assert_eq!(character_drop_target(&w, socket), None);
        assert_eq!(character_drop_target(&w, sword), None);
        // Bodies: a tagged ball is a character, an untagged crate or a fixed floor is not.
        let crate_ = w.spawn_named("Crate");
        w.insert(crate_, RigidBody::default()).unwrap();
        assert_eq!(
            character_drop_target(&w, crate_),
            None,
            "a body without the tag"
        );
        w.insert(crate_, Tags(vec!["player".into()])).unwrap();
        assert_eq!(
            character_drop_target(&w, crate_),
            Some(crate_),
            "a tagged ball"
        );
        w.get_mut::<RigidBody>(crate_).unwrap().body_type = ember_runtime::core::BodyType::Fixed;
        assert_eq!(character_drop_target(&w, crate_), None, "a fixed body");
    }

    fn tagged(w: &World, id: EntityId) -> bool {
        w.get::<Tags>(id)
            .is_some_and(|t| t.0.iter().any(|t| t == CHARACTER_MODEL_TAG))
    }

    /// The clip the base layer mostly plays.
    fn playing(core: &EditorCore, id: EntityId) -> Option<String> {
        let state = &core.play.as_ref()?.sim.state;
        let snap = ember_runtime::animation::snapshot(state, id)?;
        snap.layers
            .first()?
            .clips
            .iter()
            .max_by(|a, b| a.weight.total_cmp(&b.weight))
            .map(|c| c.clip.clone())
    }

    /// A Player Character (what Create > Physics > Player Character makes) with the
    /// Player controller, feet on the floor.
    fn player(core: &mut EditorCore) -> EntityId {
        core.write_script(
            "scripts/player.spk",
            crate::script_templates::source("Player controller"),
            true,
        )
        .unwrap();
        core.edit("Player", |w, _| {
            let p = w.spawn_named("Player");
            w.insert(p, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
                .unwrap();
            w.insert(
                p,
                RigidBody {
                    body_type: ember_runtime::core::BodyType::KinematicPosition,
                    ..RigidBody::default()
                },
            )
            .unwrap();
            w.insert(
                p,
                Collider {
                    shape: ColliderShape::Capsule {
                        half_height: 0.5,
                        radius: 0.5,
                    },
                    ..Collider::default()
                },
            )
            .unwrap();
            w.insert(p, CharacterController::default()).unwrap();
            w.insert(p, Tags(vec!["player".into()])).unwrap();
            w.insert(
                p,
                MeshRenderer::primitive(
                    ember_runtime::core::Primitive::Capsule,
                    ember_runtime::core::Material::default(),
                ),
            )
            .unwrap();
            w.insert(p, Script::new("scripts/player.spk")).unwrap();
            Ok(p)
        })
        .unwrap()
    }

    /// New player characters wear the Starter Content humanoid, with every
    /// clip the animation script needs, and it walks when the player does.
    #[test]
    fn the_default_character_is_a_walking_humanoid() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let p = player(&mut core);
        let dressed = core.dress_default_character(p).unwrap();
        assert!(core.assets.exists("assets/starter/models/character.glb"));
        let c = &dressed.clips;
        assert_eq!(
            (c.idle.as_deref(), c.walk.as_deref(), c.run.as_deref()),
            (Some("Idle"), Some("Walk"), Some("Run"))
        );
        assert_eq!(
            (c.jump.as_deref(), c.fall.as_deref()),
            (Some("Jump"), Some("Fall"))
        );
        assert_eq!(dressed.script.as_deref(), Some(ANIMATION_SCRIPT));
        // It walks when the player walks.
        core.start_play().unwrap();
        core.step(30, 1.0 / 60.0).unwrap();
        core.play
            .as_mut()
            .unwrap()
            .sim
            .state
            .input
            .press_key(ember_runtime::core::input::Key::W);
        core.step(40, 1.0 / 60.0).unwrap();
        let playing = playing(&core, dressed.model);
        assert!(
            matches!(playing.as_deref(), Some("Walk" | "Run")),
            "{playing:?}"
        );
    }

    #[test]
    fn a_model_on_the_player_stands_on_its_feet_and_animates_from_its_movement() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
        core.write_asset_bytes("assets/models/arm.glb", &glb)
            .unwrap();
        let p = player(&mut core);
        let undo_depth = core.history.undo_label().map(str::to_string);

        let r = core
            .set_character_model(p, "assets/models/arm.glb")
            .unwrap();
        // The sample's clips are wave, bend and walk: no idle, so it stands waving.
        assert_eq!(r.clips.idle.as_deref(), Some("wave"));
        assert_eq!(r.clips.walk.as_deref(), Some("walk"));
        assert_eq!(r.clips.count(), 2);
        assert_eq!(r.script.as_deref(), Some(ANIMATION_SCRIPT));
        assert!(
            core.assets.exists(ANIMATION_SCRIPT),
            "the script is written"
        );
        // The model is the player's look: its child, tagged, standing on the capsule's
        // feet (y 0) and as tall as the capsule (2 m); the capsule mesh is gone.
        assert_eq!(core.world.parent(r.model), Some(p));
        assert!(tagged(&core.world, r.model));
        assert!(!core.world.has::<MeshRenderer>(p));
        assert!(core.world.has::<Animator>(r.model));
        let (min, max) = level::subtree_corners(&core.world, &mut core.level, r.model)
            .into_iter()
            .fold(
                (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
                |(lo, hi), c| (lo.min(c), hi.max(c)),
            );
        assert!(min.y.abs() < 0.05, "feet at {min}");
        assert!(
            (max.y - min.y - 2.0).abs() < 0.05,
            "height {}",
            max.y - min.y
        );
        let script = core
            .world
            .get::<Script>(r.model)
            .map(|s| (*s).clone())
            .unwrap();
        assert_eq!(script.path, ANIMATION_SCRIPT);
        assert_eq!(
            script.fields.get("idle_clip"),
            Some(&FieldValue::Str("wave".into()))
        );
        assert_eq!(
            script.fields.get("jump_clip"),
            Some(&FieldValue::Str(String::new()))
        );

        // Again: the old model is replaced, not stacked.
        let again = core
            .set_character_model(p, "assets/models/arm.glb")
            .unwrap();
        assert!(!core.world.contains(r.model));
        let models: Vec<EntityId> = core
            .world
            .children(p)
            .into_iter()
            .filter(|c| tagged(&core.world, *c))
            .collect();
        assert_eq!(models, vec![again.model]);

        // Play: it waves standing still and walks when the player walks.
        core.start_play().unwrap();
        core.step(20, 1.0 / 60.0).unwrap();
        assert_eq!(playing(&core, again.model).as_deref(), Some("wave"));
        core.play
            .as_mut()
            .unwrap()
            .sim
            .state
            .input
            .press_key(ember_runtime::core::input::Key::Right);
        core.step(30, 1.0 / 60.0).unwrap();
        assert_eq!(playing(&core, again.model).as_deref(), Some("walk"));
        let errors: Vec<_> = core
            .log
            .entries()
            .filter(|e| e.level == ember_runtime::LogLevel::Error)
            .map(|e| e.message.clone())
            .collect();
        assert!(errors.is_empty(), "{errors:#?}");
        core.stop_play();

        // One undo step each: undoing both brings the capsule back.
        core.undo().unwrap();
        core.undo().unwrap();
        assert!(core.world.has::<MeshRenderer>(p));
        assert!(core.world.children(p).is_empty());
        assert_eq!(core.history.undo_label().map(str::to_string), undo_depth);

        // What it refuses.
        assert!(
            core.set_character_model(p, "assets/models/none.glb")
                .is_err()
        );
        assert!(core.set_character_model(p, "../outside.glb").is_err());
        let floor = core.world.find_by_name("Floor").unwrap();
        assert!(
            core.set_character_model(floor, "assets/models/arm.glb")
                .is_err()
        );
        // A moving body is a character only when tagged `player` (as in the editor's
        // drop): a crate is refused.
        let crate_ = core
            .edit("Crate", |w, _| {
                let c = w.spawn_named("Crate");
                w.insert(c, Transform::default()).unwrap();
                w.insert(c, RigidBody::default()).unwrap();
                Ok(c)
            })
            .unwrap();
        let err = core
            .set_character_model(crate_, "assets/models/arm.glb")
            .unwrap_err();
        assert!(err.to_string().contains("tagged `player`"), "{err}");
        core.start_play().unwrap();
        assert!(
            core.set_character_model(p, "assets/models/arm.glb")
                .is_err()
        );
    }

    /// The model's world-space bounds.
    fn bounds(core: &mut EditorCore, id: EntityId) -> (Vec3, Vec3) {
        level::subtree_corners(&core.world, &mut core.level, id)
            .into_iter()
            .fold(
                (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
                |(lo, hi), c| (lo.min(c), hi.max(c)),
            )
    }

    #[test]
    fn a_stretched_character_keeps_its_model_in_proportion() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
        core.write_asset_bytes("assets/models/arm.glb", &glb)
            .unwrap();
        // The unscaled reference.
        let plain = player(&mut core);
        let r = core
            .set_character_model(plain, "assets/models/arm.glb")
            .unwrap();
        let (lo, hi) = bounds(&mut core, r.model);
        let plain_size = hi - lo;
        // Stretched to 1 x 2 x 1 at y 2: its capsule runs from 0 to 4 m.
        let tall = player(&mut core);
        core.edit("Stretch", |w, _| {
            let mut t = w.get_mut::<Transform>(tall).unwrap();
            t.translation = Vec3::new(5.0, 2.0, 0.0);
            t.scale = Vec3::new(1.0, 2.0, 1.0);
            Ok(())
        })
        .unwrap();
        let r = core
            .set_character_model(tall, "assets/models/arm.glb")
            .unwrap();
        let (s, _, _) = core
            .world
            .live_global_transform(r.model)
            .matrix()
            .to_scale_rotation_translation();
        assert!(
            (s.x - s.y).abs() < 1e-3 && (s.z - s.y).abs() < 1e-3,
            "uniform world scale, not {s}"
        );
        assert!((s.y - r.scale).abs() < 1e-3, "{s} vs {}", r.scale);
        let (lo, hi) = bounds(&mut core, r.model);
        assert!(lo.y.abs() < 0.05, "feet at {lo}");
        assert!((hi.y - lo.y - 4.0).abs() < 0.05, "height {}", hi.y - lo.y);
        // Twice as tall, twice as wide: the same proportions.
        let size = hi - lo;
        assert!(
            (size.x / size.y - plain_size.x / plain_size.y).abs() < 0.01,
            "{size} vs {plain_size}"
        );
        assert!(
            (((lo.x + hi.x) * 0.5) - 5.0).abs() < 0.05,
            "centred on the body"
        );
    }

    #[test]
    fn without_a_collider_the_model_stands_on_the_mesh() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
        core.write_asset_bytes("assets/models/arm.glb", &glb)
            .unwrap();
        // A ball tagged `player` with a sphere mesh (0.5 m radius) at y 3, no collider.
        let ball = core
            .edit("Ball", |w, _| {
                let b = w.spawn_named("Ball");
                w.insert(b, Transform::from_translation(Vec3::new(0.0, 3.0, 0.0)))
                    .unwrap();
                w.insert(b, RigidBody::default()).unwrap();
                w.insert(b, Tags(vec!["player".into()])).unwrap();
                w.insert(
                    b,
                    MeshRenderer::primitive(
                        ember_runtime::core::Primitive::Sphere,
                        ember_runtime::core::Material::default(),
                    ),
                )
                .unwrap();
                Ok(b)
            })
            .unwrap();
        let r = core
            .set_character_model(ball, "assets/models/arm.glb")
            .unwrap();
        let (lo, hi) = bounds(&mut core, r.model);
        assert!((lo.y - 2.5).abs() < 0.05, "feet at {lo}");
        assert!((hi.y - lo.y - 1.0).abs() < 0.05, "height {}", hi.y - lo.y);
        // Again: the mesh is gone, the old model tells where the feet are.
        let r = core
            .set_character_model(ball, "assets/models/arm.glb")
            .unwrap();
        let (lo, hi) = bounds(&mut core, r.model);
        assert!((lo.y - 2.5).abs() < 0.05, "feet at {lo}");
        assert!((hi.y - lo.y - 1.0).abs() < 0.05, "height {}", hi.y - lo.y);
    }

    #[test]
    fn a_model_on_a_rolling_ball_stays_upright_and_faces_where_it_rolls() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/roll.scene.ron", "Roll").unwrap();
        let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
        core.write_asset_bytes("assets/models/arm.glb", &glb)
            .unwrap();
        // Rolls along +X, spinning about -Z (half a turn in the second played).
        core.write_script(
            "scripts/roll.spk",
            "fn on_update(dt: float) {\n    self.velocity = vec3(3, 0, 0)\n    self.angular_velocity = vec3(0, 0, -3)\n}\n",
            true,
        )
        .unwrap();
        let ball = core
            .edit("Ball", |w, _| {
                let b = w.spawn_named("Ball");
                w.insert(b, Transform::from_translation(Vec3::new(0.0, 3.0, 0.0)))
                    .unwrap();
                w.insert(
                    b,
                    RigidBody {
                        gravity_scale: 0.0,
                        ..RigidBody::default()
                    },
                )
                .unwrap();
                w.insert(
                    b,
                    Collider {
                        shape: ColliderShape::Sphere { radius: 0.5 },
                        ..Collider::default()
                    },
                )
                .unwrap();
                w.insert(b, Tags(vec!["player".into()])).unwrap();
                w.insert(b, Script::new("scripts/roll.spk")).unwrap();
                Ok(b)
            })
            .unwrap();
        let model = core
            .set_character_model(ball, "assets/models/arm.glb")
            .unwrap()
            .model;
        let pose = |core: &EditorCore| {
            let w = core.active_world();
            let (_, rotation, at) = w.global_transform(model).0.to_scale_rotation_translation();
            (rotation, at - w.global_transform(ball).translation())
        };
        let (rest, offset) = pose(&core);
        core.start_play().unwrap();
        core.step(60, 1.0 / 60.0).unwrap();
        let spin = core
            .active_world()
            .global_transform(ball)
            .0
            .to_scale_rotation_translation()
            .1;
        assert!(
            (spin * Vec3::Y).y < -0.9,
            "the ball rolled: its up is {} at {}",
            spin * Vec3::Y,
            core.active_world().global_transform(ball).translation()
        );
        let (rotation, now) = pose(&core);
        let turn = rotation * rest.inverse();
        assert!(
            (turn * Vec3::Y).dot(Vec3::Y) > 0.99,
            "the model stands up: {}",
            turn * Vec3::Y
        );
        assert!(
            (turn * Vec3::Z).dot(Vec3::X) > 0.95,
            "it faces where it rolls: {}",
            turn * Vec3::Z
        );
        assert!(
            (now - offset).length() < 0.05,
            "it keeps its place under the ball: {now} vs {offset}"
        );
    }
}
