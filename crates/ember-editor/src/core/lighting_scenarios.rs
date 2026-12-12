//! Editor side of lighting scenarios ([`ember_runtime::core::lighting_scenarios`]): adding,
//! switching, renaming and removing a scene's named lighting setups, each one undo step.
//!
//! The scenarios live in the scene's settings, so they are saved with the scene, undone
//! with it and sent to the game like every other setting. While the game runs these act on
//! the game's copy (as a script's `env.set_lighting_scenario` does), not on the scene.

use ember_runtime::core::lighting_scenarios::LightingScenarios;

use super::{EditorCore, EditorError, EditorResult};

fn invalid(e: impl std::fmt::Display) -> EditorError {
    EditorError::Invalid(e.to_string())
}

impl EditorCore {
    /// The scenarios of the scene shown (the game's copy while playing).
    #[must_use]
    pub fn lighting_scenarios(&self) -> &LightingScenarios {
        match &self.play {
            Some(p) => &p.sim.state.settings.lighting_scenarios,
            None => &self.settings.lighting_scenarios,
        }
    }

    /// Records the current lighting as scenario `name` and makes it active (see
    /// [`LightingScenarios::add`]).
    pub fn add_lighting_scenario(&mut self, name: &str) -> EditorResult<()> {
        self.edit(&format!("Add lighting scenario {}", name.trim()), |w, s| {
            s.lighting_scenarios
                .add(name, w, &s.environment)
                .map_err(invalid)
        })
    }

    /// Switches to scenario `name`: the lighting so far is kept in the active scenario,
    /// `name`'s is applied (see [`LightingScenarios::switch`]).
    pub fn switch_lighting_scenario(&mut self, name: &str) -> EditorResult<()> {
        self.edit(&format!("Switch to lighting scenario {name}"), |w, s| {
            s.lighting_scenarios
                .switch(name, w, &mut s.environment)
                .map_err(invalid)
        })
    }

    /// Renames scenario `from` to `to`. Files baked under the old name keep it (the
    /// scenario still points at them); the next bake writes files with the new one.
    pub fn rename_lighting_scenario(&mut self, from: &str, to: &str) -> EditorResult<()> {
        self.edit(&format!("Rename lighting scenario {from}"), |_, s| {
            s.lighting_scenarios.rename(from, to).map_err(invalid)
        })
    }

    /// What the active scenario still shares with another one's baked lighting (static
    /// irradiance volumes and lightmaps pointing at the same files, as right after **New**
    /// duplicated it), with how to give it its own: `None` when nothing is shared.
    #[must_use]
    pub fn scenario_bake_note(&self) -> Option<String> {
        use ember_runtime::core::lighting::{GiUpdate, IrradianceVolume};
        let scenarios = self.lighting_scenarios();
        let active = scenarios.active_name()?;
        let others: Vec<_> = scenarios.list.iter().filter(|s| s.name != active).collect();
        let w = self.active_world();
        let settings = match &self.play {
            Some(p) => &p.sim.state.settings,
            None => &self.settings,
        };
        let volumes = super::lighting::active_volumes(w)
            .into_iter()
            .filter(|id| {
                w.get::<IrradianceVolume>(*id).is_some_and(|v| {
                    v.update == GiUpdate::Static
                        && v.data.as_deref().is_some_and(|d| !d.is_empty())
                        && others
                            .iter()
                            .any(|o| o.volumes.get(id).is_some_and(|p| *p == v.data))
                })
            })
            .count();
        let lightmaps = settings.environment.lightmaps.data.as_ref();
        let lightmaps = lightmaps.is_some()
            && others
                .iter()
                .any(|o| o.environment.lightmaps.data.as_ref() == lightmaps);
        let what = match (volumes, lightmaps) {
            (0, false) => return None,
            (0, true) => "the lightmaps".to_string(),
            (1, false) => "1 irradiance volume".to_string(),
            (n, false) => format!("{n} irradiance volumes"),
            (n, true) => format!(
                "{n} irradiance volume{} and the lightmaps",
                if n == 1 { "" } else { "s" }
            ),
        };
        Some(format!(
            "Baked lighting shared with another scenario: {what}. Bake (Edit › Rendering) to give {active} bounce light of its own."
        ))
    }

