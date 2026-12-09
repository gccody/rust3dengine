//! Editing input actions: the project's action map (`input.ron`, the
//! defaults every player starts with) and, in play mode, the running
//! game's bindings (what a controls menu changes).
//!
//! The project file is edited through [`ActionMap`], so every change is
//! validated exactly as the game validates it when loading (names, binding
//! kinds, thresholds, contexts, interactions); an invalid change is
//! rejected and the file stays as it was. The file is rewritten in the
//! engine's canonical RON form, which drops hand-written comments. A
//! running game picks the change up through hot reload, keeping the
//! player's runtime rebinding on top.

use ember_runtime::core::actions::{ActionDef, ActionMap, Binding, ContextDef};
use ember_runtime::core::assets::AssetSource;

use super::{EditorCore, EditorError, EditorResult, invalid};

impl EditorCore {
    /// Project path of the action map (`simulation.input_actions` of the
    /// manifest).
    pub fn input_actions_path(&self) -> String {
        self.manifest.simulation.input_actions.clone()
    }

    /// The project's action map as saved (empty when the file does not
    /// exist yet). A malformed file is an error naming its line and column.
    pub fn input_action_map(&self) -> EditorResult<ActionMap> {
        let path = self.input_actions_path();
        if !self.assets.exists(&path) {
            return Ok(ActionMap::new());
        }
        let text = self
            .assets
            .read_string(&path)
            .map_err(|e| EditorError::Io(e.to_string()))?;
        ActionMap::from_ron(&text).map_err(|e| invalid(format!("{path}: {e}")))
    }

    /// Writes the project's action map (atomically).
    pub fn write_input_action_map(&mut self, map: &ActionMap) -> EditorResult<()> {
        let text = map.to_ron().map_err(|e| invalid(e.to_string()))?;
        let path = self.input_actions_path();
        self.write_asset_text(&path, &format!("{text}\n"))
    }

    /// Adds or replaces an action of the project's map.
    pub fn set_input_action(&mut self, name: &str, def: ActionDef) -> EditorResult<()> {
        let mut map = self.input_action_map()?;
        map.insert(name, def).map_err(|e| invalid(e.to_string()))?;
        self.write_input_action_map(&map)
    }

    /// Removes an action from the project's map; returns whether it
    /// existed.
    pub fn remove_input_action(&mut self, name: &str) -> EditorResult<bool> {
        let mut map = self.input_action_map()?;
        if map.remove(name).is_none() {
            return Ok(false);
        }
        self.write_input_action_map(&map)?;
        Ok(true)
    }

    /// Renames an action of the project's map (keeping its definition).
    pub fn rename_input_action(&mut self, from: &str, to: &str) -> EditorResult<()> {
        let mut map = self.input_action_map()?;
        if from == to {
            return Ok(());
        }
        if map.get(to).is_some() {
            return Err(invalid(format!("an action named `{to}` already exists")));
        }
        let def = map
            .remove(from)
            .ok_or_else(|| invalid(format!("unknown input action `{from}`")))?;
        map.insert(to, def).map_err(|e| invalid(e.to_string()))?;
        self.write_input_action_map(&map)
    }

    /// Adds or replaces a context of the project's map.
    pub fn set_input_context(&mut self, name: &str, def: ContextDef) -> EditorResult<()> {
        let mut map = self.input_action_map()?;
        map.insert_context(name, def)
            .map_err(|e| invalid(e.to_string()))?;
        self.write_input_action_map(&map)
    }

    /// Removes a context from the project's map; returns whether it
    /// existed. A context that actions still belong to is an error.
    pub fn remove_input_context(&mut self, name: &str) -> EditorResult<bool> {
        let mut map = self.input_action_map()?;
        let removed = map
            .remove_context(name)
            .map_err(|e| invalid(e.to_string()))?;
        if removed.is_none() {
            return Ok(false);
        }
        self.write_input_action_map(&map)?;
        Ok(true)
    }

    /// Replaces the bindings of an action in the running game (as its
    /// controls menu would; the project file is unchanged). All bindings
    /// are validated before any is applied.
    pub fn rebind_play_action(&mut self, name: &str, bindings: &[Binding]) -> EditorResult<()> {
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        let mut actions = play.sim.state.actions.clone();
        actions
            .clear_bindings(name)
            .map_err(|e| invalid(e.to_string()))?;
        for b in bindings {
            actions
                .add_binding(name, *b)
                .map_err(|e| invalid(e.to_string()))?;
        }
        play.sim.state.actions = actions;
        Ok(())
    }

