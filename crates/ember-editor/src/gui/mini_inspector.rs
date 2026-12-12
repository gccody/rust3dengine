//! The floating mini-inspector of the maximized scene view.
//!
//! On a laptop the scene view is maximized (Shift+Space) most of the time,
//! which used to hide the inspector: every exact position or stair count
//! meant restoring the layout and maximizing again. While the view is
//! maximized this small panel floats in its top-left corner with the
//! selection's transform and, for a blockout piece or one of its generated
//! parts, the piece's parameters (first: they are what a piece is). Edits
//! are one undo step per gesture, like in the inspector.
//!
//! In the quad view a pane is a quarter of the view, and the open panel
//! covered some 40 % of the active one. There it starts folded to its
//! header (its own fold state, remembered apart from the single view's),
//! narrower, and when unfolded it never takes more than about half the
//! pane's height (the rest scrolls).

use egui::{Rect, RichText};
use ember_runtime::core::{Blockout, EntityId, Transform};

use super::state::UiState;
use super::theme::PALETTE;
use super::{blockout_ui, icons, widgets};
use crate::core::EditorCore;

/// Width of the panel in points.
pub const WIDTH: f32 = 260.0;

/// Most of a quad pane's height the unfolded panel takes.
pub const QUAD_HEIGHT_SHARE: f32 = 0.5;

/// Most of a quad pane's width the panel takes.
pub const QUAD_WIDTH_SHARE: f32 = 0.34;

/// What the panel edits for `id`: its transform and blockout parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiniFields {
    /// Local transform.
    pub transform: Transform,
    /// Blockout parameters of the piece it is or is a part of, with the
    /// piece.
    pub blockout: Option<(EntityId, Blockout)>,
}

