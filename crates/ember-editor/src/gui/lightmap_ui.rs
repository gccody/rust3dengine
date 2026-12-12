//! The editor's lightmap controls: the bake button with its progress and the summary of the
//! scene's lightmaps (the Scene Settings "Lightmaps" section), and the Mesh Renderer rows
//! that put a mesh in the bake.
//!
//! The words are plain functions tested without a UI, like the irradiance bake's in
//! [`super::lighting_ui`]: what blocks a bake, what the status line says, and how the
//! scene's lightmap file is summed up. The bake itself is [`crate::core::lightmaps`]; the
//! buttons run [`Command::BakeLightmaps`] and [`Command::CancelLightmapBake`], so they
//! agree with Edit › Rendering and the command palette.

use std::time::Duration;

use egui::{RichText, Ui};
use ember_runtime::core::components::MeshLightmap;
use ember_runtime::core::{EntityId, Skin, World};

use super::commands::Command;
use super::icons;
use super::lighting_ui::eta_text;
use super::simple_mode;
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};
use crate::core::{EditorCore, LightmapBakeState, LightmapsReport};

/// The lightmap bake and the scene's lightmaps, as the Scene Settings section draws them
/// this frame (see [`lightmap_view`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LightmapView {
    /// The current or last bake.
    pub state: LightmapBakeState,
    /// Estimated time left of the running bake.
    pub eta: Option<Duration>,
    /// What the scene's lightmap file holds.
    pub report: LightmapsReport,
}

/// The lightmap view of `core`.
pub fn lightmap_view(core: &EditorCore) -> LightmapView {
    LightmapView {
        state: core.lightmap_bake_state().clone(),
        eta: core.lightmap_bake_eta(),
        report: core.lightmaps_summary(),
    }
}

/// Why "Bake lightmaps" cannot run now (`None`: it can). Shared by the command and the
/// Scene Settings section.
pub fn lightmap_bake_blocked_reason(playing: bool, world: &World) -> Option<&'static str> {
    if playing {
        Some("Stop the game to bake: a bake reads the edited scene.")
    } else if ember_runtime::render::lightmapped_entities(world).is_empty() {
        Some("Turn on Lightmapped in the Mesh Renderer of the static meshes to bake first.")
    } else {
        None
    }
}

/// The status line of the bake (`None` when idle), and whether it reports a failure.
pub fn lightmap_status_text(
    state: &LightmapBakeState,
    eta: Option<Duration>,
) -> Option<(String, bool)> {
    Some(match state {
        LightmapBakeState::Idle => return None,
        LightmapBakeState::Queued => ("Starting the bake…".into(), false),
        LightmapBakeState::Running {
            meshes,
            done,
            total,
        } => {
            let what = if *total == 0 {
                format!("Baking {}: preparing", objects(*meshes))
            } else if done >= total {
                // Tracing is done; denoising and filling the gaps remain.
                return Some((format!("Baking {}: filtering", objects(*meshes)), false));
            } else {
                format!(
                    "Baking {}: {}%",
                    objects(*meshes),
                    (*done * 100).checked_div(*total).unwrap_or(0).min(100)
                )
            };
            match eta {
                Some(eta) => (format!("{what}, {}", eta_text(eta)), false),
                None => (what, false),
            }
        }
        LightmapBakeState::Finished { path, seconds, .. } => (
            format!("Baked to {path} in {}", seconds_text(*seconds)),
            false,
        ),
        LightmapBakeState::Failed { message } => (format!("Bake failed: {message}"), true),
        LightmapBakeState::Cancelled => ("Bake cancelled".into(), false),
    })
}

/// The status-bar text when a bake has ended, and whether it is an error.
pub fn lightmap_outcome_status(state: &LightmapBakeState) -> (String, bool) {
    match state {
        LightmapBakeState::Finished { path, seconds, .. } => (
            format!("Lightmaps baked ({path}, {})", seconds_text(*seconds)),
            false,
        ),
        LightmapBakeState::Failed { message } => (format!("Lightmap bake failed: {message}"), true),
        LightmapBakeState::Cancelled => ("Lightmap bake cancelled".into(), false),
        LightmapBakeState::Idle | LightmapBakeState::Queued | LightmapBakeState::Running { .. } => {
            ("Lightmap bake ended".into(), false)
        }
    }
}

/// "1 object", "3 objects".
fn objects(n: usize) -> String {
    format!("{n} object{}", if n == 1 { "" } else { "s" })
}

/// "0.4 s", "12 s", "3 min 5 s".
fn seconds_text(s: f32) -> String {
    let s = if s.is_finite() { s.max(0.0) } else { 0.0 };
    if s < 10.0 {
        format!("{s:.1} s")
    } else if s < 60.0 {
        format!("{} s", s.round() as u32)
    } else {
        let whole = s.round() as u32;
        format!("{} min {} s", whole / 60, whole % 60)
    }
}