    /// Restores every action of the running game to the project's map.
    pub fn reset_play_bindings(&mut self) -> EditorResult<()> {
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        play.sim.state.actions.reset_bindings();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ember_runtime::core::actions::{ActionKind, Interaction};
    use ember_runtime::core::input::Key;

    use super::*;

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        (dir, core)
    }

    #[test]
    fn actions_and_contexts_are_edited_in_the_project_file() {
        let (dir, mut core) = project();
        assert!(core.input_action_map().unwrap().is_empty());
        core.set_input_context(
            "menu",
            ContextDef {
                priority: 5,
                ..ContextDef::default()
            },
        )
        .unwrap();
        core.set_input_action(
            "jump",
            ActionDef {
                bindings: vec![Binding::Key(Key::Space)],
                interaction: Interaction::Hold { time: 0.25 },
                ..ActionDef::default()
            },
        )
        .unwrap();
        core.set_input_action(
            "back",
            ActionDef {
                bindings: vec![Binding::Key(Key::Escape)],
                context: "menu".into(),
                ..ActionDef::default()
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("input.ron")).unwrap();
        let map = ActionMap::from_ron(&text).unwrap();
        assert_eq!(map.names(), vec!["back", "jump"]);
        assert_eq!(map.context("menu").unwrap().priority, 5);
        // Invalid changes are rejected and change nothing.
        let vector = ActionDef {
            kind: ActionKind::Vector,
            bindings: vec![Binding::Key(Key::W)],
            ..ActionDef::default()
        };
        assert!(core.set_input_action("move", vector).is_err());
        assert!(
            core.set_input_action("bad name!", ActionDef::default())
                .is_err()
        );
        assert!(core.remove_input_context("menu").is_err(), "in use");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("input.ron")).unwrap(),
            text
        );
        core.rename_input_action("jump", "leap").unwrap();
        assert!(core.rename_input_action("leap", "back").is_err());
        assert!(core.rename_input_action("nope", "x").is_err());
        assert!(core.remove_input_action("back").unwrap());
        assert!(!core.remove_input_action("back").unwrap());
        assert!(core.remove_input_context("menu").unwrap());
        assert_eq!(core.input_action_map().unwrap().names(), vec!["leap"]);
        // A malformed file is reported with its location.
        std::fs::write(dir.path().join("input.ron"), "(actions: {").unwrap();
        let err = core.input_action_map().unwrap_err().to_string();
        assert!(err.contains("input.ron:"), "{err}");
    }

    #[test]
    fn play_mode_bindings_change_without_touching_the_file() {
        let (dir, mut core) = project();
        core.set_input_action(
            "jump",
            ActionDef {
                bindings: vec![Binding::Key(Key::Space)],
                ..ActionDef::default()
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("input.ron")).unwrap();
        assert!(core.rebind_play_action("jump", &[]).is_err(), "not playing");
        core.start_play().unwrap();
        core.rebind_play_action("jump", &[Binding::Key(Key::J), Binding::Key(Key::K)])
            .unwrap();
        let actions = &core.play.as_ref().unwrap().sim.state.actions;
        assert_eq!(
            actions.bindings("jump").unwrap(),
            &[Binding::Key(Key::J), Binding::Key(Key::K)]
        );
        // A binding that does not fit the action changes nothing.
        let stick = Binding::parse("stick:Left").unwrap();
        assert!(
            core.rebind_play_action("jump", &[Binding::Key(Key::L), stick])
                .is_err()
        );
        assert!(core.rebind_play_action("nope", &[]).is_err());
        let actions = &core.play.as_ref().unwrap().sim.state.actions;
        assert_eq!(actions.bindings("jump").unwrap().len(), 2);
        core.reset_play_bindings().unwrap();
        let actions = &core.play.as_ref().unwrap().sim.state.actions;
        assert_eq!(
            actions.bindings("jump").unwrap(),
            &[Binding::Key(Key::Space)]
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("input.ron")).unwrap(),
            text
        );
    }
}
