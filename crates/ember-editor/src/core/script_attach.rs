//! Attaching a script to an entity, with the tags its template needs.
//!
//! The game templates find each other through tags: hazards hurt, coins are collected
//! by and the follow camera follows "the entity tagged `player`". A beginner who makes
//! the player from a Physics Sphere and attaches the Rolling ball template has a ball that
//! moves but carries no tag, so the lava, the coins and the camera ignore it — silently.
//! Attaching a template that plays the player therefore tags its entity (in the same
//! undo step), the way the Player Character preset already comes tagged. The template is
//! recognised by its first line, so a copy edited below its header comment still counts.

use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::{EntityId, Script, Tags};

use super::{EditorCore, EditorResult, invalid};
use crate::script_templates;

impl EditorCore {
    /// Attaches the script at `path` to `id` (replacing its script; the field overrides
    /// are kept when it is the same script) and adds the tags the script's template needs
    /// (see the module docs). One undo step. Returns the tags added.
    ///
    /// # Errors
    /// An unknown entity or an invalid path.
    pub fn attach_script(&mut self, id: EntityId, path: &str) -> EditorResult<Vec<String>> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if !self.active_world().contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let needs: Vec<String> = self
            .assets
            .read_string(&path)
            .ok()
            .and_then(|source| script_templates::template_of(&source))
            .map(|t| t.tags.iter().map(|t| (*t).to_string()).collect())
            .unwrap_or_default();
        self.edit("Attach script", move |w, _| {
            let mut s = w
                .get::<Script>(id)
                .map(|s| (*s).clone())
                .unwrap_or_default();
            if s.path != path {
                s.path = path;
                s.fields.clear();
            }
            w.insert(id, s).map_err(|e| invalid(e.to_string()))?;
            let mut tags = w.get::<Tags>(id).map(|t| t.0.clone()).unwrap_or_default();
            let added: Vec<String> = needs.into_iter().filter(|t| !tags.contains(t)).collect();
            if !added.is_empty() {
                tags.extend(added.iter().cloned());
                w.insert(id, Tags(tags))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            Ok(added)
        })
    }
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
            core.attach_script(ball, "scripts/ball.spk").unwrap(),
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
            core.attach_script(ball, "scripts/ball.spk").unwrap(),
            ["player"]
        );
        assert!(
            core.attach_script(ball, "scripts/ball.spk")
                .unwrap()
                .is_empty()
        );
        assert!(
            core.attach_script(lava, "scripts/lava.spk")
                .unwrap()
                .is_empty()
        );
        assert!(!core.world.has::<Tags>(lava));
        // A script that is not a template adds nothing; bad input is refused.
        core.write_script("scripts/mine.spk", "fn on_start() {}\n", true)
            .unwrap();
        assert!(
            core.attach_script(lava, "scripts/mine.spk")
                .unwrap()
                .is_empty()
        );
        assert!(
            core.attach_script(EntityId(99_999), "scripts/ball.spk")
                .is_err()
        );
        assert!(core.attach_script(ball, "../outside.spk").is_err());
    }
}
