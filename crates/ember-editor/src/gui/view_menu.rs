//! The scene view's View menu.
//!
//! It had grown to one long column of overlays, play options, eleven
//! render modes and the camera and mouse settings, which ran off the
//! bottom of a 768-pixel screen. The overlays most often toggled stay at
//! the top level; play options, render modes and camera and mouse
//! settings are submenus, and the whole menu scrolls if a window is
//! shorter still.

use egui::{RichText, Ui};

use super::state::UiState;
use super::theme::PALETTE;
use super::{icons, view_tools, widgets};
use crate::core::EditorCore;

/// Render modes in menu order: the lighting views together, then the material data, then
/// the geometry and cost views. (`DebugView::ALL` is in the order the views were added,
/// because the session stores an index into it.)
const RENDER_MODES: [ember_runtime::renderer::DebugView; 14] = {
    use ember_runtime::renderer::DebugView as D;
    [
        D::Lit,
        D::Unlit,
        D::LightingOnly,
        D::IndirectLighting,
        D::Reflections,
        D::FalseColor,
        D::LightmapDensity,
        D::Normals,
        D::Roughness,
        D::Metallic,
        D::AmbientOcclusion,
        D::Wireframe,
        D::Overdraw,
        D::LightComplexity,
    ]
};

/// The menu's contents.
pub fn contents(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let max_h = (m.ctx().content_rect().height() - 120.0).max(160.0);
    // A popup's area starts at egui's default area size (400 points high):
    // give the menu the window's height before it decides to scroll.
    m.set_max_height(max_h);
    egui::ScrollArea::vertical().max_height(max_h).show(m, |m| {
        m.checkbox(&mut ui.view.grid, "Grid");
        m.checkbox(&mut ui.view.icons, "Light, camera and sound icons");
        m.checkbox(&mut ui.view.colliders, "Colliders of the selection");
        m.checkbox(&mut ui.view.character_collision, "Character collision (playing)")
            .on_hover_text("While the game runs: the player's capsule (green on walkable ground, orange sliding, red in the air), the ground contact with its normal, and the wall it pushes against");
        m.checkbox(&mut ui.view.play_collision, "Collision shapes while playing")
            .on_hover_text("While the game runs: every collider, solid ones green, triggers blue, kill zones and hazards red (also on the play toolbar)");
        m.checkbox(&mut ui.view.navmesh, "Navigation mesh (always)");
        m.checkbox(&mut ui.view.probes, "Light probes")
            .on_hover_text("Every irradiance volume's probes, coloured by the light they baked (red crosses: probes inside geometry, grey: not baked yet), and every reflection probe's capture point and box");
        m.checkbox(&mut ui.view.stats, "Statistics");
        m.add_enabled(
            ui.view.stats,
            egui::Checkbox::new(&mut ui.view.draw_timing, "Time each draw"),
        )
        .on_hover_text("Time every opaque and transparent draw on the GPU and list the costliest in the statistics (needs timestamps inside render passes; the timestamps cost a little GPU time themselves)");
        m.checkbox(&mut ui.view.orientation, "Orientation widget")
            .on_hover_text("The axis widget in the view's corner (the view menu in the toolbar has the same views)");
        view_tools::view_menu_rows(m, core, ui);
        m.separator();
        m.menu_button(format!("{}  Game UI and play", icons::GAME_CONTROLLER), |m| {
            m.checkbox(
                &mut ui.view.game_ui_always,
                "Always show game UI (pick it in the view)",
            )
            .on_hover_text("Off: the game's menus and HUD show only while a UI canvas or element is selected, so they never cover the level you build");
            m.add_enabled(
                ui.view.game_ui_always,
                egui::Checkbox::new(
                    &mut ui.view.fade_game_ui,
                    "Fade game UI unless a UI element is selected",
                ),
            );
            m.checkbox(
                &mut ui.view.text_placeholders,
                "Placeholders for empty texts",
            )
            .on_hover_text("Texts a script fills at run time show as a small faint ‹Name› while editing");
            m.checkbox(&mut ui.view.game_camera, "Game camera while playing");
            m.checkbox(&mut ui.view.follow_player, "Editor camera follows the player");
        });
        m.menu_button(format!("{}  Render mode", icons::EYE), |m| {
            use ember_runtime::renderer::DebugView;
            for v in RENDER_MODES {
                let Some(i) = DebugView::ALL.iter().position(|a| *a == v) else {
                    continue;
                };
                if v == DebugView::Normals || v == DebugView::Wireframe {
                    m.separator();
                }
                let selected = usize::from(ui.view.debug_view) == i;
                if m.add(egui::Button::new(super::viewport::debug_view_label(v)).selected(selected))
                    .clicked()
                {
                    ui.view.debug_view = i as u8;
                    m.close();
                }
            }
        });
        m.menu_button(format!("{}  Show", icons::SLIDERS_HORIZONTAL), |m| {
            show_rows(m, core);
        });
        m.menu_button(format!("{}  Camera and mouse", icons::VIDEO_CAMERA), |m| {
            camera_rows(m, core, ui);
        });
    });
}

/// The edit view's show flags (see `core::show_flags`): the game camera's look and the
/// features that can be taken out of the view while working.
fn show_rows(m: &mut Ui, core: &mut EditorCore) {
    use crate::core::show_flags::{SHOW_FLAGS, ShowFlags};
    let mut flags = core.show_flags();
    for (i, f) in SHOW_FLAGS.iter().enumerate() {
        if i == 2 {
            m.separator();
        }
        let mut on = f.get(&flags);
        if m.checkbox(&mut on, f.label).on_hover_text(f.tip).changed() {
            f.set(&mut flags, on);
        }
    }
    m.separator();
    if m.add_enabled(
        flags != ShowFlags::default(),
        egui::Button::new("Show the game's view"),
    )
    .on_hover_text("Everything on, with the game camera's exposure and grading")
    .clicked()
    {
        flags = ShowFlags::default();
    }
    core.set_show_flags(flags);
}

/// Fly speed, look sensitivity, field of view and the mouse options.
fn camera_rows(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let mut changed = false;
    changed |= widgets::f32_row(
        m,
        "Fly speed",
        &mut ui.prefs.camera_speed,
        0.05,
        0.05..=50.0,
    );
    m.label(
        RichText::new("Scroll while holding the right button to change it as you fly")
            .small()
            .color(PALETTE.text_faint),
    );
    changed |= widgets::f32_row(
        m,
        "Look sensitivity",
        &mut ui.prefs.look_sensitivity,
        0.05,
        0.1..=5.0,
    );
    changed |= widgets::bool_row(m, "Invert Y", &mut ui.prefs.invert_y);
    changed |= widgets::f32_row(
        m,
        "Field of view",
        &mut core.editor_camera.fov_y_degrees,
        0.5,
        20.0..=120.0,
    );
    if changed {
        ui.prefs_dirty = true;
    }
    m.separator();
    view_tools::mouse_rows(m, ui);
}

#[cfg(test)]
mod tests {
    use super::RENDER_MODES;
    use ember_runtime::renderer::DebugView;

    #[test]
    fn the_render_mode_menu_lists_every_view_once() {
        for v in DebugView::ALL {
            assert_eq!(
                RENDER_MODES.iter().filter(|m| **m == v).count(),
                1,
                "{v:?} in the menu"
            );
        }
        assert_eq!(RENDER_MODES[0], DebugView::Lit);
    }
}