    /// Removes scenario `name` (the active one only when it is the last).
    pub fn remove_lighting_scenario(&mut self, name: &str) -> EditorResult<()> {
        self.edit(&format!("Remove lighting scenario {name}"), |_, s| {
            s.lighting_scenarios.remove(name).map_err(invalid)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::lighting::IrradianceVolume;
    use ember_runtime::core::{DirectionalLight, PointLight};

    fn core() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    /// Each operation is one undo step, and undoing a switch brings the lighting back.
    #[test]
    fn scenario_edits_are_undo_steps() {
        let (_dir, mut core) = core();
        let sun = core.create_entity("Sun", None, None).unwrap();
        core.edit("sun", |w, _| {
            w.insert(sun, DirectionalLight::default())
                .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        core.add_lighting_scenario("Day").unwrap();
        core.add_lighting_scenario("Night").unwrap();
        assert_eq!(
            core.history.undo_label(),
            Some("Add lighting scenario Night")
        );
        core.edit("dim", |w, s| {
            s.environment.exposure_ev = 3.0;
            w.get_mut::<DirectionalLight>(sun).unwrap().intensity = 0.1;
            Ok(())
        })
        .unwrap();
        core.switch_lighting_scenario("Day").unwrap();
        assert_eq!(
            core.world.get::<DirectionalLight>(sun).unwrap().intensity,
            3.0
        );
        assert_eq!(core.lighting_scenarios().active_name(), Some("Day"));
        core.undo().unwrap();
        assert_eq!(core.lighting_scenarios().active_name(), Some("Night"));
        assert_eq!(
            core.world.get::<DirectionalLight>(sun).unwrap().intensity,
            0.1
        );
        assert_eq!(core.settings.environment.exposure_ev, 3.0);

        core.rename_lighting_scenario("Night", "Midnight").unwrap();
        assert_eq!(core.lighting_scenarios().active_name(), Some("Midnight"));
        assert!(core.remove_lighting_scenario("Midnight").is_err(), "active");
        assert!(core.switch_lighting_scenario("Dawn").is_err());
        assert!(core.add_lighting_scenario("a/b").is_err());
        core.remove_lighting_scenario("Day").unwrap();
        assert_eq!(
            core.lighting_scenarios().names().collect::<Vec<_>>(),
            vec!["Midnight"]
        );
    }

    /// A bake made in a scenario writes files named after it, so the other scenarios keep
    /// theirs, and the scenario remembers its file.
    #[test]
    fn bakes_in_a_scenario_go_to_files_of_its_own() {
        let (_dir, mut core) = core();
        let torch = core.create_entity("Torch", None, None).unwrap();
        let volume = core.create_entity("GI", None, None).unwrap();
        core.edit("parts", |w, _| {
            w.insert(torch, PointLight::default())
                .map_err(|e| invalid(e.to_string()))?;
            w.insert(volume, IrradianceVolume::default())
                .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        core.add_lighting_scenario("Day").unwrap();
        core.add_lighting_scenario("Power Cut").unwrap();
        let data = ember_runtime::renderer::IrradianceVolumeData::new([2, 2, 2]).unwrap();
        core.switch_lighting_scenario("Day").unwrap();
        let day = core.save_irradiance(volume, &data).unwrap();
        assert!(
            day.ends_with(&format!(".day.{}.irradiance", volume.0)),
            "{day}"
        );
        assert_eq!(core.scenario_bake_note(), None, "nothing shared yet");
        core.remove_lighting_scenario("Power Cut").unwrap();
        core.add_lighting_scenario("Power Cut").unwrap();
        let note = core
            .scenario_bake_note()
            .expect("the copy shares the day's bake");
        assert!(
            note.contains("1 irradiance volume") && note.contains("Power Cut"),
            "{note}"
        );
        let path = core.save_irradiance(volume, &data).unwrap();
        assert_eq!(core.scenario_bake_note(), None, "its own bake now");
        assert!(
            path.ends_with(&format!(".power-cut.{}.irradiance", volume.0)),
            "{path}"
        );
        core.switch_lighting_scenario("Day").unwrap();
        assert_eq!(
            core.world
                .get::<IrradianceVolume>(volume)
                .unwrap()
                .data
                .as_deref(),
            Some(day.as_str()),
            "the day keeps its own bake"
        );
        core.switch_lighting_scenario("Power Cut").unwrap();
        assert_eq!(
            core.world
                .get::<IrradianceVolume>(volume)
                .unwrap()
                .data
                .as_deref(),
            Some(path.as_str())
        );
    }
}
