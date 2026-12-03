//! Editor-side rendering features: baking reflection probes and authoring color grading
//! (built-in presets, `.grading.ron` profiles) for the scene, post-process volumes and
//! cameras.
//!
//! Probe captures live in the renderers (the GUI viewport, the headless screenshot
//! renderer), not in the editor model, so a bake is a request: [`EditorCore`] counts bake
//! requests and every renderer that sees the count change recaptures its probes on its
//! next frame (see [`EditorCore::probe_bake_generation`]). Probes also capture by
//! themselves when they appear or move; a bake is for after the surroundings changed.
//!
//! Gradings are edited like any other scene data (undoable, through [`EditorCore::edit`]).
//! A profile is a small RON file holding one `ColorGradingSettings`, so a look made for
//! one scene, area or camera can be saved and reused elsewhere. A post-process volume
//! blends only the fields it overrides: a preset or profile applied to a volume is a
//! complete look and overrides every field, a partial grading overrides just the fields it
//! names (see [`EditorCore::set_grading_fields`]).

use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::lookdev::ColorGradingSettings;
use ember_runtime::core::render_features::{
    self, GRADING_PROFILE_EXTENSION, GradingOverrides, GradingPreset, MAX_GRADING_PROFILE_BYTES,
    PostProcessVolume, ReflectionProbe,
};
use ember_runtime::core::{Camera, EntityId, World};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Where a grading is read from or written to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GradingTarget {
    /// The scene's color grading (scene settings).
    Scene,
    /// An entity's post-process volume grading, or else its camera grading (which turns
    /// the camera's grading override on when written).
    Entity(EntityId),
}

impl EditorCore {
    /// Requests a recapture of every reflection probe (see the module docs). Returns the
    /// number of active probes in the shown world.
    pub fn bake_reflection_probes(&mut self) -> usize {
        self.probe_bakes = self.probe_bakes.wrapping_add(1);
        let count = probe_count(self.active_world());
        self.log
            .info("editor", format!("baking {count} reflection probe(s)"));
        count
    }

    /// Number of bake requests so far: renderers recapture their probes when it changes.
    pub fn probe_bake_generation(&self) -> u64 {
        self.probe_bakes
    }

    /// The grading of `target`.
    pub fn grading(&self, target: GradingTarget) -> EditorResult<ColorGradingSettings> {
        let (world, settings) = match &self.play {
            Some(p) => (&p.sim.state.world, &p.sim.state.settings),
            None => (&self.world, &self.settings),
        };
        match target {
            GradingTarget::Scene => Ok(settings.environment.grading),
            GradingTarget::Entity(id) => entity_grading(world, id),
        }
    }

    /// The grading fields `target` overrides: `Some` only for a post-process volume.
    pub fn grading_overrides(&self, target: GradingTarget) -> Option<GradingOverrides> {
        let world = match &self.play {
            Some(p) => &p.sim.state.world,
            None => &self.world,
        };
        match target {
            GradingTarget::Scene => None,
            GradingTarget::Entity(id) => world.get::<PostProcessVolume>(id).map(|v| v.overrides),
        }
    }

    /// Replaces the grading of `target` with a complete look (one undo step). A
    /// post-process volume then overrides every field.
    pub fn set_grading(
        &mut self,
        target: GradingTarget,
        grading: ColorGradingSettings,
    ) -> EditorResult<()> {
        self.set_grading_fields(target, grading, GradingOverrides::all())
    }

    /// Replaces the grading of `target` (one undo step). On a post-process volume only
    /// `fields` are overridden afterwards (its other fields go back to the scene's look);
    /// the scene and cameras take the whole grading.
    pub fn set_grading_fields(
        &mut self,
        target: GradingTarget,
        grading: ColorGradingSettings,
        fields: GradingOverrides,
    ) -> EditorResult<()> {
        self.edit("Color grading", move |world, settings| match target {
            GradingTarget::Scene => {
                settings.environment.grading = grading;
                Ok(())
            }
            GradingTarget::Entity(id) => set_entity_grading(world, id, grading, fields),
        })
    }

