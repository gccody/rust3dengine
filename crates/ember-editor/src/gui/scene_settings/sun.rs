//! Sun: the scene's primary directional light, edited where look-dev
//! happens.
//!
//! The sun is an entity, not a scene setting, but lighting a scene means
//! balancing sun, sky and exposure together; jumping to the hierarchy and
//! back for each tweak is what Unreal's "Sun & Sky" grouping avoids. This
//! section edits the sun's light and direction in place (the same rows as
//! its inspector, see [`super::super::inspector_lights`]) and selects it on
//! request. The panel applies the edit to the entity in the same undo step
//! as any settings changed in the same gesture.

use egui::Ui;
use ember_runtime::core::glam::Quat;
use ember_runtime::core::{DirectionalLight, EntityId, Transform, World};

use super::super::icons;
use super::super::inspector_lights;
use super::super::widgets;
use super::section::{PanelAction, Section, SectionCtx};

/// The sun as the section edits it (copied out of the world, written back
/// by the panel when changed).
#[derive(Clone, Debug, PartialEq)]
pub struct SunEdit {
    /// The light's entity.
    pub id: EntityId,
    /// Its name.
    pub name: String,
    /// The light component.
    pub light: DirectionalLight,
    /// Its local transform.
    pub transform: Transform,
    /// Its parent's world rotation.
    pub parent_rotation: Quat,
}

/// The scene's sun: the first active directional light that casts shadows,
/// else the first active one (ascending entity order, as the renderer
/// picks its shadowed light). The panel calls this every frame, so it
/// visits only the entities that have a directional light.
pub fn find_sun(world: &World) -> Option<EntityId> {
    crate::core::sky_presets::find_sun(world)
}

/// The editable copy of the sun of `world`.
pub fn sun_edit(world: &World) -> Option<SunEdit> {
    let id = find_sun(world)?;
    Some(SunEdit {
        id,
        name: world.name(id),
        light: *world.get::<DirectionalLight>(id)?,
        transform: world.get::<Transform>(id).map(|t| *t).unwrap_or_default(),
        parent_rotation: inspector_lights::parent_rotation(world, id),
    })
}

/// Writes an edited sun back into `world` (its light and transform) and
/// refreshes the world transforms, which the renderer reads the sun's
/// direction from: without that, the Quick setup's time of day and this
/// section's Elevation moved the sun's transform but not its light until
/// something else refreshed them.
pub fn apply_sun(world: &mut World, sun: &SunEdit) -> Result<(), String> {
    if !world.contains(sun.id) {
        return Err(format!("the sun ({}) no longer exists", sun.name));
    }
    world.insert(sun.id, sun.light).map_err(|e| e.to_string())?;
    world
        .insert(sun.id, sun.transform)
        .map_err(|e| e.to_string())?;
    world.update_global_transforms();
    Ok(())
}

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let Some(sun) = ctx.sun.as_deref_mut() else {
        widgets::hint(
            u,
            "This scene has no directional light. A sun gives it direct light and shadows.",
        );
        if widgets::icon_text_button(u, icons::SUN, "Create sun").clicked() {
            ctx.actions.push(PanelAction::CreateSun);
        }
        return false;
    };
    u.horizontal(|u| {
        u.label(
            egui::RichText::new(format!("{}  {}", icons::SUN, sun.name))
                .color(super::super::theme::PALETTE.text),
        );
        if u.small_button("Select")
            .on_hover_text("Select the sun's entity in the hierarchy and inspector")
            .clicked()
        {
            ctx.actions.push(PanelAction::Select(sun.id));
        }
    });
    let parent = sun.parent_rotation;
    inspector_lights::directional_ui(u, &mut sun.light, Some(&mut sun.transform), parent)
}

/// The section.
pub const SECTION: Section = Section {
    id: "sun",
    title: "Sun",
    icon: icons::SUN,
    keywords: "directional light elevation azimuth direction temperature kelvin intensity lux colour color shadows",
    owns: &[],
    enabled: None,
    default_open: true,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sun_is_the_first_shadowed_active_directional_light() {
        let mut w = World::new();
        assert_eq!(find_sun(&w), None);
        let fill = w.spawn_named("Fill");
        w.insert(
            fill,
            DirectionalLight {
                cast_shadows: false,
                ..DirectionalLight::default()
            },
        )
        .unwrap();
        assert_eq!(find_sun(&w), Some(fill), "no shadowed light: the first one");
        let sun = w.spawn_named("Sun");
        w.insert(sun, DirectionalLight::default()).unwrap();
        assert_eq!(find_sun(&w), Some(sun));
        let second = w.spawn_named("Second sun");
        w.insert(second, DirectionalLight::default()).unwrap();
        assert_eq!(find_sun(&w), Some(sun), "the lowest shadowed id wins");
        w.set_active(sun, false).unwrap();
        assert_eq!(find_sun(&w), Some(second), "inactive lights are skipped");
        w.set_active(second, false).unwrap();
        assert_eq!(find_sun(&w), Some(fill));
    }

    #[test]
    fn edits_write_back_and_fail_cleanly_for_a_deleted_sun() {
        let mut w = World::new();
        let sun = w.spawn_named("Sun");
        w.insert(sun, DirectionalLight::default()).unwrap();
        let mut e = sun_edit(&w).unwrap();
        assert_eq!(e.name, "Sun");
        e.light.intensity = 5.0;
        e.transform.rotation = inspector_lights::rotation_of(20.0, 90.0);
        apply_sun(&mut w, &e).unwrap();
        assert_eq!(w.get::<DirectionalLight>(sun).unwrap().intensity, 5.0);
        assert_eq!(
            w.get::<Transform>(sun).unwrap().rotation,
            e.transform.rotation
        );
        // The renderer reads the world transform: it follows at once.
        let world_rot = w.global_transform(sun).to_transform().rotation;
        assert!(world_rot.angle_between(e.transform.rotation) < 1e-4);
        w.despawn(sun).unwrap();
        assert!(apply_sun(&mut w, &e).is_err());
    }
}
