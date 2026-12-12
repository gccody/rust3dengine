//! Attaching a script to an entity, with the tags its template needs.
//!
//! The game templates find each other through tags: hazards hurt, coins are collected
//! by and the follow camera follows "the entity tagged `player`". A beginner who makes
//! the player from a Physics Sphere and attaches the Rolling ball template has a ball that
//! moves but carries no tag, so the lava, the coins and the camera ignore it — silently.
//! Attaching a template that plays the player therefore tags its entity (in the same
//! undo step), the way the Player Character preset already comes tagged. The template is
//! recognised by its first line, so a copy edited below its header comment still counts.
//!
//! A template that moves its entity (a moving platform, a spinner, a door, an enemy)
//! needs a kinematic body when the entity is physical: a Static body is meant to stay
//! where it is (see [`super::static_movers`]). Attaching such a template to an entity
//! with a rigid body or a collider therefore makes its body the type the template needs
//! ([`script_templates::ScriptTemplate::body`]), in the same undo step, and says so.

use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::{BodyType, Collider, EntityId, RigidBody, Script, ScriptEntry, Tags};

use super::{EditorCore, EditorResult, invalid};
use crate::script_templates;

/// What attaching a script changed besides the script itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AttachOutcome {
    /// Tags added because the script's template needs them (`"player"`).
    pub tags_added: Vec<String>,
    /// The rigid body type set because the script's template moves its entity:
    /// `(before, after)`, `before` being `None` when the entity had a collider but no
    /// body.
    pub body_changed: Option<(Option<BodyType>, BodyType)>,
}

