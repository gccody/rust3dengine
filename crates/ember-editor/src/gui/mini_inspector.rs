//! The floating mini-inspector of the maximized scene view.
//!
//! On a laptop the scene view is maximized (Shift+Space) most of the time,
//! which used to hide the inspector: every exact position or stair count
//! meant restoring the layout and maximizing again. While the view is
//! maximized this small panel floats in its top-left corner with the
//! selection's transform and, for a blockout piece, its parameters. Edits
//! are one undo step per gesture, like in the inspector.

use egui::{Rect, RichText};
use ember_runtime::core::{Blockout, EntityId, Transform};

use super::state::UiState;
use super::theme::PALETTE;
use super::{blockout_ui, icons, widgets};
use crate::core::EditorCore;

/// Width of the panel in points.
pub const WIDTH: f32 = 260.0;

/// What the panel edits for `id`: its transform and blockout parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiniFields {
    /// Local transform.
    pub transform: Transform,
    /// Blockout parameters, when it is a piece.
    pub blockout: Option<Blockout>,
}

/// Is the panel shown (maximized view, editing, something selected)?
pub fn visible(core: &EditorCore, ui: &UiState) -> bool {
    ui.maximized.is_some()
        && !core.is_playing()
        && core
            .selection
            .primary()
            .is_some_and(|id| core.world.contains(id))
}

/// Writes edited fields back as part of the long edit the panel keeps
/// open while the user drags or types (one undo step per gesture).
pub fn write(
    core: &mut EditorCore,
    ui: &mut UiState,
    id: EntityId,
    before: MiniFields,
    after: MiniFields,
) {
    if before == after || !core.world.contains(id) {
        return;
    }
    if !ui.view_tools.mini_editing {
        if core.is_editing() {
            return;
        }
        core.begin_edit(&format!("Edit {}", core.world.name(id)));
        ui.view_tools.mini_editing = true;
    }
    let t = after.transform;
    if t.translation.is_finite() && t.rotation.is_finite() && t.scale.is_finite() {
        let _ = core.world.insert(id, t);
    }
    if let Some(b) = after.blockout
        && after.blockout != before.blockout
        && core.world.insert(id, b).is_ok()
    {
        for e in core.regenerate_blockouts(&[id]) {
            ui.error(e);
        }
    }
    core.world.update_global_transforms();
}

/// Ends the panel's undo step once nothing is being dragged or typed.
pub fn end_if_idle(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let idle = ctx.input(|i| !i.pointer.any_down()) && ctx.memory(|m| m.focused().is_none());
    if ui.view_tools.mini_editing && idle {
        core.end_edit();
        ui.view_tools.mini_editing = false;
    }
}

/// Draws the panel over the top-left of the view `rect`.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    end_if_idle(ctx, core, ui);
    if !visible(core, ui) {
        return;
    }
    let Some(id) = core.selection.primary() else {
        return;
    };
    let before = MiniFields {
        transform: core
            .world
            .get::<Transform>(id)
            .map(|t| *t)
            .unwrap_or_default(),
        blockout: core.world.get::<Blockout>(id).map(|b| *b),
    };
    let mut after = before;
    let name = core.world.name(id);
    let max_h = (rect.height() - 16.0).max(80.0);
    let area_id = egui::Id::unique("mini_inspector");
    // The first frame only measures the panel (drawn invisibly): draw
    // again at once instead of waiting for the next input.
    let layer = egui::LayerId::new(egui::Order::Middle, area_id);
    if !ctx.memory(|m| m.areas().visible_last_frame(&layer)) {
        ctx.request_repaint();
    }
    let area = egui::Area::new(area_id)
        .order(egui::Order::Middle)
        .fixed_pos(rect.min + egui::vec2(8.0, 8.0))
        .show(ctx, |a| {
            super::viewport::overlay_frame().show(a, |a| {
                a.set_width(WIDTH);
                egui::CollapsingHeader::new(
                    RichText::new(format!("{}  {name}", icons::SLIDERS_HORIZONTAL)).strong(),
                )
                .id_salt("mini_inspector_header")
                .default_open(true)
                .show(a, |a| {
                    egui::ScrollArea::vertical()
                        .max_height(max_h - 40.0)
                        .show(a, |a| {
                            let t = &mut after.transform;
                            widgets::vec3_row(a, "Position", &mut t.translation, 0.02);
                            let mut euler = t.euler_degrees();
                            let e0 = euler;
                            if widgets::vec3_row(a, "Rotation", &mut euler, 0.5) && euler != e0 {
                                t.set_euler_degrees(euler);
                            }
                            widgets::vec3_row(a, "Scale", &mut t.scale, 0.01);
                            if let Some(b) = &mut after.blockout {
                                a.separator();
                                a.label(
                                    RichText::new(blockout_ui::summary(&b.shape))
                                        .small()
                                        .color(PALETTE.text_dim),
                                );
                                blockout_ui::edit(a, id, b);
                            }
                        });
                });
                a.label(
                    RichText::new("Shift+Space restores the panels")
                        .small()
                        .color(PALETTE.text_faint),
                );
            });
        });
    super::focus::record_scene_overlay(ui, area.response.layer_id);
    write(core, ui, id, before, after);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::BlockoutShape;
    use ember_runtime::core::glam::Vec3;

    #[test]
    fn edits_are_one_undo_step_and_rebuild_blockouts() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let id = core
            .create_blockout(BlockoutShape::default(), None, Transform::default())
            .unwrap();
        core.selection.set(Some(id));
        assert!(!visible(&core, &ui), "only while maximized");
        ui.toggle_maximize();
        assert!(visible(&core, &ui));
        let undo = core.history.undo_len();
        let before = MiniFields {
            transform: *core.world.get::<Transform>(id).unwrap(),
            blockout: core.world.get::<Blockout>(id).map(|b| *b),
        };
        let mut after = before;
        after.transform.translation = Vec3::new(1.0, 0.0, 0.0);
        write(&mut core, &mut ui, id, before, after);
        let mut later = after;
        later.transform.translation.x = 2.0;
        if let Some(Blockout {
            shape: BlockoutShape::Stairs { steps, .. },
        }) = &mut later.blockout
        {
            *steps = 3;
        }
        write(&mut core, &mut ui, id, after, later);
        assert_eq!(crate::core::blockout::parts(&core.world, id).len(), 3);
        let ctx = egui::Context::default();
        end_if_idle(&ctx, &mut core, &mut ui);
        assert_eq!(core.history.undo_len(), undo + 1, "one step");
        assert_eq!(core.world.global_transform(id).translation().x, 2.0);
        core.undo().unwrap();
        assert_eq!(core.world.global_transform(id).translation().x, 0.0);
    }
}
