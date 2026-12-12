//! Inspector sections of the lighting components (irradiance volumes with the bake button
//! and its progress, area lights), their scene-view helpers, and the bake controls the
//! Scene Settings "Baked Lighting" section shares with the inspector.
//!
//! These get hand-made rows instead of the generic JSON form because the values need
//! context to be usable: a volume's probe budget and bake state, an area light's size and
//! intensity in light units. Kept in their own file so the inspector and the scene
//! settings panel only call in; the text that summarises a volume or a bake, and whether
//! a bake can start, are plain functions tested without a UI. (Volumetric fog and
//! screen-space reflections are scene settings: `scene_settings/volumetric_fog.rs` and
//! `scene_settings/reflections.rs`.)

use std::time::Duration;

use egui::{RichText, Ui};
use ember_runtime::core::glam::{Mat4, Vec3, Vec4};
use ember_runtime::core::lighting::{
    AreaLight, AreaLightShape, BAKE_RESOLUTION_RANGE, GiUpdate, IrradianceVolume, MAX_BAKE_BOUNCES,
    MAX_PROBES_PER_AXIS,
};
use ember_runtime::core::{EntityId, World};
use serde_json::Value as Json;

use super::commands::Command;
use super::icons;
use super::light_units;
use super::reflect::{self, FieldCtx};
use super::render_tools::HelperBox;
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
        "light_profile" => Some((
            "IES Light Profile",
            icons::LIGHTBULB,
            "Rendering",
            "Shapes the point or spot light on this object like a real lamp, from a manufacturer's .ies file (downlights, wall washers, sconces).",
        )),
        "light_cookie" => Some((
            "Light Cookie",
            icons::FLASHLIGHT,
            "Rendering",
            "An image the spot light on this object projects (window frames, leaves, a logo), or that the sun tiles over the world (cloud shadows).",
        )),
        _ => None,
    }
}

/// Probe captures above which the inspector warns that a bake takes long: about a
/// minute on a fast desktop GPU for a light scene (the sandbox measured about 1.4 ms per
/// capture at 32² per face; see `docs/renderer.md`), much longer on integrated GPUs or
/// with heavy scenes and large capture sizes.
pub const LONG_BAKE_CAPTURES: u32 = 50_000;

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

/// A warning when the volume's bake will take long (see [`LONG_BAKE_CAPTURES`]).
pub fn bake_size_warning(v: &IrradianceVolume) -> Option<String> {
    let [x, y, z] = v.probe_counts_clamped();
    let captures = x * y * z * v.bounces_clamped();
    (captures > LONG_BAKE_CAPTURES).then(|| {
        format!(
            "Long bake: {captures} captures can take many minutes. Fewer probes or bounces bake faster; the bake runs in the background and shows its time left."
        )
    })
}

/// "about 2 min left" (rounded so it does not flicker every frame).
pub fn eta_text(eta: Duration) -> String {
    let s = eta.as_secs_f64().ceil() as u64;
    match s {
        0..=4 => "a few seconds left".into(),
        5..=59 => format!("about {} s left", s.div_ceil(5) * 5),
        60..=5399 => format!("about {} min left", s.div_ceil(60)),
        _ => format!("about {} h left", s.div_ceil(3600)),
    }
}

/// What the editor's bake queue looks like this frame (what the inspector and the Scene
/// Settings panel draw; see [`bake_view`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BakeView {
    /// The current or last bake.
    pub state: BakeState,
    /// Volumes waiting after the current one.
    pub queued: Vec<EntityId>,
    /// Estimated time left of the current volume.
    pub eta: Option<Duration>,
    /// The scene view's show flags (the comparison buttons under the bake button).
    pub show: crate::core::show_flags::ShowFlags,
    /// Screen-space GI is on in the scene.
    pub ssgi: bool,
}

impl BakeView {
    /// The progress of `id`'s bake (`None` unless `id` is the volume being baked).
    pub fn fraction_of(&self, id: EntityId) -> Option<f32> {
        match &self.state {
            BakeState::Queued { entity } | BakeState::Running { entity, .. } if *entity == id => {
                self.state.fraction()
            }
            _ => None,
        }
    }