    /// Applies a built-in preset to `target`.
    pub fn apply_grading_preset(
        &mut self,
        target: GradingTarget,
        preset: GradingPreset,
    ) -> EditorResult<()> {
        self.set_grading(target, preset.grading())
    }

    /// Saves the grading of `target` as a profile at project path `path` (must end in
    /// `.grading.ron`). Returns the normalized path.
    pub fn save_grading_profile(
        &mut self,
        path: &str,
        target: GradingTarget,
    ) -> EditorResult<String> {
        let path = profile_path(path)?;
        let text = render_features::grading_profile_to_string(&self.grading(target)?)
            .map_err(|e| invalid(e.to_string()))?;
        self.write_asset_text(&path, &text)?;
        self.log
            .info("editor", format!("saved color grading profile {path}"));
        Ok(path)
    }

    /// Loads a profile from project path `path` into `target` (one undo step).
    pub fn load_grading_profile(&mut self, path: &str, target: GradingTarget) -> EditorResult<()> {
        let path = profile_path(path)?;
        // Refuse oversized files before reading them into memory.
        if let Some(size) = self.assets.size(&path)
            && size > MAX_GRADING_PROFILE_BYTES as u64
        {
            return Err(invalid(format!(
                "{path}: the profile is {size} bytes (the limit is {MAX_GRADING_PROFILE_BYTES})"
            )));
        }
        let bytes = self
            .assets
            .read(&path)
            .map_err(|e| EditorError::Io(format!("{path}: {e}")))?;
        let text =
            std::str::from_utf8(&bytes).map_err(|_| invalid(format!("{path}: not UTF-8")))?;
        let grading = render_features::grading_profile_from_str(text)
            .map_err(|e| invalid(format!("{path}: {e}")))?;
        self.set_grading(target, grading)
    }
}

/// Active reflection probes of `world`.
pub fn probe_count(world: &World) -> usize {
    let inactive = world.inactive_entities();
    world
        .ecs()
        .query::<(&ember_runtime::core::world::Uid, &ReflectionProbe)>()
        .iter()
        .filter(|(u, _)| !inactive.contains(&u.0))
        .count()
}

/// Validates a profile path: a normal project path ending in `.grading.ron`.
pub fn profile_path(path: &str) -> EditorResult<String> {
    let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
    if !render_features::is_grading_profile(&path) {
        return Err(invalid(format!(
            "`{path}` is not a color grading profile (expected a `{GRADING_PROFILE_EXTENSION}` file)"
        )));
    }
    Ok(path)
}

fn entity_grading(world: &World, id: EntityId) -> EditorResult<ColorGradingSettings> {
    if !world.contains(id) {
        return Err(invalid(format!("no entity {id}")));
    }
    if let Some(v) = world.get::<PostProcessVolume>(id) {
        return Ok(v.grading);
    }
    if let Some(c) = world.get::<Camera>(id) {
        return Ok(c.grading);
    }
    Err(invalid(format!(
        "entity {id} has neither a post_process_volume nor a camera"
    )))
}

fn set_entity_grading(
    world: &mut World,
    id: EntityId,
    grading: ColorGradingSettings,
    fields: GradingOverrides,
) -> EditorResult<()> {
    if !world.contains(id) {
        return Err(invalid(format!("no entity {id}")));
    }
    if let Some(mut v) = world.get_mut::<PostProcessVolume>(id) {
        v.grading = grading;
        v.overrides = fields;
        return Ok(());
    }
    if let Some(mut c) = world.get_mut::<Camera>(id) {
        c.grading = grading;
        c.override_grading = true;
        return Ok(());
    }
    Err(invalid(format!(
        "entity {id} has neither a post_process_volume nor a camera"
    )))
}
