//! Lighting scenarios: named lighting setups of one scene ("Day", "Dusk", "Night",
//! "Power cut"), switched in the editor and by scripts.
//!
//! A level often needs more than one lighting: the same streets by day and by night, a
//! reactor room before and after the alarm. Without scenarios that means a copy of the
//! scene per mood (every layout edit made twice) or a script that rewrites dozens of
//! settings and lights. A scenario records, beside the shared layout, what the lighting is
//! made of:
//!
//! * the environment ([`EnvironmentSettings`]): sky, sun disc and time of day, ambient
//!   light, exposure, fog, post-processing, screen-space and dynamic GI, and the baked
//!   lightmap file; anti-aliasing (`msaa_samples`, `fxaa`) is a quality choice and stays
//!   shared;
//! * every light ([`ScenarioLight`]): its light components, whether it is switched on
//!   (its own [`crate::activation::Inactive`] flag), and for directional lights the
//!   rotation (where the sun or moon stands); where lights stand is layout and is shared;
//! * every irradiance volume's baked file ([`IrradianceVolume::data`]), so each scenario
//!   has bounce light of its own (bakes made in a scenario go to files named after it,
//!   [`crate::lighting::default_irradiance_path`]).
//!
//! **The live scene is the active scenario.** The scene's settings and components always
//! show the active scenario, and editing them edits it; its record in
//! [`LightingScenarios::list`] is refreshed from the scene when another one is switched
//! to ([`LightingScenarios::switch`]). Switching then applies the other record. A light
//! added after a scenario was recorded keeps its state when that scenario is applied,
//! until the scenario is left once (which records it). Reflection probes recapture when
//! the scenario changes (the renderer notices [`LightingScenarios::active`] change).

use std::collections::BTreeMap;

use glam::Quat;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::components::{DirectionalLight, PointLight, Transform};
use crate::lighting::{AreaLight, IrradianceVolume};
use crate::lookdev::SpotLight;
use crate::scene::EnvironmentSettings;
use crate::{EntityId, World};

/// Longest scenario name, in characters.
pub const MAX_SCENARIO_NAME: usize = 48;
/// Most scenarios a scene may have.
pub const MAX_SCENARIOS: usize = 32;

/// Why a scenario operation was refused.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ScenarioError {
    /// No scenario has that name.
    #[error("no lighting scenario named `{0}`")]
    Unknown(String),
    /// The name is empty, too long or has characters a file name cannot carry.
    #[error(
        "`{0}` is not a usable scenario name: 1 to {MAX_SCENARIO_NAME} characters, letters, digits, spaces, `-` or `_`"
    )]
    BadName(String),
    /// Another scenario already has the name (or one that makes the same file names).
    #[error("a lighting scenario named `{0}` already exists")]
    Duplicate(String),
    /// The scene has [`MAX_SCENARIOS`] already.
    #[error("a scene can have at most {MAX_SCENARIOS} lighting scenarios")]
    TooMany,
    /// The active scenario cannot be removed while others exist.
    #[error("`{0}` is the active scenario: switch to another one before removing it")]
    RemoveActive(String),
}

/// One light's part of a scenario.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScenarioLight {
    /// Whether the light entity itself is switched on (not [`crate::activation::Inactive`]).
    pub active: bool,
    /// The directional light component, if the entity has one.
    pub directional: Option<DirectionalLight>,
    /// The point light component, if the entity has one.
    pub point: Option<PointLight>,
    /// The spot light component, if the entity has one.
    pub spot: Option<SpotLight>,
    /// The area light component, if the entity has one.
    pub area: Option<AreaLight>,
    /// Local rotation of a directional light (where the sun or moon stands); `None` for
    /// other lights, whose placement is shared by every scenario.
    pub rotation: Option<Quat>,
}

/// A named lighting setup (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LightingScenario {
    /// Display name, unique in the scene.
    pub name: String,
    /// The environment as the scenario left it.
    pub environment: EnvironmentSettings,
    /// Every light entity as the scenario left it.
    pub lights: BTreeMap<EntityId, ScenarioLight>,
    /// Every irradiance volume's baked file (`None`: not baked in this scenario).
    pub volumes: BTreeMap<EntityId, Option<String>>,
}