    /// The volume the current or last bake is about.
    pub fn entity(&self) -> Option<EntityId> {
        match &self.state {
            BakeState::Idle => None,
            BakeState::Queued { entity }
            | BakeState::Running { entity, .. }
            | BakeState::Finished { entity, .. }
            | BakeState::Failed { entity, .. }
            | BakeState::Cancelled { entity } => Some(*entity),
        }
    }
}

/// The bake queue of `core`.
pub fn bake_view(core: &EditorCore) -> BakeView {
    BakeView {
        state: core.irradiance_bake_state().clone(),
        queued: core.queued_irradiance_bakes(),
        eta: core.irradiance_bake_eta(),
        show: core.show_flags(),
        ssgi: core.lighting_environment().ssgi.enabled,
    }
}

/// The status-bar text when the bake queue has ended, and whether it is an error: the
/// last volume's outcome replaces "Baking N irradiance volume(s)".
pub fn bake_outcome_status(state: &BakeState) -> (String, bool) {
    match state {
        BakeState::Finished { path, .. } => (format!("Lighting baked ({path})"), false),
        BakeState::Failed { message, .. } => (format!("Lighting bake failed: {message}"), true),
        BakeState::Cancelled { .. } => ("Lighting bake cancelled".into(), false),
        BakeState::Idle | BakeState::Queued { .. } | BakeState::Running { .. } => {
            ("Lighting bake ended".into(), false)
        }
    }
}

/// The note under the bake controls while screen-space GI is on and shown with the baked
/// GI: its bounce light adds to the bake's, and near the camera it can drown it out, so a
/// bake that seems to change nothing may just be hidden.
pub fn ssgi_note(view: &BakeView) -> Option<&'static str> {
    (view.ssgi && view.show.screen_space_gi && view.show.baked_gi).then_some(SSGI_NOTE)
}

/// What [`ssgi_note`] says.
pub const SSGI_NOTE: &str = "Screen-space GI is on: its bounce light adds to the baked light and near the camera can drown it out. Hide it to judge the bake on its own.";

/// Why "Bake lighting" cannot run now (`None`: it can). Shared by the command, the
/// inspector and the Scene Settings section, so they agree.
pub fn bake_blocked_reason(playing: bool, world: &World) -> Option<&'static str> {
    if playing {
        Some("Stop the game to bake: a bake captures the edited scene.")
    } else if !can_bake(world) {
        Some("Add an irradiance volume first (Add Component, Rendering).")
    } else {
        None
    }
}