impl AttachOutcome {
    /// The status-bar message for attaching `path` to the entity called `name`.
    pub fn message(&self, path: &str, name: &str) -> String {
        let mut msg = format!("Attached {path} to {name}");
        if !self.tags_added.is_empty() {
            msg.push_str(&format!(
                ", tagged it {} (hazards, pickups and the follow camera find the player by its tag)",
                self.tags_added
                    .iter()
                    .map(|t| format!("\"{t}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        match self.body_changed {
            Some((Some(before), after)) => msg.push_str(&format!(
                " and changed its Rigid Body from {} to {}, because the script moves it (Undo restores it)",
                body_label(before),
                body_label(after)
            )),
            Some((None, after)) => msg.push_str(&format!(
                " and gave it a {} Rigid Body (it had none), because the script moves it (Undo removes it)",
                body_label(after)
            )),
            None => {}
        }
        msg
    }
}

/// The inspector's name of a body type.
pub fn body_label(b: BodyType) -> &'static str {
    match b {
        BodyType::Dynamic => "Dynamic",
        BodyType::Fixed => "Static",
        BodyType::KinematicPosition => "Kinematic",
        BodyType::KinematicVelocity => "Kinematic Velocity",
    }
}

/// The scene-file name of a body type (`"kinematic_position"`), as RPC reports it.
pub fn body_name(b: BodyType) -> &'static str {
    match b {
        BodyType::Dynamic => "dynamic",
        BodyType::Fixed => "fixed",
        BodyType::KinematicPosition => "kinematic_position",
        BodyType::KinematicVelocity => "kinematic_velocity",
    }
}

impl EditorCore {
    /// Attaches the script at `path` to `id` (replacing its script; the field overrides
    /// are kept when it is the same script), adds the tags the script's template needs
    /// and gives a physical entity the body type the template needs (see the module
    /// docs). One undo step.
    ///
    /// # Errors
    /// An unknown entity or an invalid path.
    pub fn attach_script(&mut self, id: EntityId, path: &str) -> EditorResult<AttachOutcome> {
        self.attach(id, path, AttachMode::Replace)
            .map(|(_, out)| out)
    }

    /// Attaches a script the way [`EditorCore::attach_script`] does, either
    /// in place of the entity's first script or added to the end of its
    /// list. Returns the script's position and what else changed.
    pub(super) fn attach(
        &mut self,
        id: EntityId,
        path: &str,
        mode: AttachMode,
    ) -> EditorResult<(usize, AttachOutcome)> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let template = self
            .assets
            .read_string(&path)
            .ok()
            .and_then(|source| script_templates::template_of(&source));
        // A key picked up with the Collectible template is not a coin: tagged
        // `coin`, Game rules would score it and a Goal would wait for it.
        let is_key = script_templates::words(&self.active_world().name(id))
            .iter()
            .any(|w| w == "key" || w == "keys");
        let needs: Vec<String> = template
            .map(|t| {
                t.tags
                    .iter()
                    .filter(|tag| !(is_key && **tag == "coin"))
                    .map(|t| (*t).to_string())
                    .collect()
            })
            .unwrap_or_default();
        let body = template.and_then(|t| t.body);
        let label = match mode {
            AttachMode::Replace => "Attach script".to_string(),
            AttachMode::Add => format!("Add Script {}", path.rsplit('/').next().unwrap_or(&path)),
        };
        self.edit(&label, move |w, _| {
            let mut s = w
                .get::<Script>(id)
                .map(|s| (*s).clone())
                .unwrap_or_default();
            let index = match mode {
                // An empty script component (added from Add Component, no
                // file picked yet) takes the script in its first place.
                AttachMode::Add if !(s.path.is_empty() && s.more.is_empty()) => {
                    if s.len() >= super::script_list::MAX_SCRIPTS_PER_ENTITY {
                        return Err(invalid(format!(
                            "an entity runs at most {} scripts",
                            super::script_list::MAX_SCRIPTS_PER_ENTITY
                        )));
                    }
                    s.push(ScriptEntry::new(&path));
                    s.len() - 1
                }
                _ => {
                    if s.path != path {
                        s.path = path;
                        s.fields.clear();
                    }
                    0
                }
            };
            w.insert(id, s).map_err(|e| invalid(e.to_string()))?;
            let mut tags = w.get::<Tags>(id).map(|t| t.0.clone()).unwrap_or_default();
            let added: Vec<String> = needs.into_iter().filter(|t| !tags.contains(t)).collect();
            if !added.is_empty() {
                tags.extend(added.iter().cloned());
                w.insert(id, Tags(tags))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            let mut body_changed = None;
            if let Some(want) = body {
                let current = w.get::<RigidBody>(id).map(|b| *b);
                match current {
                    Some(rb) if rb.body_type != want => {
                        w.insert(
                            id,
                            RigidBody {
                                body_type: want,
                                ..rb
                            },
                        )
                        .map_err(|e| invalid(e.to_string()))?;
                        body_changed = Some((Some(rb.body_type), want));
                    }
                    // A collider without a body of its own (or an ancestor's) is static
                    // scenery: give it the body.
                    None if w.has::<Collider>(id) && !super::static_movers::body_above(w, id) => {
                        w.insert(
                            id,
                            RigidBody {
                                body_type: want,
                                ..RigidBody::default()
                            },
                        )
                        .map_err(|e| invalid(e.to_string()))?;
                        body_changed = Some((None, want));
                    }
                    _ => {}
                }
            }
            Ok((
                index,
                AttachOutcome {
                    tags_added: added,
                    body_changed,
                },
            ))
        })
    }
}

/// Where [`EditorCore::attach`] puts the script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AttachMode {
    /// In place of the entity's first script.
    Replace,
    /// At the end of the entity's script list.
    Add,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_templates_tag_their_entity_when_attached() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script(
            "scripts/ball.spk",
            script_templates::source("Rolling ball"),
            true,
        )
        .unwrap();
        core.write_script("scripts/lava.spk", script_templates::source("Hazard"), true)
            .unwrap();
        let (ball, lava) = core
            .edit("Make", |w, _| {
                let b = w.spawn_named("Ball");
                w.insert(b, Tags(vec!["round".into()]))
                    .map_err(|e| invalid(e.to_string()))?;
                Ok((b, w.spawn_named("Lava")))
            })
            .unwrap();
        assert_eq!(
            core.attach_script(ball, "scripts/ball.spk")
                .unwrap()
                .tags_added,
            ["player"]
        );
        let tags = core.world.get::<Tags>(ball).map(|t| t.0.clone()).unwrap();
        assert_eq!(tags, ["round", "player"], "existing tags are kept");
        assert_eq!(
            core.world.get::<Script>(ball).map(|s| s.path.clone()),
            Some("scripts/ball.spk".into())
        );
        // One undo step takes the script and the tag away together.
        core.undo().unwrap();
        assert!(!core.world.has::<Script>(ball));
        assert_eq!(
            core.world.get::<Tags>(ball).map(|t| t.0.clone()),
            Some(vec!["round".to_string()])
        );
        // Again, twice: the second time there is nothing to add. A hazard needs no tag.
        assert_eq!(
            core.attach_script(ball, "scripts/ball.spk")
                .unwrap()
                .tags_added,
            ["player"]
        );
        assert!(
            core.attach_script(ball, "scripts/ball.spk")
                .unwrap()
                .tags_added
                .is_empty()
        );
        assert!(
            core.attach_script(lava, "scripts/lava.spk")
                .unwrap()
                .tags_added
                .is_empty()
        );
        assert!(!core.world.has::<Tags>(lava));
        // A script that is not a template adds nothing; bad input is refused.
        core.write_script("scripts/mine.spk", "fn on_start() {}\n", true)
            .unwrap();
        assert!(
            core.attach_script(lava, "scripts/mine.spk")
                .unwrap()
                .tags_added
                .is_empty()
        );
        assert!(
            core.attach_script(EntityId(99_999), "scripts/ball.spk")
                .is_err()
        );
        assert!(core.attach_script(ball, "../outside.spk").is_err());
    }