impl LightingScenario {
    /// Records the lighting of `world` and `environment` under `name`.
    #[must_use]
    pub fn capture(name: &str, world: &World, environment: &EnvironmentSettings) -> Self {
        let mut lights = BTreeMap::new();
        let mut volumes = BTreeMap::new();
        for id in world.entities() {
            let directional = world.get::<DirectionalLight>(id).map(|l| *l);
            let point = world.get::<PointLight>(id).map(|l| *l);
            let spot = world.get::<SpotLight>(id).map(|l| *l);
            let area = world.get::<AreaLight>(id).map(|l| *l);
            if directional.is_some() || point.is_some() || spot.is_some() || area.is_some() {
                let rotation =
                    directional.and_then(|_| world.get::<Transform>(id).map(|t| t.rotation));
                lights.insert(
                    id,
                    ScenarioLight {
                        active: !world.is_inactive_self(id),
                        directional,
                        point,
                        spot,
                        area,
                        rotation,
                    },
                );
            }
            if let Some(v) = world.get::<IrradianceVolume>(id) {
                volumes.insert(id, v.data.clone());
            }
        }
        Self {
            name: name.to_owned(),
            environment: environment.clone(),
            lights,
            volumes,
        }
    }

    /// Puts this scenario's lighting into `world` and `environment`: the environment
    /// (keeping the shared anti-aliasing), every recorded light that still exists and
    /// every recorded volume's file. Entities recorded but gone are skipped; light
    /// components the entity no longer has are not added back.
    pub fn apply(&self, world: &mut World, environment: &mut EnvironmentSettings) {
        let msaa_samples = environment.msaa_samples;
        let fxaa = environment.fxaa;
        *environment = self.environment.clone();
        environment.msaa_samples = msaa_samples;
        environment.fxaa = fxaa;
        for (&id, light) in &self.lights {
            if !world.contains(id) {
                continue;
            }
            set_if_present(world, id, light.directional);
            set_if_present(world, id, light.point);
            set_if_present(world, id, light.spot);
            set_if_present(world, id, light.area);
            if let (Some(rotation), true) = (light.rotation, world.has::<DirectionalLight>(id))
                && rotation.is_finite()
                && let Some(mut t) = world.get_mut::<Transform>(id)
                && t.rotation != rotation
            {
                t.rotation = rotation.normalize();
            }
            if world.is_inactive_self(id) == light.active {
                // Only fails for a missing entity, checked above.
                let _ = world.set_active(id, light.active);
            }
        }
        for (&id, data) in &self.volumes {
            if let Some(mut v) = world.get_mut::<IrradianceVolume>(id)
                && v.data != *data
            {
                v.data.clone_from(data);
            }
        }
    }
}

/// Overwrites component `T` of `id` with `value` when both exist and differ (an equal
/// value is left alone, so an unchanged light is not reported as edited).
fn set_if_present<T>(world: &mut World, id: EntityId, value: Option<T>)
where
    T: hecs::Component + PartialEq + Copy,
{
    let Some(value) = value else { return };
    if let Some(mut c) = world.get_mut::<T>(id)
        && *c != value
    {
        *c = value;
    }
}

/// A scene's lighting scenarios (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LightingScenarios {
    /// The scenario the scene's settings and lights show (`None` while there are none).
    pub active: Option<String>,
    /// Every scenario, in menu order.
    pub list: Vec<LightingScenario>,
}