/// "12.3 MB", "640 KB".
fn bytes_text(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / f64::from(1 << 20))
    } else {
        format!("{} KB", bytes.div_ceil(1 << 10))
    }
}

/// The lines summing up the scene's lightmaps: what a bake covers, what the file holds,
/// and what no longer fits it. The second value is a warning (stale objects, a missing
/// or damaged file).
pub fn summary_lines(report: &LightmapsReport) -> (String, Option<String>) {
    let covered = match report.lightmapped.len() {
        0 => "No mesh is lightmapped: turn on Lightmapped in the Mesh Renderer of the level's static meshes.".to_string(),
        n => format!("{} lightmapped", objects(n)),
    };
    let Some(path) = &report.path else {
        let line = if report.lightmapped.is_empty() {
            covered
        } else {
            format!("{covered}, not baked")
        };
        return (line, None);
    };
    if let Some(e) = &report.error {
        return (covered, Some(format!("{path}: {e}. Bake again.")));
    }
    let file = format!(
        "{covered}. {path}: {} page{} of {}², {}",
        report.pages,
        if report.pages == 1 { "" } else { "s" },
        report.page_size,
        bytes_text(report.bytes)
    );
    let warning = match report.stale.len() {
        0 => None,
        n => Some(format!(
            "{} changed or added since the bake: {} the sky's and volumes' light until you bake again.",
            objects(n),
            if n == 1 {
                "it draws with"
            } else {
                "they draw with"
            }
        )),
    };
    (file, warning)
}

/// The summary, progress bar, status line and the Bake / Cancel and Clear buttons. Returns
/// the command of a pressed bake button, and whether Clear was pressed.
pub fn bake_controls(
    u: &mut Ui,
    view: &LightmapView,
    blocked: Option<&str>,
) -> (Option<Command>, bool) {
    let (line, warning) = summary_lines(&view.report);
    u.label(RichText::new(line).small().color(PALETTE.text_dim));
    if let Some(w) = warning {
        u.label(RichText::new(w).small().color(PALETTE.warning));
    }
    if let Some(fraction) = view.state.fraction() {
        u.add(egui::ProgressBar::new(fraction).show_percentage());
    }
    if let Some((text, failed)) = lightmap_status_text(&view.state, view.eta) {
        let color = if failed {
            PALETTE.error
        } else {
            PALETTE.text_dim
        };
        u.label(RichText::new(text).small().color(color));
    }
    let mut cmd = None;
    let mut clear = false;
    u.horizontal(|u| {
        if view.state.is_active() {
            if widgets::icon_text_button(u, icons::STOP, "Cancel bake")
                .on_hover_text("Stop baking (the scene keeps the lightmaps it had).")
                .clicked()
            {
                cmd = Some(Command::CancelLightmapBake);
            }
        } else {
            let button = u.add_enabled(
                blocked.is_none(),
                egui::Button::new(format!("{}  Bake lightmaps", icons::GRID_FOUR)),
            );
            let button = match blocked {
                Some(reason) => button.on_disabled_hover_text(reason),
                None => button.on_hover_text(
                    "Path-trace the indirect light (sky, bounced light, glowing surfaces) of every lightmapped mesh on all CPU cores. The editor stays usable; bake again after changing the level or its lights.",
                ),
            };
            if button.clicked() {
                cmd = Some(Command::BakeLightmaps);
            }
        }
        if view.report.path.is_some()
            && u.add_enabled(!view.state.is_active(), egui::Button::new(format!("{}  Clear", icons::TRASH)))
                .on_hover_text("Draw the scene without its lightmaps (the file stays; undo brings them back).")
                .clicked()
        {
            clear = true;
        }
    });
    (cmd, clear)
}

/// Why lightmapped `id` is left out of bakes (skinned), if it is. Levels of detail are
/// baked, each level on its own.
pub fn excluded_reason(world: &World, id: EntityId) -> Option<&'static str> {
    world.has::<Skin>(id).then_some(
        "Skinned meshes move: they are not lightmapped (they use the volumes' and sky's light).",
    )
}

