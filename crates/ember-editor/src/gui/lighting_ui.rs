//! Inspector and scene-settings sections of the lighting features: irradiance volumes
//! (with the bake button and its progress), area lights, volumetric fog and screen-space
//! reflections.
//!
//! These get hand-made rows instead of the generic JSON form because the values need
//! context to be usable: a volume's probe budget and bake state, an area light's size and
//! intensity in light units, which fog and reflection settings matter for quality versus
//! cost. Kept in their own file so the inspector and the scene settings panel only call
//! in; the text that summarises a volume or a bake is plain functions, tested without a
//! UI.

use egui::{RichText, Ui};
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::lighting::{
    AreaLight, AreaLightShape, BAKE_RESOLUTION_RANGE, IrradianceVolume, LightingQuality,
    MAX_BAKE_BOUNCES, MAX_PROBES_PER_AXIS, ScreenSpaceReflectionSettings, VolumetricFogSettings,
};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{EntityId, World};
use serde_json::Value as Json;

use super::commands::Command;
use super::icons;
use super::light_units::{self, LightQuantity};
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};
use crate::core::{BakeState, EditorCore};

/// Title, icon, category and description of the lighting components (for the inspector
/// headers and the "Add Component" menu).
pub fn component_info(
    kind: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    match kind {
        "irradiance_volume" => Some((
            "Irradiance Volume",
            icons::CUBE_TRANSPARENT,
            "Rendering",
            "Baked bounce light: a grid of light probes that lights everything inside its box (bake it after building the room).",
        )),
        "area_light" => Some((
            "Area Light",
            icons::SQUARE,
            "Rendering",
            "Soft light from a rectangle or disc (windows, light panels, screens). Faces the entity's -Z.",
        )),
        _ => None,
    }
}

/// One line about what the volume will bake: probes, spacing and capture work.
pub fn probe_summary(v: &IrradianceVolume) -> String {
    let [x, y, z] = v.probe_counts_clamped();
    let total = x * y * z;
    let size = v.size_clamped();
    let spacing = (size / Vec3::new(x as f32, y as f32, z as f32)).min_element();
    format!(
        "{x} × {y} × {z} = {total} probes, {spacing:.2} m apart · {} captures",
        total * v.bounces_clamped()
    )
}

/// What the bake status says about volume `id` (`None` when the status is about
/// another volume or there is nothing to say).
pub fn bake_status_text(state: &BakeState, id: EntityId) -> Option<String> {
    match state {
        BakeState::Queued { entity } if *entity == id => Some("Waiting to bake…".into()),
        BakeState::Running {
            entity,
            done,
            total,
        } if *entity == id => Some(format!("Baking: {done} / {total} probe captures")),
        BakeState::Finished { entity, path } if *entity == id => Some(format!("Baked to {path}")),
        BakeState::Failed { entity, message } if *entity == id => {
            Some(format!("Bake failed: {message}"))
        }
        BakeState::Cancelled { entity } if *entity == id => Some("Bake cancelled".into()),
        _ => None,
    }
}

/// Whether `world` has an active irradiance volume to bake.
pub fn can_bake(world: &World) -> bool {
    !crate::core::lighting::active_volumes(world).is_empty()
}

/// Colour of an irradiance volume's helper box.
pub const IRRADIANCE_HELPER_COLOR: Vec4 = Vec4::new(1.0, 0.85, 0.35, 0.9);
/// Colour of an area light's outline.
pub const AREA_LIGHT_HELPER_COLOR: Vec4 = Vec4::new(1.0, 0.95, 0.6, 0.95);

/// Wire boxes the scene view draws around a selected irradiance volume (its box) or area
/// light (its flat panel, with a short stub towards the side it lights), as
/// `(min, max, color)` in the entity's local space.
pub fn helper_boxes(world: &World, id: EntityId) -> Vec<(Vec3, Vec3, Vec4)> {
    let mut out = Vec::new();
    if let Some(v) = world.get::<IrradianceVolume>(id) {
        let half = v.size_clamped() * 0.5;
        out.push((-half, half, IRRADIANCE_HELPER_COLOR));
    }
    if let Some(l) = world.get::<AreaLight>(id).map(|l| l.sanitized()) {
        let half = Vec3::new(l.width * 0.5, l.height * 0.5, 0.0);
        out.push((-half, half, AREA_LIGHT_HELPER_COLOR));
        // A thin box in front of the panel shows which way it emits.
        let depth = 0.1 * l.width.min(l.height).max(0.05);
        out.push((
            Vec3::new(-0.02, -0.02, -depth),
            Vec3::new(0.02, 0.02, 0.0),
            AREA_LIGHT_HELPER_COLOR,
        ));
    }
    out
}

