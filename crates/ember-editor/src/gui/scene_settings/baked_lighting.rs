//! Baked lighting: the scene's irradiance volumes, the button that bakes
//! them all, how each is relit at run time (Static, On Light Change,
//! Realtime: the same field as the inspector's, listed here so dynamic GI is
//! found where the other lighting settings are), and the budget of the
//! dynamic ones. The volumes themselves are
//! components (their probes, bounces, data and update mode are edited in the
//! inspector); the section is here because "bake the lighting" is a
//! scene-wide operation that people look for next to the other lighting
//! settings, and the dynamic volumes' budget is shared by all of them. The
//! bake runs through the shared
//! [`super::super::commands::Command::BakeLighting`], so the button, the menu
//! and the palette agree on when it is available.

use egui::{RichText, Ui};
use ember_runtime::core::World;
use ember_runtime::core::lighting::{
    GiUpdate, IrradianceVolume, LightingQuality, MAX_GI_BLEND_TIME, MAX_RELIGHT_PROBES_PER_FRAME,
    MAX_SURFACE_CAPTURES_PER_FRAME,
};

use super::super::icons;
use super::super::lighting_ui;
use super::super::prop_rows;
use super::super::theme::PALETTE;
use super::super::widgets;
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

/// Active volumes of `world` that are relit while the game runs.
fn count_dynamic(world: &World) -> usize {
    crate::core::lighting::active_volumes(world)
        .iter()
        .filter(|id| {
            world
                .get::<IrradianceVolume>(**id)
                .is_some_and(|v| v.update != GiUpdate::Static)
        })
        .count()
}

/// The line over the volumes' Update rows.
pub fn dynamic_summary(total: usize, dynamic: usize) -> String {
    match (total, dynamic) {
        (0, _) => "Dynamic volumes relight while the game runs, from the scene's lights.".into(),
        (_, 0) => "No volume is relit at run time: On Light Change relights after a light changes, Realtime all the time (moving lights and geometry).".into(),
        (_, n) => format!("{n} relit at run time"),
    }
}