/// The Mesh Renderer's lightmap rows ("Lightmapped", "Lightmap scale"). Returns whether
/// a value changed.
pub fn mesh_rows(u: &mut Ui, world: &World, id: EntityId, lightmap: &mut MeshLightmap) -> bool {
    let mut c = row_with_tip(
        u,
        "Lightmapped",
        Some(
            "Static geometry: Bake Lightmaps (Scene Settings › Lightmaps) stores the indirect light reaching it, with soft contact shadows and bounced colour. Moving it afterwards needs a new bake.",
        ),
        |u| widgets::checkbox(u, &mut lightmap.enabled).changed(),
    );
    if lightmap.enabled
        && let Some(reason) = excluded_reason(world, id)
    {
        widgets::hint(u, reason);
    }
    let defaults = MeshLightmap::default();
    if simple_mode::show_advanced(u, lightmap.scale == defaults.scale) {
        u.add_enabled_ui(lightmap.enabled, |u| {
            let before = lightmap.scale;
            c |= super::prop_rows::drag(
                u,
                "Lightmap scale",
                "Texel density of this mesh relative to the scene's (Scene Settings › Lightmaps): 2 gives it twice the detail in each direction, 0.5 half. Raise it where contact shadows matter, lower it on large, evenly lit surfaces.",
                &mut lightmap.scale,
                defaults.scale,
                0.01,
                0.01..=100.0,
                "×",
            );
            if lightmap.scale != before {
                lightmap.scale = lightmap.sanitized_scale();
            }
        });
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines_follow_the_bake() {
        assert_eq!(lightmap_status_text(&LightmapBakeState::Idle, None), None);
        let running = LightmapBakeState::Running {
            meshes: 3,
            done: 25,
            total: 100,
        };
        assert_eq!(
            lightmap_status_text(&running, None),
            Some(("Baking 3 objects: 25%".into(), false))
        );
        let (text, _) = lightmap_status_text(&running, Some(Duration::from_secs(90))).unwrap();
        assert!(
            text.starts_with("Baking 3 objects: 25%, about 2 min"),
            "{text}"
        );
        let preparing = LightmapBakeState::Running {
            meshes: 1,
            done: 0,
            total: 0,
        };
        assert_eq!(
            lightmap_status_text(&preparing, None).unwrap().0,
            "Baking 1 object: preparing"
        );
        let filtering = LightmapBakeState::Running {
            meshes: 2,
            done: 100,
            total: 100,
        };
        assert_eq!(
            lightmap_status_text(&filtering, Some(Duration::from_secs(1)))
                .unwrap()
                .0,
            "Baking 2 objects: filtering"
        );
        let failed = LightmapBakeState::Failed {
            message: "no GPU".into(),
        };
        assert_eq!(
            lightmap_status_text(&failed, None),
            Some(("Bake failed: no GPU".into(), true))
        );
        assert!(lightmap_outcome_status(&failed).1);
        let finished = LightmapBakeState::Finished {
            path: "scenes/level.lightmap".into(),
            meshes: 3,
            pages: 1,
            seconds: 75.0,
        };
        assert_eq!(
            lightmap_outcome_status(&finished),
            (
                "Lightmaps baked (scenes/level.lightmap, 1 min 15 s)".into(),
                false
            )
        );
        assert_eq!(seconds_text(0.42), "0.4 s");
        assert_eq!(seconds_text(f32::NAN), "0.0 s");
        assert_eq!(bytes_text(3 << 20), "3.0 MB");
        assert_eq!(bytes_text(1000), "1 KB");
    }

    #[test]
    fn summaries_say_what_is_baked_and_what_is_stale() {
        let mut report = LightmapsReport::default();
        let (line, warning) = summary_lines(&report);
        assert!(line.starts_with("No mesh is lightmapped"), "{line}");
        assert_eq!(warning, None);

        report.lightmapped = vec![EntityId(1), EntityId(2)];
        assert_eq!(summary_lines(&report).0, "2 objects lightmapped, not baked");

        report.path = Some("scenes/level.lightmap".into());
        report.pages = 1;
        report.page_size = 1024;
        report.bytes = 5 << 20;
        let (line, warning) = summary_lines(&report);
        assert_eq!(
            line,
            "2 objects lightmapped. scenes/level.lightmap: 1 page of 1024², 5.0 MB"
        );
        assert_eq!(warning, None);
        report.stale = vec![EntityId(2)];
        let warning = summary_lines(&report).1.unwrap();
        assert!(warning.starts_with("1 object changed"), "{warning}");

        report.error = Some("not found".into());
        let warning = summary_lines(&report).1.unwrap();
        assert!(warning.contains("not found") && warning.contains("Bake again"));
    }

    #[test]
    fn bakes_need_lightmapped_static_meshes_and_the_edit_mode() {
        use ember_runtime::core::{Lod, Material, MeshRenderer, Primitive};
        let mut world = World::new();
        assert!(lightmap_bake_blocked_reason(false, &world).is_some());
        let id = world.spawn_named("Floor");
        let mut mr = MeshRenderer::primitive(Primitive::Plane, Material::default());
        mr.lightmap.enabled = true;
        world.insert(id, mr).unwrap();
        assert_eq!(lightmap_bake_blocked_reason(false, &world), None);
        assert!(lightmap_bake_blocked_reason(true, &world).is_some());
        assert_eq!(excluded_reason(&world, id), None);
        // Levels of detail are baked; skinned meshes are left out.
        world.insert(id, Lod::default()).unwrap();
        assert_eq!(excluded_reason(&world, id), None);
        assert_eq!(lightmap_bake_blocked_reason(false, &world), None);
        world.insert(id, Skin::default()).unwrap();
        assert!(excluded_reason(&world, id).is_some());
        assert!(
            lightmap_bake_blocked_reason(false, &world).is_some(),
            "skinned meshes are left out"
        );
    }
}