impl LightingScenarios {
    /// Whether the scene has no scenarios (then nothing is saved for them).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty() && self.active.is_none()
    }

    /// The scenario names, in menu order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.list.iter().map(|s| s.name.as_str())
    }

    /// The scenario named `name` (exact match).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&LightingScenario> {
        self.list.iter().find(|s| s.name == name)
    }

    /// The active scenario's name, if one is active and recorded.
    #[must_use]
    pub fn active_name(&self) -> Option<&str> {
        self.active.as_deref().filter(|a| self.get(a).is_some())
    }

    /// Records the scene's lighting as a new scenario `name` and makes it the active one.
    /// With an active scenario, its record is refreshed first, so this duplicates the
    /// current lighting: edits made next belong to the new scenario.
    pub fn add(
        &mut self,
        name: &str,
        world: &World,
        environment: &EnvironmentSettings,
    ) -> Result<(), ScenarioError> {
        let name = checked_name(name)?;
        if self.list.len() >= MAX_SCENARIOS {
            return Err(ScenarioError::TooMany);
        }
        if self.clashes(&name, None) {
            return Err(ScenarioError::Duplicate(name));
        }
        self.record_active(world, environment);
        self.list
            .push(LightingScenario::capture(&name, world, environment));
        self.active = Some(name);
        Ok(())
    }

    /// Refreshes the active scenario's record from the scene (nothing without one).
    pub fn record_active(&mut self, world: &World, environment: &EnvironmentSettings) {
        if let Some(active) = self.active.clone()
            && let Some(s) = self.list.iter_mut().find(|s| s.name == active)
        {
            *s = LightingScenario::capture(&active, world, environment);
        }
    }

    /// Makes `name` the active scenario: records the scene's lighting into the one active
    /// so far, then applies `name`'s. Switching to the active one changes nothing.
    pub fn switch(
        &mut self,
        name: &str,
        world: &mut World,
        environment: &mut EnvironmentSettings,
    ) -> Result<(), ScenarioError> {
        let Some(target) = self.list.iter().position(|s| s.name == name) else {
            return Err(ScenarioError::Unknown(name.to_owned()));
        };
        if self.active.as_deref() == Some(name) {
            return Ok(());
        }
        self.record_active(world, environment);
        self.list[target].apply(world, environment);
        self.active = Some(name.to_owned());
        Ok(())
    }

    /// Renames scenario `from` to `to` (the active one stays active).
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), ScenarioError> {
        let to = checked_name(to)?;
        let Some(i) = self.list.iter().position(|s| s.name == from) else {
            return Err(ScenarioError::Unknown(from.to_owned()));
        };
        if self.clashes(&to, Some(i)) {
            return Err(ScenarioError::Duplicate(to));
        }
        if self.active.as_deref() == Some(from) {
            self.active = Some(to.clone());
        }
        self.list[i].name = to;
        Ok(())
    }

    /// Removes scenario `name`. The active one only goes when it is the last; the scene
    /// keeps its lighting.
    pub fn remove(&mut self, name: &str) -> Result<(), ScenarioError> {
        let Some(i) = self.list.iter().position(|s| s.name == name) else {
            return Err(ScenarioError::Unknown(name.to_owned()));
        };
        let active = self.active.as_deref() == Some(name);
        if active && self.list.len() > 1 {
            return Err(ScenarioError::RemoveActive(name.to_owned()));
        }
        self.list.remove(i);
        if active {
            self.active = None;
        }
        Ok(())
    }

    /// Whether `name` would share its file names with a scenario other than `except`.
    fn clashes(&self, name: &str, except: Option<usize>) -> bool {
        let slug = scenario_slug(name);
        self.list
            .iter()
            .enumerate()
            .any(|(i, s)| Some(i) != except && scenario_slug(&s.name) == slug)
    }
}

/// `name` trimmed, if it is a usable scenario name.
fn checked_name(name: &str) -> Result<String, ScenarioError> {
    let trimmed = name.trim();
    let ok = !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_SCENARIO_NAME
        && trimmed
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'));
    if ok {
        Ok(trimmed.to_owned())
    } else {
        Err(ScenarioError::BadName(name.to_owned()))
    }
}