/// What the bake status says about volume `id` (`None` when there is nothing to say
/// about it).
pub fn bake_status_text(view: &BakeView, id: EntityId) -> Option<String> {
    if view.queued.contains(&id) {
        return Some("Queued: bakes after the current volume".into());
    }
    match &view.state {
        BakeState::Queued { entity } if *entity == id => Some("Waiting to bake…".into()),
        BakeState::Running {
            entity,
            done,
            total,
        } if *entity == id => Some(match view.eta {
            Some(eta) => format!("Baking: {done} / {total} probe captures, {}", eta_text(eta)),
            None => format!("Baking: {done} / {total} probe captures"),
        }),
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

/// Wire boxes the scene view draws around a selected irradiance volume (its box, and
/// dashed outside it the band over which its light fades out), in the entity's local
/// space. Area lights draw [`area_light_segments`].
/// `scale` is the entity's world scale, which turns the world-unit blend distance into
/// local units.
pub fn helper_boxes(world: &World, id: EntityId, scale: Vec3) -> Vec<HelperBox> {
    let solid = |min, max, color| HelperBox {
        min,
        max,
        color,
        dashed: false,
    };
    let mut out = Vec::new();
    let volume = world
        .get::<IrradianceVolume>(id)
        .map(|v| (v.size_clamped(), v.blend_distance));
    if let Some((size, blend)) = volume {
        let half = size * 0.5;
        out.push(solid(-half, half, IRRADIANCE_HELPER_COLOR));
        let scale = Vec3::from_array(
            scale
                .abs()
                .to_array()
                .map(|c| if c.is_finite() && c > 1e-6 { c } else { 1.0 }),
        );
        let blend = if blend.is_finite() {
            blend.max(0.0)
        } else {
            0.0
        };
        if blend > 0.0 {
            let outer = half + Vec3::splat(blend) / scale;
            out.push(HelperBox {
                min: -outer,
                max: outer,
                color: IRRADIANCE_HELPER_COLOR * Vec4::new(1.0, 1.0, 1.0, 0.6),
                dashed: true,
            });
        }
    }
    out
}

/// The lines the scene view draws for a selected area light whose entity has the world
/// matrix `m`: its outline (rectangle or ellipse) and arrows showing which way it
/// shines (both ways when two-sided), from its centre and from the ends of the panel,
/// so the direction reads from any angle. Arrows are at least half a metre long and
/// grow with the panel, up to its range.
pub fn area_light_segments(m: Mat4, light: &AreaLight) -> Vec<(Vec3, Vec3)> {
    let l = light.sanitized();
    let mut out = Vec::new();
    let (hw, hh) = (l.width * 0.5, l.height * 0.5);
    let outline: Vec<Vec3> = match l.shape {
        AreaLightShape::Rectangle => vec![
            Vec3::new(-hw, -hh, 0.0),
            Vec3::new(hw, -hh, 0.0),
            Vec3::new(hw, hh, 0.0),
            Vec3::new(-hw, hh, 0.0),
        ],
        AreaLightShape::Disc => (0..32)
            .map(|i| {
                let a = i as f32 / 32.0 * std::f32::consts::TAU;
                Vec3::new(a.cos() * hw, a.sin() * hh, 0.0)
            })
            .collect(),
    };
    for (i, p) in outline.iter().enumerate() {
        let q = outline[(i + 1) % outline.len()];
        out.push((m.transform_point3(*p), m.transform_point3(q)));
    }
    let Some(dir) = m.transform_vector3(Vec3::NEG_Z).try_normalize() else {
        return out;
    };
    let size = m
        .transform_vector3(Vec3::new(l.width, 0.0, 0.0))
        .length()
        .max(m.transform_vector3(Vec3::new(0.0, l.height, 0.0)).length());
    let len = (size * 0.6).clamp(0.5, 3.0).min(l.range.max(0.1));
    // Where the arrows start: the centre, and the ends of the panel's long side.
    let along = if l.width >= l.height {
        Vec3::new(hw * 0.8, 0.0, 0.0)
    } else {
        Vec3::new(0.0, hh * 0.8, 0.0)
    };
    let starts = [Vec3::ZERO, along, -along];
    let sides: &[f32] = if l.two_sided { &[1.0, -1.0] } else { &[1.0] };
    for &side in sides {
        let d = dir * side;
        for (k, s) in starts.iter().enumerate() {
            let a = m.transform_point3(*s);
            let tip = a + d * if k == 0 { len } else { len * 0.5 };
            out.push((a, tip));
            if k == 0 {
                // An arrowhead on the centre arrow.
                let (u, v) = d.any_orthonormal_pair();
                let back = tip - d * (len * 0.2);
                for w in [u, -u, v, -v] {
                    out.push((back + w * (len * 0.08), tip));
                }
            }
        }
    }
    out
}

/// The status line, progress bar and Bake / Cancel button of the bake queue, for volume
/// `id` (the inspector) or for the whole scene (`None`, the Scene Settings section).
/// `blocked` is why a bake cannot start ([`bake_blocked_reason`]). Returns the command
/// of a pressed button.
pub fn bake_controls(
    u: &mut Ui,
    view: &BakeView,
    id: Option<EntityId>,
    blocked: Option<&str>,
) -> Option<Command> {
    let about = id.or(view.entity());
    // Only the volume being baked shows a progress bar: the others are queued.
    if let Some(fraction) = about.and_then(|e| view.fraction_of(e)) {
        u.add(egui::ProgressBar::new(fraction).show_percentage());
    }
    if let Some(text) = about.and_then(|e| bake_status_text(view, e)) {
        let failed =
            matches!(&view.state, BakeState::Failed { entity, .. } if Some(*entity) == about);
        let color = if failed {
            PALETTE.error
        } else {
            PALETTE.text_dim
        };
        let text = if id.is_none() && !view.queued.is_empty() {
            format!("{text} ({} more queued)", view.queued.len())
        } else {
            text
        };
        u.label(RichText::new(text).small().color(color));
    }
    let mut cmd = None;
    u.horizontal(|u| {
        if view.state.is_active() {
            if widgets::icon_text_button(u, icons::STOP, "Cancel bake")
                .on_hover_text("Stop baking (volumes already baked keep their light).")
                .clicked()
            {
                cmd = Some(Command::CancelLightingBake);
            }
        } else {
            let button = u.add_enabled(
                blocked.is_none(),
                egui::Button::new(format!("{}  Bake lighting", icons::LIGHTBULB)),
            );
            let button = match blocked {
                Some(reason) => button.on_disabled_hover_text(reason),
                None => button.on_hover_text(
                    "Bake every irradiance volume of the scene: each probe renders the scene around it. Bake again after changing the level or its lights.",
                ),
            };
            if button.clicked() {
                cmd = Some(Command::BakeLighting);
            }
        }
    });
    // Before and after: the scene view with and without the baked GI, and the bake on its
    // own without screen-space GI (View › Show has the same switches).
    u.horizontal_wrapped(|u| {
        u.label(RichText::new("Compare in the view").small().color(PALETTE.text_dim));
        let baked = Command::View(super::view_tools::ViewCmd::ShowBakedGi);
        if u.selectable_label(view.show.baked_gi, "Baked GI")
            .on_hover_text("Show the scene view with or without the light of irradiance volumes (before and after the bake). Edit view only.")
            .clicked()
        {
            cmd = Some(baked);
        }
        if view.ssgi {
            let ssgi = Command::View(super::view_tools::ViewCmd::ShowScreenSpaceGi);
            if u.selectable_label(view.show.screen_space_gi, "Screen-space GI")
                .on_hover_text("Show the scene view with or without screen-space GI: without it the baked GI shows on its own. Edit view only.")
                .clicked()
            {
                cmd = Some(ssgi);
            }
        }
    });
    // The note comes and goes with the toggles right above it: its space
    // stays while the scene has screen-space GI, so nothing below moves.
    if view.ssgi {
        prop_rows_note(u, ssgi_note(view));
    }
    cmd
}

/// [`ssgi_note`] in its reserved space (see [`super::prop_rows::reserved_note`]).
fn prop_rows_note(u: &mut Ui, note: Option<&'static str>) {
    super::prop_rows::reserved_note(
        u,
        note.map(|n| (n, PALETTE.warning)),
        &[SSGI_NOTE],
        egui::TextStyle::Small,
    );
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
    if let Some(warning) = bake_size_warning(&v) {
        u.label(RichText::new(warning).small().color(PALETTE.warning));
    }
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
            "Distance outside the box over which the volume's light fades into the sky's (0 = hard edge). The box itself gets the full baked light, so walls just inside it never see the sky.",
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
    let modes: Vec<(GiUpdate, &str)> = GiUpdate::ALL.iter().map(|m| (*m, m.label())).collect();
    c |= enum_row(
        u,
        "Update",
        "Static shows the baked light only. On Light Change bakes the volume again over a few frames after a light that reaches the box (or the sky) changes; Realtime bakes it again all the time. New light fades in when a relight ends; an unbaked dynamic volume starts black. Budget: Scene Settings ▸ Baked Lighting.",
        ("gi_update", id.0),
        &mut v.update,
        &modes,
    );
    let view = bake_view(core);
    let blocked = bake_blocked_reason(core.is_playing(), &core.world);
    let cmd = bake_controls(u, &view, Some(id), blocked);
    if c && let Ok(j) = serde_json::to_value(&v) {
        *json = j;
    }
    (c, cmd)
}

/// The area light section. Returns whether it changed.
/// Which light on the entity a profile or cookie applies to, or why none does:
/// `(applies, note)`.
pub fn light_texture_target(world: &World, id: EntityId, cookie: bool) -> (bool, &'static str) {
    let point = world.get::<ember_runtime::core::PointLight>(id).is_some();
    let spot = world.get::<ember_runtime::core::SpotLight>(id).is_some();
    let sun = world
        .get::<ember_runtime::core::DirectionalLight>(id)
        .is_some();
    match (cookie, point, spot, sun) {
        (false, _, true, _) => (
            true,
            "Shapes the spot light inside its cone; the light's intensity is the profile's peak.",
        ),
        (false, true, _, _) => (
            true,
            "Shapes the point light: the profile's 0° (nadir) points along the object's -Y (down at no rotation); rotate the object to aim it.",
        ),
        (false, ..) => (false, "Needs a Point Light or Spot Light on this object."),
        (true, _, true, _) => (
            true,
            "Projected through the spot light's cone: the image fills the square around the outer angle; turn the object around its axis to turn the image.",
        ),
        (true, _, _, true) => (
            true,
            "Tiled over the world along the sun's direction, one image per Size; move the object to slide it (animate the position for drifting clouds).",
        ),
        (true, true, ..) => (
            false,
            "Point lights take no cookie: use a Spot Light (or an IES profile to shape the point light).",
        ),
        (true, ..) => (
            false,
            "Needs a Spot Light or Directional Light on this object.",
        ),
    }
}

/// The IES profile section. Returns whether the component changed.
pub fn light_profile_ui(
    u: &mut Ui,
    world: &World,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let Ok(mut p) = serde_json::from_value::<ember_runtime::core::LightProfile>(json.clone())
    else {
        return reflect::edit_object(u, "light_profile", json, ctx);
    };
    let mut file = p.file();
    let c = row_with_tip(
        u,
        "Profile",
        Some(
            "An IES LM-63 photometric file (.ies), as lighting manufacturers publish them. Drop one here from the Assets panel.",
        ),
        |u| reflect::asset_field(u, ("light_profile", id.0), &mut file, &[".ies"], ctx),
    );
    let (applies, note) = light_texture_target(world, id, false);
    if applies {
        widgets::hint(u, note);
    } else {
        u.label(RichText::new(format!("{}  {note}", icons::WARNING)).color(PALETTE.warning));
    }
    if c {
        p.ies = file.unwrap_or_default();
        if let Ok(v) = serde_json::to_value(&p) {
            *json = v;
        }
    }
    c
}

/// The light cookie section. Returns whether the component changed.
pub fn light_cookie_ui(
    u: &mut Ui,
    world: &World,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let Ok(mut cookie) = serde_json::from_value::<ember_runtime::core::LightCookie>(json.clone())
    else {
        return reflect::edit_object(u, "light_cookie", json, ctx);
    };
    let mut file = cookie.file();
    let mut c = row_with_tip(
        u,
        "Image",
        Some(
            "A PNG or JPEG: white lets the light through, black blocks it, colours tint it (stained glass) and transparent pixels block it.",
        ),
        |u| {
            reflect::asset_field(
                u,
                ("light_cookie", id.0),
                &mut file,
                &[".png", ".jpg", ".jpeg"],
                ctx,
            )
        },
    );
    let sun = world
        .get::<ember_runtime::core::DirectionalLight>(id)
        .is_some();
    if sun {
        c |= row_with_tip(
            u,
            "Size",
            Some("World size of one repeat of the image, in metres."),
            |u| widgets::drag_f32(u, &mut cookie.size, 0.1, 0.01..=100_000.0).changed(),
        );
    }
    let (applies, note) = light_texture_target(world, id, true);
    if applies {
        widgets::hint(u, note);
    } else {
        u.label(RichText::new(format!("{}  {note}", icons::WARNING)).color(PALETTE.warning));
    }
    if c {
        cookie.texture = file.unwrap_or_default();
        if let Ok(v) = serde_json::to_value(&cookie) {
            *json = v;
        }
    }
    c
}

/// The area light section. `scale` is the entity's world x/y scale (the panel's size in
/// the scene, for its luminance).
pub fn area_light_ui(
    u: &mut Ui,
    id: EntityId,
    json: &mut Json,
    scale: (f32, f32),
    ctx: &mut FieldCtx<'_>,
) -> bool {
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
    let area =
        light_units::emitting_area(l.width, l.height, l.shape == AreaLightShape::Disc, scale);
    c |= light_units::luminance_row(u, &mut l.intensity, area, l.two_sided);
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
        "Cast shadows",
        Some(
            "Soft shadows that widen with the light's size. They share the point and spot lights' budget (Scene Settings ▸ Shadows ▸ Point & spot lights); two-sided lights take two tiles.",
        ),
        |u| u.checkbox(&mut l.cast_shadows, "").changed(),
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
        "Bake an irradiance volume to get an area light's bounce light.",
    );
    if c && let Ok(j) = serde_json::to_value(l) {
        *json = j;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Quat;

    #[test]
    fn components_have_inspector_info() {
        for kind in [
            "irradiance_volume",
            "area_light",
            "light_profile",
            "light_cookie",
        ] {
            let (title, _, category, description) = component_info(kind).unwrap();
            assert!(!title.is_empty() && !description.is_empty());
            assert_eq!(category, "Rendering");
        }
        assert!(component_info("point_light").is_none());
    }

    #[test]
    fn profiles_and_cookies_say_which_light_they_shape() {
        use ember_runtime::core::lookdev::SpotLight;
        use ember_runtime::core::{DirectionalLight, PointLight};
        let mut w = World::new();
        let bare = w.spawn_named("Bare");
        let point = w.spawn_named("Point");
        w.insert(point, PointLight::default()).unwrap();
        let spot = w.spawn_named("Spot");
        w.insert(spot, SpotLight::default()).unwrap();
        let sun = w.spawn_named("Sun");
        w.insert(sun, DirectionalLight::default()).unwrap();
        // Profiles: point and spot lights.
        assert!(light_texture_target(&w, point, false).0);
        assert!(light_texture_target(&w, spot, false).0);
        assert!(!light_texture_target(&w, sun, false).0);
        assert!(!light_texture_target(&w, bare, false).0);
        // Cookies: spot and directional lights; a point light is told to use a spot.
        assert!(light_texture_target(&w, spot, true).0);
        assert!(light_texture_target(&w, sun, true).0);
        let (ok, note) = light_texture_target(&w, point, true);
        assert!(!ok && note.contains("Spot Light"));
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
    fn bake_status_and_progress_are_shown_on_the_baked_volume_only() {
        let a = EntityId(1);
        let b = EntityId(2);
        let running = BakeView {
            state: BakeState::Running {
                entity: a,
                done: 3,
                total: 10,
            },
            queued: vec![b],
            eta: None,
            ..BakeView::default()
        };
        assert_eq!(
            bake_status_text(&running, a).as_deref(),
            Some("Baking: 3 / 10 probe captures")
        );
        assert_eq!(running.fraction_of(a), Some(0.3));
        // The queued volume says so and shows no progress bar (review E8).
        assert_eq!(running.fraction_of(b), None);
        assert_eq!(
            bake_status_text(&running, b).as_deref(),
            Some("Queued: bakes after the current volume")
        );
        assert_eq!(bake_status_text(&running, EntityId(3)), None);
        let with_eta = BakeView {
            eta: Some(Duration::from_secs(130)),
            ..running.clone()
        };
        assert_eq!(
            bake_status_text(&with_eta, a).as_deref(),
            Some("Baking: 3 / 10 probe captures, about 3 min left")
        );
        let failed = BakeView {
            state: BakeState::Failed {
                entity: b,
                message: "no GPU".into(),
            },
            ..BakeView::default()
        };
        assert_eq!(
            bake_status_text(&failed, b).as_deref(),
            Some("Bake failed: no GPU")
        );
        assert_eq!(failed.fraction_of(b), None);
        assert_eq!(bake_status_text(&BakeView::default(), a), None);
    }

    #[test]
    fn bake_time_is_estimated_and_long_bakes_warned_about() {
        assert_eq!(eta_text(Duration::from_millis(1500)), "a few seconds left");
        assert_eq!(eta_text(Duration::from_secs(12)), "about 15 s left");
        assert_eq!(eta_text(Duration::from_secs(61)), "about 2 min left");
        assert_eq!(eta_text(Duration::from_secs(4 * 3600)), "about 4 h left");
        let small = IrradianceVolume::default();
        assert_eq!(bake_size_warning(&small), None);
        let huge = IrradianceVolume {
            probe_counts: [64, 16, 64],
            bounces: 4,
            ..IrradianceVolume::default()
        };
        let warning = bake_size_warning(&huge).unwrap();
        assert!(warning.contains("262144 captures"), "{warning}");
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
                    blend_distance: 1.0,
                    ..IrradianceVolume::default()
                },
            )
            .unwrap();
        let boxes = helper_boxes(&world, volume, Vec3::new(2.0, 1.0, 1.0));
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].min, Vec3::new(-2.0, -1.0, -3.0));
        assert_eq!(boxes[0].max, Vec3::new(2.0, 1.0, 3.0));
        assert!(!boxes[0].dashed);
        // The fade band lies outside the box (the light fades out beyond it), in local
        // units: 1 m is half a local unit along the scaled x axis.
        assert!(boxes[1].dashed);
        assert_eq!(boxes[1].max, Vec3::new(2.5, 2.0, 4.0));
        world
            .get_mut::<IrradianceVolume>(volume)
            .unwrap()
            .blend_distance = 0.0;
        assert_eq!(helper_boxes(&world, volume, Vec3::ONE).len(), 1);

        let panel = world.spawn_named("Panel");
        world.insert(panel, AreaLight::default()).unwrap();
        assert!(helper_boxes(&world, panel, Vec3::ONE).is_empty());
        let plain = world.spawn_named("Plain");
        assert!(helper_boxes(&world, plain, Vec3::ONE).is_empty());
    }

    #[test]
    fn area_lights_draw_their_shape_and_the_way_they_shine() {
        // A 2 x 1 panel 3 m up, turned to shine straight down.
        let m = Mat4::from_rotation_translation(
            Quat::from_rotation_arc(Vec3::NEG_Z, Vec3::NEG_Y),
            Vec3::new(0.0, 3.0, 0.0),
        );
        let light = AreaLight::default();
        let segs = area_light_segments(m, &light);
        // Four outline edges, all at the light's height.
        for (a, b) in &segs[..4] {
            assert!((a.y - 3.0).abs() < 1e-4 && (b.y - 3.0).abs() < 1e-4);
        }
        // Every other line points down, away from the panel.
        let arrows = &segs[4..];
        assert!(!arrows.is_empty());
        assert!(arrows.iter().all(|(a, b)| b.y < a.y), "{arrows:?}");
        let lowest = arrows
            .iter()
            .map(|(_, b)| b.y)
            .fold(f32::INFINITY, f32::min);
        assert!(
            lowest < 2.5,
            "the centre arrow is at least half a metre long"
        );

        // Two-sided lights point both ways; discs draw a round outline.
        let both = area_light_segments(
            m,
            &AreaLight {
                two_sided: true,
                shape: AreaLightShape::Disc,
                ..AreaLight::default()
            },
        );
        assert!(both.iter().any(|(a, b)| b.y > a.y + 0.1));
        assert!(both.iter().any(|(a, b)| b.y < a.y - 0.1));
        let outline: Vec<_> = both
            .iter()
            .filter(|(a, b)| (a.y - 3.0).abs() < 1e-4 && (b.y - 3.0).abs() < 1e-4)
            .collect();
        assert!(outline.len() >= 32, "an ellipse, not a box");

        // A degenerate matrix still draws an outline and nothing non-finite.
        let flat = area_light_segments(Mat4::from_scale(Vec3::new(1.0, 1.0, 0.0)), &light);
        assert!(flat.iter().all(|(a, b)| a.is_finite() && b.is_finite()));
    }

    #[test]
    fn baking_needs_an_active_volume_and_the_editor_stopped() {
        let mut world = World::new();
        assert!(!can_bake(&world));
        assert!(bake_blocked_reason(false, &world).is_some());
        let id = world.spawn_named("GI");
        world.insert(id, IrradianceVolume::default()).unwrap();
        assert!(can_bake(&world));
        assert_eq!(bake_blocked_reason(false, &world), None);
        // Review E7: no bake while playing.
        assert!(
            bake_blocked_reason(true, &world)
                .unwrap()
                .starts_with("Stop the game")
        );
        world.insert(id, ember_runtime::core::Inactive {}).unwrap();
        assert!(!can_bake(&world));
    }

    #[test]
    fn bake_controls_draw_without_pressing_anything() {
        let ctx = egui::Context::default();
        let views = [
            BakeView::default(),
            BakeView {
                state: BakeState::Running {
                    entity: EntityId(1),
                    done: 1,
                    total: 4,
                },
                queued: vec![EntityId(2)],
                eta: Some(Duration::from_secs(3)),
                ssgi: true,
                ..BakeView::default()
            },
        ];
        for view in views {
            let mut cmds = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput::default(), |u| {
                cmds.push(bake_controls(u, &view, None, None));
                cmds.push(bake_controls(u, &view, Some(EntityId(2)), Some("playing")));
            });
            out.textures_delta.clear();
            assert_eq!(cmds, vec![None, None]);
        }
    }

    #[test]
    fn the_end_of_a_bake_replaces_the_baking_status() {
        let a = EntityId(4);
        let (t, err) = bake_outcome_status(&BakeState::Finished {
            entity: a,
            path: "scenes/a.4.irradiance".into(),
        });
        assert_eq!(t, "Lighting baked (scenes/a.4.irradiance)");
        assert!(!err);
        let (t, err) = bake_outcome_status(&BakeState::Failed {
            entity: a,
            message: "no GPU".into(),
        });
        assert!(t.contains("no GPU") && err);
        assert!(!bake_outcome_status(&BakeState::Cancelled { entity: a }).1);
        // Every outcome reads differently from the "Baking…" status it replaces.
        for s in [BakeState::Idle, BakeState::Cancelled { entity: a }] {
            assert!(!bake_outcome_status(&s).0.starts_with("Baking"));
        }
    }

    #[test]
    fn screen_space_gi_is_pointed_out_while_it_hides_the_bake() {
        let mut view = BakeView::default();
        assert_eq!(ssgi_note(&view), None, "no SSGI");
        view.ssgi = true;
        assert!(ssgi_note(&view).is_some());
        // Hiding either one in the view answers the question.
        view.show.screen_space_gi = false;
        assert_eq!(ssgi_note(&view), None);
        view.show.screen_space_gi = true;
        view.show.baked_gi = false;
        assert_eq!(ssgi_note(&view), None);
    }

    #[test]
    fn the_comparison_buttons_switch_the_views_show_flags() {
        use super::super::view_tools::ViewCmd;
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = crate::gui::state::UiState::default();
        ViewCmd::ShowBakedGi.run(&mut core, &mut ui);
        assert!(!core.show_flags().baked_gi);
        assert!(!bake_view(&core).show.baked_gi);
        ViewCmd::ShowScreenSpaceGi.run(&mut core, &mut ui);
        assert!(!core.show_flags().screen_space_gi);
        ViewCmd::ShowBakedGi.run(&mut core, &mut ui);
        assert!(core.show_flags().baked_gi);
    }
}