/// One row per active volume choosing its Update mode (and a button that
/// selects it).
fn volume_update_rows(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) {
    let names: Vec<&str> = GiUpdate::ALL.iter().map(|m| m.label()).collect();
    for id in crate::core::lighting::active_volumes(ctx.world) {
        let Some(update) = ctx.world.get::<IrradianceVolume>(id).map(|v| v.update) else {
            continue;
        };
        let mut index = GiUpdate::ALL.iter().position(|m| *m == update).unwrap_or(0);
        let label = ctx.world.name(id);
        let mut select = false;
        let changed = widgets::row_with_tip(
            u,
            &label,
            Some(
                "How this volume is relit while the game runs (its inspector's Update field). Static: the bake only. On Light Change: baked again over a few frames after a light reaching it changes. Realtime: baked again all the time, so moving lights and geometry show up.",
            ),
            |u| {
                let changed = widgets::combo(u, ("scene_gi_update", id.0), &mut index, &names);
                select = u
                    .small_button(icons::CURSOR_CLICK)
                    .on_hover_text("Select the volume")
                    .clicked();
                changed
            },
        );
        if changed && let Some(mode) = GiUpdate::ALL.get(index) {
            ctx.actions.push(PanelAction::SetVolumeUpdate(id, *mode));
        }
        if select {
            ctx.actions.push(PanelAction::Select(id));
        }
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
    prop_rows::subheading(u, "Dynamic volumes");
    let dynamic = count_dynamic(ctx.world);
    u.label(
        RichText::new(dynamic_summary(total, dynamic))
            .small()
            .color(PALETTE.text_dim),
    );
    volume_update_rows(u, ctx);
    dynamic_gi_quality_row(u, ctx, dynamic);
    let d = &ctx.defaults.environment.dynamic_gi;
    let s = &mut ctx.settings.environment.dynamic_gi;
    let mut c = prop_rows::drag_u32(
        u,
        "Probes per frame",
        "Probes the dynamic volumes light again per frame, together, served in turn. Each costs a few microseconds of GPU time (its captured surfaces are shaded again); a relight of a volume takes its usable probes times its bounces divided by this many frames. 0 pauses them.",
        &mut s.probes_per_frame,
        d.probes_per_frame,
        0..=MAX_RELIGHT_PROBES_PER_FRAME,
    );
    c |= prop_rows::drag_u32(
        u,
        "Surface captures per frame",
        "Probes per frame that capture what they see (six small renders of the scene each, about a bake's probe), together. Every probe captures once before its volume's first relight; Realtime volumes keep capturing them again in turn, so moving geometry shows up. 0 pauses captures.",
        &mut s.captures_per_frame,
        d.captures_per_frame,
        0..=MAX_SURFACE_CAPTURES_PER_FRAME,
    );
    c |= prop_rows::drag(
        u,
        "Blend time",
        "Seconds over which a finished relight's light replaces the old one (the time constant of a smooth fade; 0 switches at once).",
        &mut s.blend_time,
        d.blend_time,
        0.05,
        0.0..=MAX_GI_BLEND_TIME,
        " s",
    );
    c
}

/// What preset `q` sets, for its button's tooltip.
fn preset_tip(q: LightingQuality) -> String {
    let b = q.dynamic_gi();
    let v = q.dynamic_volume();
    format!(
        "{} probes relit and {} captured per frame, a {} s fade; dynamic volumes: {} bounce{}, {}² captures, {}; a new level-wide volume: probes every {} m",
        b.probes_per_frame,
        b.captures_per_frame,
        b.blend_time,
        v.bounces,
        if v.bounces == 1 { "" } else { "s" },
        v.resolution,
        match v.update {
            GiUpdate::OnLightChange => "relit after a light changes (free while nothing does)",
            _ => "relit all the time (moving objects show too)",
        },
        v.spacing
    )
}

/// The dynamic GI quality presets (budget, and each dynamic volume's bounces and capture
/// size; see [`LightingQuality::dynamic_gi`]) and, without a dynamic volume, one click to
/// cover the whole level.
fn dynamic_gi_quality_row(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>, dynamic: usize) {
    let current = ctx.settings.environment.dynamic_gi.preset();
    u.add_enabled_ui(!ctx.playing, |u| {
        u.horizontal_wrapped(|u| {
            u.label("Quality")
                .on_hover_text("Presets of the relight budget below and of every dynamic volume's bounces and capture size. Costs measured on a large level are in the renderer docs (Dynamic GI quality).");
            for q in LightingQuality::ALL {
                if u.selectable_label(current == Some(q), q.label())
                    .on_hover_text(preset_tip(q))
                    .clicked()
                    && current != Some(q)
                {
                    ctx.actions.push(PanelAction::DynamicGiQuality(q));
                }
            }
            if current.is_none() {
                u.label(RichText::new("Custom").small().color(PALETTE.text_dim));
            }
        });
        if dynamic == 0 {
            let q = current.unwrap_or_default();
            if widgets::icon_text_button(u, icons::PLUS, "Add dynamic GI for the whole level")
                .on_hover_text(format!(
                    "Bounce light from everything around, also off screen, that follows moving lights (and, above Low, moving objects) while the game runs: a dynamic irradiance volume fitted to the scene's bounds (probes every {} m, {} quality). One undo step.",
                    q.dynamic_volume().spacing,
                    q.label()
                ))
                .clicked()
            {
                ctx.actions.push(PanelAction::AddDynamicGi(q));
            }
        }
    });
}

/// The section.
pub const SECTION: Section = Section {
    id: "baked_lighting",
    title: "Baked Lighting",
    icon: icons::LIGHTBULB,
    keywords: "irradiance probes gi global illumination bounce bake volume indirect dynamic realtime relight lumen ddgi off-screen offscreen quality preset",
    owns: &["environment.dynamic_gi"],
    enabled: None,
    default_open: false,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_tips_name_what_they_set() {
        let tip = preset_tip(LightingQuality::High);
        assert!(tip.starts_with("4096 probes relit and 4 captured"), "{tip}");
        assert!(tip.contains("3 bounces, 16² captures"), "{tip}");
        assert!(preset_tip(LightingQuality::Low).contains("1 bounce,"));
    }

    #[test]
    fn summary_counts_volumes_and_bakes() {
        assert_eq!(volumes_summary(2, 1), "2 irradiance volumes, 1 baked");
        assert_eq!(volumes_summary(1, 0), "1 irradiance volume, not baked");
        assert_eq!(volumes_summary(1, 1), "1 irradiance volume, baked");
        assert!(volumes_summary(0, 0).starts_with("No irradiance volume"));
        assert_eq!(dynamic_summary(3, 2), "2 relit at run time");
        assert!(dynamic_summary(1, 0).contains("Realtime"));
        assert!(dynamic_summary(0, 0).starts_with("Dynamic volumes"));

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
        assert_eq!(count_dynamic(&world), 0);
        world.get_mut::<IrradianceVolume>(a).unwrap().update = GiUpdate::Realtime;
        assert_eq!(count_dynamic(&world), 1);
        world.insert(b, ember_runtime::core::Inactive {}).unwrap();
        assert_eq!(count_volumes(&world), (1, 0));
        world.insert(a, ember_runtime::core::Inactive {}).unwrap();
        assert_eq!(count_dynamic(&world), 0, "inactive volumes are not relit");
    }
}