/// The part of a baked file's name that says which scenario it belongs to: the name in
/// lower case with spaces as `-` (`"Power Cut"` → `power-cut`).
#[must_use]
pub fn scenario_slug(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| if c == ' ' { '-' } else { c })
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::SceneSettings;
    use glam::Vec3;

    fn scene() -> (World, EnvironmentSettings, EntityId, EntityId, EntityId) {
        let mut w = World::new();
        let sun = w.spawn_named("Sun");
        w.insert(sun, DirectionalLight::default()).unwrap();
        w.insert(sun, Transform::default()).unwrap();
        let torch = w.spawn_named("Torch");
        w.insert(torch, PointLight::default()).unwrap();
        w.insert(torch, Transform::default()).unwrap();
        w.set_active(torch, false).unwrap();
        let volume = w.spawn_named("GI");
        w.insert(
            volume,
            IrradianceVolume {
                data: Some("scenes/a.day.3.irradiance".into()),
                ..IrradianceVolume::default()
            },
        )
        .unwrap();
        (w, EnvironmentSettings::default(), sun, torch, volume)
    }

    /// Day and night keep their own sky, sun, torches and bounce light, and switching
    /// back brings the day back exactly; anti-aliasing stays shared.
    #[test]
    fn switching_scenarios_swaps_the_lighting_and_keeps_the_layout() {
        let (mut w, mut env, sun, torch, volume) = scene();
        let mut s = LightingScenarios::default();
        s.add("Day", &w, &env).unwrap();
        s.add("Night", &w, &env).unwrap();
        assert_eq!(s.active.as_deref(), Some("Night"));

        // Make the night.
        env.exposure_ev = 2.5;
        env.msaa_samples = 4;
        w.get_mut::<DirectionalLight>(sun).unwrap().intensity = 0.05;
        let low = Quat::from_rotation_x(-0.2);
        w.get_mut::<Transform>(sun).unwrap().rotation = low;
        w.set_active(torch, true).unwrap();
        w.get_mut::<IrradianceVolume>(volume).unwrap().data =
            Some("scenes/a.night.3.irradiance".into());
        // Layout is shared: moving the torch is not part of the night.
        w.get_mut::<Transform>(torch).unwrap().translation = Vec3::X;

        s.switch("Day", &mut w, &mut env).unwrap();
        assert_eq!(env.exposure_ev, EnvironmentSettings::default().exposure_ev);
        assert_eq!(env.msaa_samples, 4, "anti-aliasing is shared");
        assert_eq!(w.get::<DirectionalLight>(sun).unwrap().intensity, 3.0);
        assert_eq!(w.get::<Transform>(sun).unwrap().rotation, Quat::IDENTITY);
        assert!(w.is_inactive_self(torch), "the torch is off by day");
        assert_eq!(
            w.get::<IrradianceVolume>(volume).unwrap().data.as_deref(),
            Some("scenes/a.day.3.irradiance")
        );
        assert_eq!(w.get::<Transform>(torch).unwrap().translation, Vec3::X);

        s.switch("Night", &mut w, &mut env).unwrap();
        assert_eq!(env.exposure_ev, 2.5);
        assert_eq!(w.get::<DirectionalLight>(sun).unwrap().intensity, 0.05);
        assert!(
            w.get::<Transform>(sun)
                .unwrap()
                .rotation
                .abs_diff_eq(low, 1e-6)
        );
        assert!(!w.is_inactive_self(torch));
        assert_eq!(
            w.get::<IrradianceVolume>(volume).unwrap().data.as_deref(),
            Some("scenes/a.night.3.irradiance")
        );
        // Switching to the active one is a no-op; unknown names are refused.
        s.switch("Night", &mut w, &mut env).unwrap();
        assert_eq!(
            s.switch("Noon", &mut w, &mut env),
            Err(ScenarioError::Unknown("Noon".into()))
        );
    }

    #[test]
    fn names_are_checked_and_renaming_and_removing_keep_one_active() {
        let (w, env, ..) = scene();
        let mut s = LightingScenarios::default();
        assert!(s.is_empty());
        for bad in ["", "   ", "a/b", "x.y", &"n".repeat(MAX_SCENARIO_NAME + 1)] {
            assert!(
                matches!(s.add(bad, &w, &env), Err(ScenarioError::BadName(_))),
                "{bad:?}"
            );
        }
        s.add(" Power Cut ", &w, &env).unwrap();
        assert_eq!(s.active_name(), Some("Power Cut"), "trimmed");
        assert_eq!(scenario_slug("Power Cut"), "power-cut");
        assert_eq!(
            s.add("power-cut", &w, &env),
            Err(ScenarioError::Duplicate("power-cut".into())),
            "same file names"
        );
        s.add("Day", &w, &env).unwrap();
        s.rename("Day", "Noon").unwrap();
        assert_eq!(s.active_name(), Some("Noon"));
        assert!(
            s.rename("Noon", "Power_Cut").is_ok(),
            "a different file name"
        );
        s.rename("Power_Cut", "Noon").unwrap();
        assert_eq!(
            s.rename("Noon", "power cut"),
            Err(ScenarioError::Duplicate("power cut".into()))
        );
        assert_eq!(
            s.remove("Noon"),
            Err(ScenarioError::RemoveActive("Noon".into()))
        );
        s.remove("Power Cut").unwrap();
        s.remove("Noon").unwrap();
        assert!(s.is_empty(), "removing the last one ends scenarios");
        assert_eq!(s.remove("Noon"), Err(ScenarioError::Unknown("Noon".into())));
    }

    #[test]
    fn scenes_without_scenarios_save_nothing_for_them_and_with_them_round_trip() {
        let plain = ron::to_string(&SceneSettings::default()).unwrap();
        assert!(!plain.contains("lighting_scenarios"), "{plain}");
        let (w, env, ..) = scene();
        let mut settings = SceneSettings::default();
        settings.lighting_scenarios.add("Day", &w, &env).unwrap();
        let text = ron::to_string(&settings).unwrap();
        let back: SceneSettings = ron::from_str(&text).unwrap();
        assert_eq!(back, settings);
    }

    /// A removed light is skipped, and a light that lost a component does not get it back.
    #[test]
    fn applying_skips_what_no_longer_exists() {
        let (mut w, mut env, sun, torch, _) = scene();
        let day = LightingScenario::capture("Day", &w, &env);
        w.despawn(torch).unwrap();
        w.remove::<DirectionalLight>(sun);
        day.apply(&mut w, &mut env);
        assert!(!w.has::<DirectionalLight>(sun));
        assert!(!w.contains(torch));
    }
}