/// The blockout piece `id` is, or whose generated part it is.
pub fn piece_of(core: &EditorCore, id: EntityId) -> Option<(EntityId, Blockout)> {
    let world = &core.world;
    let piece = if world.has::<Blockout>(id) {
        id
    } else {
        super::inspector::blockout_owner(world, id)?
    };
    world.get::<Blockout>(piece).map(|b| (piece, *b))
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

/// Does the panel show the name field of the rename in progress for `id`
/// (F2 while the view is maximized and `id` is the selection)? The rename
/// window over the view is not drawn then.
pub fn hosts_rename(core: &EditorCore, ui: &UiState, id: EntityId) -> bool {
    visible(core, ui)
        && core.selection.primary() == Some(id)
        && ui.renaming.as_ref().is_some_and(|r| r.0 == id)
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
        core.begin_edit(crate::history::DESCRIBED_EDIT);
        ui.view_tools.mini_editing = true;
    }
    let t = after.transform;
    if t.translation.is_finite() && t.rotation.is_finite() && t.scale.is_finite() {
        let _ = core.world.insert(id, t);
    }
    if let Some((piece, b)) = after.blockout
        && after.blockout != before.blockout
    {
        // A new pivot keeps the piece's geometry where it is.
        if let Some((_, old)) = before.blockout {
            crate::core::blockout::move_keeping_geometry(&mut core.world, piece, &old, &b);
        }
        if core.world.insert(piece, b).is_err() {
            return;
        }
        for e in core.regenerate_blockouts(&[piece]) {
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
        blockout: piece_of(core, id),
    };
    let mut after = before;
    let name = core.world.name(id);
    let piece_name = before
        .blockout
        .filter(|(p, _)| *p != id)
        .map(|(p, _)| core.world.name(p));
    let renaming = hosts_rename(core, ui, id);
    let mut rename = None;
    let quad = ui.quad.shown;
    let max_h = if quad {
        (rect.height() * QUAD_HEIGHT_SHARE).max(80.0)
    } else {
        (rect.height() - 16.0).max(80.0)
    };
    let width = if quad {
        WIDTH.min(rect.width() * QUAD_WIDTH_SHARE).max(180.0)
    } else {
        WIDTH
    };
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
                a.set_width(width);
                // F2: the name becomes a field in place (Enter renames,
                // Esc cancels), the panel otherwise unchanged.
                if renaming {
                    a.horizontal(|a| {
                        a.label(RichText::new(icons::PENCIL_SIMPLE).color(PALETTE.accent));
                        rename = super::hierarchy::rename_field(a, ui, id);
                    });
                }
                let rename_key = super::keymap::current(ctx)
                    .primary(super::commands::Command::Rename)
                    .map(|k| ctx.format_shortcut(&k));
                let header = if renaming {
                    RichText::new("Enter renames · Esc cancels")
                        .small()
                        .color(PALETTE.text_faint)
                } else {
                    RichText::new(format!("{}  {name}", icons::SLIDERS_HORIZONTAL)).strong()
                };
                // Folded at first in the quad view (a quarter-size pane),
                // each layout remembering its own fold.
                let shown = egui::CollapsingHeader::new(header)
                    .id_salt(if quad {
                        "mini_inspector_header_quad"
                    } else {
                        "mini_inspector_header"
                    })
                    .default_open(!quad || renaming)
                    .show(a, |a| {
                        egui::ScrollArea::vertical()
                            .max_height(max_h - 40.0)
                            .show(a, |a| {
                                if let Some((_, b)) = &mut after.blockout {
                                    let what = blockout_ui::summary(&b.shape);
                                    let line = match &piece_name {
                                        Some(p) => format!("{what} · part of {p}"),
                                        None => what,
                                    };
                                    a.label(RichText::new(line).small().color(PALETTE.text_dim));
                                    blockout_ui::edit(a, id, b);
                                    a.separator();
                                }
                                let t = &mut after.transform;
                                widgets::vec3_row(a, "Position", &mut t.translation, 0.02);
                                let mut euler = t.euler_degrees();
                                let e0 = euler;
                                if widgets::vec3_row(a, "Rotation", &mut euler, 0.5) && euler != e0
                                {
                                    t.set_euler_degrees(euler);
                                }
                                let mut linked = ui.prefs.scale_linked;
                                widgets::row(a, "Scale", |a| {
                                    widgets::scale_fields(a, &mut t.scale, &mut linked)
                                });
                                if linked != ui.prefs.scale_linked {
                                    ui.prefs.scale_linked = linked;
                                    ui.prefs_dirty = true;
                                }
                                if let Some(edit) = widgets::take_linked_scale_edit(a.ctx()) {
                                    ui.status(edit.message());
                                }
                            });
                    });
                let open = shown.body_returned.is_some();
                if let Some(k) = rename_key
                    && !renaming
                {
                    shown.header_response.on_hover_text(format!("{k} renames"));
                }
                if open || !quad {
                    a.label(
                        RichText::new("Shift+Space restores the panels")
                            .small()
                            .color(PALETTE.text_faint),
                    );
                }
            });
        });
    super::focus::record_scene_overlay(ui, area.response.layer_id);
    if renaming {
        super::hierarchy::finish_rename(core, ui, id, rename);
    }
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
            blockout: piece_of(&core, id),
        };
        let mut after = before;
        after.transform.translation = Vec3::new(1.0, 0.0, 0.0);
        write(&mut core, &mut ui, id, before, after);
        let mut later = after;
        later.transform.translation.x = 2.0;
        if let Some((
            _,
            Blockout {
                shape: BlockoutShape::Stairs { steps, .. },
                ..
            },
        )) = &mut later.blockout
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
        // A generated part shows (and edits) its piece's parameters.
        let part = crate::core::blockout::parts(&core.world, id)[0];
        let (piece, _) = piece_of(&core, part).expect("the piece's parameters");
        assert_eq!(piece, id);
        let plain = core.create_entity("Plain", None, None).unwrap();
        assert!(piece_of(&core, plain).is_none());
    }
}