    #[test]
    fn a_collectible_key_is_not_counted_as_a_coin() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script(
            "scripts/pickup.spk",
            script_templates::source("Collectible"),
            true,
        )
        .unwrap();
        let coin = core.create_entity("Gold Coin", None, None).unwrap();
        let key = core.create_entity("Red Key", None, None).unwrap();
        assert_eq!(
            core.attach_script(coin, "scripts/pickup.spk")
                .unwrap()
                .tags_added,
            ["coin"]
        );
        assert!(
            core.attach_script(key, "scripts/pickup.spk")
                .unwrap()
                .tags_added
                .is_empty()
        );
    }

    #[test]
    fn moving_templates_make_a_physical_entity_kinematic_in_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script(
            "scripts/mover.spk",
            script_templates::source("Moving platform"),
            true,
        )
        .unwrap();
        let (mover, slab, decor, crate_) = core
            .edit("Make", |w, _| {
                let m = w.spawn_named("Mover");
                w.insert(
                    m,
                    RigidBody {
                        body_type: BodyType::Fixed,
                        gravity_scale: 0.5,
                        ..RigidBody::default()
                    },
                )
                .map_err(|e| invalid(e.to_string()))?;
                w.insert(m, Collider::default())
                    .map_err(|e| invalid(e.to_string()))?;
                let s = w.spawn_named("Slab");
                w.insert(s, Collider::default())
                    .map_err(|e| invalid(e.to_string()))?;
                let d = w.spawn_named("Decor");
                let c = w.spawn_named("Crate");
                w.insert(c, RigidBody::default())
                    .map_err(|e| invalid(e.to_string()))?;
                Ok((m, s, d, c))
            })
            .unwrap();
        let out = core.attach_script(mover, "scripts/mover.spk").unwrap();
        assert_eq!(
            out.body_changed,
            Some((Some(BodyType::Fixed), BodyType::KinematicPosition))
        );
        let rb = *core.world.get::<RigidBody>(mover).unwrap();
        assert_eq!(rb.body_type, BodyType::KinematicPosition);
        assert_eq!(rb.gravity_scale, 0.5, "the other settings are kept");
        assert!(
            out.message("scripts/mover.spk", "Mover")
                .contains("from Static to Kinematic")
        );
        // One undo step restores the Static body and takes the script away.
        core.undo().unwrap();
        assert_eq!(
            core.world.get::<RigidBody>(mover).unwrap().body_type,
            BodyType::Fixed
        );
        assert!(!core.world.has::<Script>(mover));
        // A collider without a body gets one; an entity without physics is left alone; a
        // Dynamic crate becomes kinematic too (a script and the solver would fight).
        let out = core.attach_script(slab, "scripts/mover.spk").unwrap();
        assert_eq!(out.body_changed, Some((None, BodyType::KinematicPosition)));
        let msg = out.message("p", "Slab");
        assert!(
            msg.contains("gave it a Kinematic Rigid Body (it had none)")
                && !msg.contains("from no"),
            "{msg}"
        );
        let out = core.attach_script(decor, "scripts/mover.spk").unwrap();
        assert_eq!(out.body_changed, None);
        assert!(!core.world.has::<RigidBody>(decor));
        let out = core.attach_script(crate_, "scripts/mover.spk").unwrap();
        assert_eq!(
            out.body_changed,
            Some((Some(BodyType::Dynamic), BodyType::KinematicPosition))
        );
        // Attaching again changes nothing more.
        let out = core.attach_script(crate_, "scripts/mover.spk").unwrap();
        assert_eq!(out, AttachOutcome::default());
    }
}
