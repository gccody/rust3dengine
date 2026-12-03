//! Baked lighting: the scene's irradiance volumes and the button that bakes
//! them all. The volumes themselves are components (their probes, bounces
//! and data are edited in the inspector), so this section owns no setting;
//! it is here because "bake the lighting" is a scene-wide operation that
//! people look for next to the other lighting settings. The bake runs
//! through the shared [`super::super::commands::Command::BakeLighting`], so the button, the menu
//! and the palette agree on when it is available.

use egui::{RichText, Ui};
use ember_runtime::core::World;
use ember_runtime::core::lighting::IrradianceVolume;

use super::super::icons;
use super::super::lighting_ui;
use super::super::theme::PALETTE;
use super::section::{PanelAction, Section, SectionCtx};

/// "2 irradiance volumes, 1 baked".
pub fn volumes_summary(total: usize, baked: usize) -> String {
    match total {
        0 => {
            "No irradiance volume: add one (Add Component, Rendering) to bake bounce light.".into()
        }
        1 => format!(
            "1 irradiance volume, {}",
            if baked == 1 { "baked" } else { "not baked" }
        ),
        n => format!("{n} irradiance volumes, {baked} baked"),
    }
}

/// Active volumes of `world` and how many of them carry baked data.
fn count_volumes(world: &World) -> (usize, usize) {
    let volumes = crate::core::lighting::active_volumes(world);
    let baked = volumes
        .iter()
        .filter(|id| {
            world
                .get::<IrradianceVolume>(**id)
                .is_some_and(|v| v.data.as_deref().is_some_and(|d| !d.is_empty()))
        })
        .count();
    (volumes.len(), baked)
}

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let (total, baked) = count_volumes(ctx.world);
    u.label(
        RichText::new(volumes_summary(total, baked))
            .small()
            .color(PALETTE.text_dim),
    );
    let blocked = lighting_ui::bake_blocked_reason(ctx.playing, ctx.world);
    if let Some(cmd) = lighting_ui::bake_controls(u, ctx.bake, None, blocked) {
        ctx.actions.push(PanelAction::Command(cmd));
    }
    // No setting of this section changes.
    false
}

/// The section.
pub const SECTION: Section = Section {
    id: "baked_lighting",
    title: "Baked Lighting",
    icon: icons::LIGHTBULB,
    keywords: "irradiance probes gi global illumination bounce bake volume indirect",
    owns: &[],
    enabled: None,
    default_open: false,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_volumes_and_bakes() {
        assert_eq!(volumes_summary(2, 1), "2 irradiance volumes, 1 baked");
        assert_eq!(volumes_summary(1, 0), "1 irradiance volume, not baked");
        assert_eq!(volumes_summary(1, 1), "1 irradiance volume, baked");
        assert!(volumes_summary(0, 0).starts_with("No irradiance volume"));

        let mut world = World::new();
        let a = world.spawn_named("A");
        world.insert(a, IrradianceVolume::default()).unwrap();
        let b = world.spawn_named("B");
        world
            .insert(
                b,
                IrradianceVolume {
                    data: Some("scenes/main.2.irradiance".into()),
                    ..IrradianceVolume::default()
                },
            )
            .unwrap();
        assert_eq!(count_volumes(&world), (2, 1));
        world.insert(b, ember_runtime::core::Inactive {}).unwrap();
        assert_eq!(count_volumes(&world), (1, 0));
    }
}