/// Picks one of `options` in a combo row; returns true when the value changed.
fn enum_row<T: Copy + PartialEq>(
    u: &mut Ui,
    label: &str,
    tip: &str,
    id: (&str, u64),
    value: &mut T,
    options: &[(T, &str)],
) -> bool {
    let mut idx = options.iter().position(|(v, _)| v == value).unwrap_or(0);
    let names: Vec<&str> = options.iter().map(|(_, n)| *n).collect();
    let changed = row_with_tip(u, label, Some(tip), |u| {
        widgets::combo(u, id, &mut idx, &names)
    });
    if changed && let Some((v, _)) = options.get(idx) {
        *value = *v;
    }
    changed
}

fn quality_options() -> Vec<(LightingQuality, &'static str)> {
    LightingQuality::ALL
        .iter()
        .map(|q| (*q, q.label()))
        .collect()
}

/// The irradiance volume section. Returns whether it changed, and a command when one of
/// its buttons was pressed (bake, cancel).
pub fn irradiance_volume_ui(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> (bool, Option<Command>) {
    let Ok(mut v) = serde_json::from_value::<IrradianceVolume>(json.clone()) else {
        return (
            reflect::edit_object(u, "irradiance_volume", json, ctx),
            None,
        );
    };
    let mut c = false;
    c |= row_with_tip(
        u,
        "Size",
        Some(
            "Full size of the box (follows the entity's rotation and scale). Keep it just inside the room.",
        ),
        |u| widgets::vec3_fields(u, &mut v.size, 0.05),
    );
    c |= row_with_tip(
        u,
        "Probes",
        Some(
            "Probes along x, y and z. More probes catch smaller light changes; each one is six small renders per bounce while baking.",
        ),
        |u| {
            let mut changed = false;
            for (axis, n) in ["x", "y", "z"].iter().zip(v.probe_counts.iter_mut()) {
                changed |= u
                    .add(
                        egui::DragValue::new(n)
                            .range(1..=MAX_PROBES_PER_AXIS)
                            .prefix(format!("{axis} ")),
                    )
                    .changed();
            }
            changed
        },
    );
    u.label(
        RichText::new(probe_summary(&v))
            .small()
            .color(PALETTE.text_faint),
    );
    c |= row_with_tip(
        u,
        "Bounces",
        Some(
            "1 bakes light bounced once off the lit surfaces; each extra bounce carries it one more surface into the room.",
        ),
        |u| {
            u.add(egui::DragValue::new(&mut v.bounces).range(1..=MAX_BAKE_BOUNCES))
                .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Capture size",
        Some(
            "Cube face size of each probe's capture while baking. Diffuse light is smooth: 16–32 is plenty.",
        ),
        |u| {
            u.add(
                egui::DragValue::new(&mut v.resolution)
                    .range(BAKE_RESOLUTION_RANGE.0..=BAKE_RESOLUTION_RANGE.1)
                    .suffix(" px"),
            )
            .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Intensity",
        Some("Brightness of the baked light."),
        |u| widgets::drag_f32(u, &mut v.intensity, 0.02, 0.0..=64.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Blend distance",
        Some(
            "Distance inside the box over which the volume fades in over the sky's light (0 = hard edge).",
        ),
        |u| widgets::drag_f32(u, &mut v.blend_distance, 0.05, 0.0..=1000.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Priority",
        Some("Where volumes overlap, the higher priority wins (then the smaller box)."),
        |u| u.add(egui::DragValue::new(&mut v.priority)).changed(),
    );
    c |= row_with_tip(
        u,
        "Auto normal bias",
        Some(
            "Offset shading points by a quarter of the probe spacing, which keeps dark probes behind a wall from leaking onto it.",
        ),
        |u| u.checkbox(&mut v.auto_normal_bias, "").changed(),
    );
    if !v.auto_normal_bias {
        c |= row_with_tip(
            u,
            "Normal bias",
            Some(
                "How far shading points move along their normal before the probes are read (world units).",
            ),
            |u| widgets::drag_f32(u, &mut v.normal_bias, 0.01, 0.0..=100.0).changed(),
        );
    }
    let data = v.data.clone().unwrap_or_default();
    row_with_tip(
        u,
        "Baked data",
        Some("The .irradiance file holding the baked probes (written next to the scene by Bake)."),
        |u| {
            if data.is_empty() {
                u.label(RichText::new("Not baked").color(PALETTE.text_faint));
            } else {
                u.label(RichText::new(&data).small());
            }
        },
    );
    let state = core.irradiance_bake_state();
    let mut cmd = None;
    if let Some(fraction) = state.fraction() {
        u.add(egui::ProgressBar::new(fraction).show_percentage());
    }
    if let Some(text) = bake_status_text(state, id) {
        let color = if matches!(state, BakeState::Failed { .. }) {
            PALETTE.error
        } else {
            PALETTE.text_dim
        };
        u.label(RichText::new(text).small().color(color));
    }
    u.horizontal(|u| {
        if state.is_active() {
            if widgets::icon_text_button(u, icons::STOP, "Cancel bake")
                .on_hover_text("Stop baking (files already written stay).")
                .clicked()
            {
                cmd = Some(Command::CancelLightingBake);
            }
        } else if widgets::icon_text_button(u, icons::LIGHTBULB, "Bake lighting")
            .on_hover_text(
                "Bake every irradiance volume of the scene: each probe renders the scene around it. Bake again after changing the level or its lights.",
            )
            .clicked()
        {
            cmd = Some(Command::BakeLighting);
        }
    });
    if c && let Ok(j) = serde_json::to_value(&v) {
        *json = j;
    }
    (c, cmd)
}

/// The area light section. Returns whether it changed.
pub fn area_light_ui(u: &mut Ui, id: EntityId, json: &mut Json, ctx: &mut FieldCtx<'_>) -> bool {
    let Ok(mut l) = serde_json::from_value::<AreaLight>(json.clone()) else {
        return reflect::edit_object(u, "area_light", json, ctx);
    };
    let shapes: Vec<(AreaLightShape, &str)> = AreaLightShape::ALL
        .iter()
        .map(|s| (*s, s.label()))
        .collect();
    let mut c = enum_row(
        u,
        "Shape",
        "A rectangle, or an ellipse inscribed in it (a disc when width and height match).",
        ("area_shape", id.0),
        &mut l.shape,
        &shapes,
    );
    c |= row_with_tip(
        u,
        "Width",
        Some("Along the entity's x axis (scaled by the entity)."),
        |u| widgets::drag_f32(u, &mut l.width, 0.02, 0.001..=10_000.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Height",
        Some("Along the entity's y axis (scaled by the entity)."),
        |u| widgets::drag_f32(u, &mut l.height, 0.02, 0.001..=10_000.0).changed(),
    );
    c |= widgets::color3_row(u, "Color", &mut l.color);
    c |= light_units::intensity_row(u, LightQuantity::LuminousIntensity, &mut l.intensity);
    c |= row_with_tip(
        u,
        "Range",
        Some("The light fades to zero at this distance (world units)."),
        |u| widgets::drag_f32(u, &mut l.range, 0.1, 0.0..=10_000.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Two-sided",
        Some("Emit from both faces (a lamp shade) instead of only towards -Z (a window, a panel)."),
        |u| u.checkbox(&mut l.two_sided, "").changed(),
    );
    c |= row_with_tip(
        u,
        "Use temperature",
        Some("Tint the light by the black-body color of a temperature."),
        |u| u.checkbox(&mut l.use_temperature, "").changed(),
    );
    if l.use_temperature {
        c |= row_with_tip(
            u,
            "Temperature",
            Some("Kelvin: 2700 is a warm bulb, 6500 daylight, 10000 a blue sky."),
            |u| widgets::drag_f32(u, &mut l.temperature, 10.0, 1000.0..=40000.0).changed(),
        );
    }
    widgets::hint(
        u,
        "Area lights cast no shadows; bake an irradiance volume to get their bounce light.",
    );
    if c && let Ok(j) = serde_json::to_value(l) {
        *json = j;
    }
    c
}

/// What a Scene Settings section shows in its header and searches by. The panel's
/// section registry builds its entries from these (one line each), so the lighting
/// sections carry their metadata next to their rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionInfo {
    /// Stable identifier.
    pub id: &'static str,
    /// Card title.
    pub title: &'static str,
    /// Card icon.
    pub icon: &'static str,
    /// Extra search words.
    pub keywords: &'static str,
    /// JSON paths in `SceneSettings` the section draws.
    pub owns: &'static [&'static str],
    /// Tooltip of the header's enable switch (`None`: the section has none).
    pub enable_tip: Option<&'static str>,
}

/// The volumetric fog section ([`volumetric_fog_section`]).
pub const VOLUMETRIC_FOG_SECTION: SectionInfo = SectionInfo {
    id: "volumetric_fog",
    title: "Volumetric Fog",
    icon: icons::CLOUD,
    keywords: "light shafts god rays haze scattering froxel density anisotropy",
    owns: &["environment.volumetric_fog"],
    enable_tip: Some(
        "Fog lit by the sun and lights with their shadows: light shafts. Costs a few milliseconds a frame on mid-range GPUs; see the renderer docs.",
    ),
};

/// The screen-space reflections section ([`ssr_section`]).
pub const SSR_SECTION: SectionInfo = SectionInfo {
    id: "ssr",
    title: "Screen-space Reflections",
    icon: icons::DROP,
    keywords: "ssr reflections mirror glossy puddles roughness",
    owns: &["environment.ssr"],
    enable_tip: Some(
        "Smooth surfaces reflect what is on screen, moving objects included; reflection probes and the sky fill in what the screen does not show.",
    ),
};

/// The baked lighting section ([`baked_lighting_section`]): no settings of its own, the
/// scene's irradiance volumes and the bake button.
pub const BAKED_LIGHTING_SECTION: SectionInfo = SectionInfo {
    id: "baked_lighting",
    title: "Baked Lighting",
    icon: icons::LIGHTBULB,
    keywords: "irradiance probes gi global illumination bounce bake volume",
    owns: &[],
    enable_tip: None,
};

/// Volumetric fog rows over the scene settings (a Scene Settings section body).
pub fn volumetric_fog_section(u: &mut Ui, settings: &mut SceneSettings) -> bool {
    volumetric_fog_rows(u, &mut settings.environment.volumetric_fog)
}

/// Screen-space reflection rows over the scene settings (a Scene Settings section
/// body).
pub fn ssr_section(u: &mut Ui, settings: &mut SceneSettings) -> bool {
    ssr_rows(u, &mut settings.environment.ssr)
}

/// The scene's irradiance volumes with the bake button and progress (a Scene Settings
/// section body). Changes no setting; a pressed button is pushed to `actions`.
pub fn baked_lighting_section(
    u: &mut Ui,
    world: &World,
    state: &BakeState,
    actions: &mut Vec<Command>,
) -> bool {
    let volumes = crate::core::lighting::active_volumes(world);
    let baked = volumes
        .iter()
        .filter(|id| {
            world
                .get::<IrradianceVolume>(**id)
                .is_some_and(|v| v.data.as_deref().is_some_and(|d| !d.is_empty()))
        })
        .count();
    u.label(RichText::new(volumes_summary(volumes.len(), baked)).small());
    if let Some(fraction) = state.fraction() {
        u.add(egui::ProgressBar::new(fraction).show_percentage());
    }
    if let Some(entity) = bake_state_entity(state)
        && let Some(text) = bake_status_text(state, entity)
    {
        u.label(RichText::new(text).small().color(PALETTE.text_dim));
    }
    u.horizontal(|u| {
        if state.is_active() {
            if widgets::icon_text_button(u, icons::STOP, "Cancel bake").clicked() {
                actions.push(Command::CancelLightingBake);
            }
        } else if u
            .add_enabled(
                !volumes.is_empty(),
                egui::Button::new(format!("{}  Bake lighting", icons::LIGHTBULB)),
            )
            .on_hover_text(
                "Bake every irradiance volume of the scene (add one with Add Component, Rendering).",
            )
            .clicked()
        {
            actions.push(Command::BakeLighting);
        }
    });
    false
}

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

/// The entity a bake status is about.
fn bake_state_entity(state: &BakeState) -> Option<EntityId> {
    match state {
        BakeState::Idle => None,
        BakeState::Queued { entity }
        | BakeState::Running { entity, .. }
        | BakeState::Finished { entity, .. }
        | BakeState::Failed { entity, .. }
        | BakeState::Cancelled { entity } => Some(*entity),
    }
}

/// The volumetric fog rows of the scene settings. Returns whether one changed.
///
/// The enable switch is not among the rows: the scene settings panel shows it in the
/// section header (see [`VOLUMETRIC_FOG_SECTION`]).
pub fn volumetric_fog_rows(u: &mut Ui, f: &mut VolumetricFogSettings) -> bool {
    let mut c = row_with_tip(
        u,
        "Density",
        Some("How thick the fog is (0.01 a light haze, 0.1 a thick fog)."),
        |u| widgets::drag_f32(u, &mut f.density, 0.001, 0.0..=10.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Height falloff",
        Some("How fast the fog thins above its base height (0 = the same everywhere)."),
        |u| widgets::drag_f32(u, &mut f.height_falloff, 0.005, 0.0..=10.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Base height",
        Some("Below this height the fog has its full density."),
        |u| widgets::drag_f32(u, &mut f.base_height, 0.1, -100_000.0..=100_000.0).changed(),
    );
    c |= widgets::color3_row(u, "Color", &mut f.albedo);
    c |= widgets::slider_row(u, "Forward scattering", &mut f.anisotropy, -0.95..=0.95);
    c |= row_with_tip(
        u,
        "Distance",
        Some(
            "Fog is computed up to this distance from the camera; the distance fog covers what lies beyond.",
        ),
        |u| widgets::drag_f32(u, &mut f.distance, 0.5, 1.0..=10_000.0).changed(),
    );
    c |= widgets::slider_row(u, "Sunlight", &mut f.sun_intensity, 0.0..=8.0);
    c |= widgets::slider_row(
        u,
        "Point & spot lights",
        &mut f.local_light_intensity,
        0.0..=8.0,
    );
    c |= widgets::slider_row(u, "Ambient light", &mut f.ambient_intensity, 0.0..=8.0);
    c |= enum_row(
        u,
        "Quality",
        "Resolution of the fog grid: Low is fastest, High has the sharpest shafts.",
        ("vfog_quality", 0),
        &mut f.quality,
        &quality_options(),
    );
    c |= row_with_tip(
        u,
        "Temporal",
        Some("Blend with previous frames for smooth shafts (fast-moving lights trail slightly)."),
        |u| u.checkbox(&mut f.temporal, "").changed(),
    );
    c
}

/// The screen-space reflection rows of the scene settings. Returns whether one changed.
///
/// The enable switch is not among the rows: the scene settings panel shows it in the
/// section header (see [`SSR_SECTION`]).
pub fn ssr_rows(u: &mut Ui, s: &mut ScreenSpaceReflectionSettings) -> bool {
    let mut c = enum_row(
        u,
        "Quality",
        "Length of the reflection traces: Low is fastest, High reaches furthest.",
        ("ssr_quality", 0),
        &mut s.quality,
        &quality_options(),
    );
    c |= widgets::slider_row(u, "Intensity", &mut s.intensity, 0.0..=1.0);
    c |= row_with_tip(
        u,
        "Max roughness",
        Some(
            "Rougher surfaces keep only the probe and sky reflections; reflections fade out approaching it.",
        ),
        |u| {
            u.add(widgets::slider(&mut s.max_roughness, 0.0..=1.0))
                .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Max distance",
        Some("Longest reflection ray (world units)."),
        |u| widgets::drag_f32(u, &mut s.max_distance, 0.5, 0.1..=10_000.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Thickness",
        Some(
            "How far a ray may pass behind a surface and still hit it: larger closes gaps, smaller avoids smearing.",
        ),
        |u| widgets::drag_f32(u, &mut s.thickness, 0.01, 0.001..=1000.0).changed(),
    );
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_have_inspector_info() {
        for kind in ["irradiance_volume", "area_light"] {
            let (title, _, category, description) = component_info(kind).unwrap();
            assert!(!title.is_empty() && !description.is_empty());
            assert_eq!(category, "Rendering");
        }
        assert!(component_info("point_light").is_none());
    }

    #[test]
    fn probe_summary_counts_probes_spacing_and_work() {
        let v = IrradianceVolume {
            size: Vec3::new(8.0, 4.0, 8.0),
            probe_counts: [4, 2, 4],
            bounces: 2,
            ..IrradianceVolume::default()
        };
        assert_eq!(
            probe_summary(&v),
            "4 × 2 × 4 = 32 probes, 2.00 m apart · 64 captures"
        );
    }

    #[test]
    fn bake_status_is_shown_on_its_volume_only() {
        let a = EntityId(1);
        let b = EntityId(2);
        let running = BakeState::Running {
            entity: a,
            done: 3,
            total: 10,
        };
        assert_eq!(
            bake_status_text(&running, a).as_deref(),
            Some("Baking: 3 / 10 probe captures")
        );
        assert_eq!(bake_status_text(&running, b), None);
        let failed = BakeState::Failed {
            entity: b,
            message: "no GPU".into(),
        };
        assert_eq!(
            bake_status_text(&failed, b).as_deref(),
            Some("Bake failed: no GPU")
        );
        assert_eq!(bake_status_text(&BakeState::Idle, a), None);
    }

    #[test]
    fn selected_volumes_and_area_lights_show_helpers() {
        let mut world = World::new();
        let volume = world.spawn_named("GI");
        world
            .insert(
                volume,
                IrradianceVolume {
                    size: Vec3::new(4.0, 2.0, 6.0),
                    ..IrradianceVolume::default()
                },
            )
            .unwrap();
        let boxes = helper_boxes(&world, volume);
        assert_eq!(
            boxes,
            vec![(
                Vec3::new(-2.0, -1.0, -3.0),
                Vec3::new(2.0, 1.0, 3.0),
                IRRADIANCE_HELPER_COLOR
            )]
        );
        let panel = world.spawn_named("Panel");
        world.insert(panel, AreaLight::default()).unwrap();
        let boxes = helper_boxes(&world, panel);
        assert_eq!(boxes[0].1, Vec3::new(1.0, 0.5, 0.0));
        assert!(boxes[1].0.z < 0.0, "the stub points to -Z");
        let plain = world.spawn_named("Plain");
        assert!(helper_boxes(&world, plain).is_empty());
    }

    #[test]
    fn baking_needs_an_active_volume() {
        let mut world = World::new();
        assert!(!can_bake(&world));
        let id = world.spawn_named("GI");
        world.insert(id, IrradianceVolume::default()).unwrap();
        assert!(can_bake(&world));
        world.insert(id, ember_runtime::core::Inactive {}).unwrap();
        assert!(!can_bake(&world));
    }

    #[test]
    fn sections_draw_and_report_no_change_when_untouched() {
        let ctx = egui::Context::default();
        let mut fog = VolumetricFogSettings {
            enabled: true,
            ..VolumetricFogSettings::default()
        };
        let mut ssr = ScreenSpaceReflectionSettings {
            enabled: true,
            ..ScreenSpaceReflectionSettings::default()
        };
        let mut changed = true;
        let mut settings = SceneSettings::default();
        let mut actions = Vec::new();
        let world = World::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |u| {
            changed = volumetric_fog_rows(u, &mut fog)
                | ssr_rows(u, &mut ssr)
                | volumetric_fog_section(u, &mut settings)
                | ssr_section(u, &mut settings)
                | baked_lighting_section(u, &world, &BakeState::Idle, &mut actions);
        });
        out.textures_delta.clear();
        assert!(!changed);
        assert!(actions.is_empty());
        assert_eq!(fog.density, VolumetricFogSettings::default().density);
        assert_eq!(settings, SceneSettings::default());
    }

    #[test]
    fn section_metadata_names_real_settings() {
        let root = serde_json::to_value(SceneSettings::default()).unwrap();
        for s in [VOLUMETRIC_FOG_SECTION, SSR_SECTION, BAKED_LIGHTING_SECTION] {
            for path in s.owns {
                assert!(
                    path.split('.').try_fold(&root, |v, k| v.get(k)).is_some(),
                    "{path}"
                );
            }
        }
        assert_eq!(volumes_summary(2, 1), "2 irradiance volumes, 1 baked");
        assert_eq!(volumes_summary(1, 0), "1 irradiance volume, not baked");
        assert!(volumes_summary(0, 0).starts_with("No irradiance volume"));
    }
}
