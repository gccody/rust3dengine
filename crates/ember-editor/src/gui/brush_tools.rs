//! Brush editing in the scene view: Shift+drag a face with the resize tool
//! to extrude a new box out of it, and type an exact size for the side
//! just dragged (a resize-tool face or a blockout handle) in the small
//! "exact size" field that appears afterwards, the way Blender's "adjust
//! last operation" panel works. The other side stays where it is.
//!
//! The edits themselves are [`EditorCore::resize_face`],
//! [`EditorCore::extrude_face`] (and the world-level extrusion a drag
//! grows) and [`blockout_handles::set_extent`]; this module keeps what
//! was dragged last and draws the field.

use egui::{Rect, RichText};
use ember_runtime::core::EntityId;
use ember_runtime::core::glam::Vec3;

use super::blockout_handles::{self, Handle};
use super::state::UiState;
use super::theme::PALETTE;
use crate::core::EditorCore;
use crate::core::brush::{self, CUBE_BOUNDS, MIN_BRUSH_SIZE};
use crate::gizmo::GizmoBounds;

/// Which side of an object was resized last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeSide {
    /// A face of a mesh's box (resize tool; 0 = +X ... 5 = -Z).
    Face(u8),
    /// A blockout piece's handle.
    Blockout(Handle),
}

/// The side resized last and the text of its exact-size field.
#[derive(Clone, Debug, PartialEq)]
pub struct LastResize {
    /// The object.
    pub id: EntityId,
    /// The side.
    pub side: ResizeSide,
    /// The field's text (the current size until the user types).
    pub text: String,
}

/// The current size (metres) along the side's axis, or `None` when the
/// object is gone or has nothing to measure.
pub fn current_size(core: &mut EditorCore, id: EntityId, side: ResizeSide) -> Option<f32> {
    if !core.active_world().contains(id) {
        return None;
    }
    match side {
        ResizeSide::Face(f) => {
            let bounds = core.own_mesh_bounds(id)?;
            Some(brush::face_size(core.active_world(), id, bounds, f))
        }
        ResizeSide::Blockout(h) => {
            let piece = core
                .active_world()
                .get::<ember_runtime::core::Blockout>(id)
                .map(|b| *b)?;
            Some(blockout_handles::extents(&piece.shape)[h.index()])
        }
    }
}

/// Remembers the side just dragged so its exact size can be typed.
pub fn remember(core: &mut EditorCore, ui: &mut UiState, id: EntityId, side: ResizeSide) {
    ui.view_tools.last_resize = current_size(core, id, side).map(|v| LastResize {
        id,
        side,
        text: format!("{v:.3}"),
    });
}

/// What the field is labelled with.
pub fn side_label(side: ResizeSide) -> String {
    match side {
        ResizeSide::Face(f) => {
            let axis = ["X", "Y", "Z"][(f / 2) as usize];
            let sign = if f.is_multiple_of(2) { "+" } else { "-" };
            format!("Size {axis} (from {sign}{axis})")
        }
        ResizeSide::Blockout(h) => {
            let from = match h {
                Handle::Length => "far end",
                Handle::LengthStart => "near end",
                Handle::Width => "+X side",
                Handle::WidthStart => "-X side",
                Handle::Height => "top",
            };
            let name = h.label();
            let mut c = name.chars();
            let name = c
                .next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default();
            format!("{name} (from the {from})")
        }
    }
}

/// A typed size: a number, optionally followed by "m".
pub fn parse_size(text: &str) -> Option<f32> {
    let t = text.trim();
    let t = t.strip_suffix('m').unwrap_or(t).trim();
    t.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

/// Applies the typed size of the last resized side (one undo step).
/// Returns `true` when it changed the object.
pub fn apply_typed(core: &mut EditorCore, ui: &mut UiState) -> bool {
    let Some(last) = ui.view_tools.last_resize.clone() else {
        return false;
    };
    let Some(value) = parse_size(&last.text) else {
        ui.error(format!("'{}' is not a size in metres", last.text.trim()));
        return false;
    };
    let r = match last.side {
        ResizeSide::Face(f) => core.resize_face(last.id, f, value).map(|_| ()),
        ResizeSide::Blockout(h) => blockout_handles::set_extent(core, last.id, h, value),
    };
    match r {
        Ok(()) => {
            remember(core, ui, last.id, last.side);
            true
        }
        Err(e) => {
            ui.error(e.to_string());
            false
        }
    }
}

/// Starts a Shift+drag extrusion of face `f` of the box `id`: adds a thin
/// box on the face inside the open long edit (so the whole drag is one
/// undo step) and returns it with the gizmo bounds its drag resizes.
/// `None` (nothing changed) when `id` is not a box.
pub fn begin_extrude(
    core: &mut EditorCore,
    ui: &mut UiState,
    id: EntityId,
    f: u8,
) -> Option<(EntityId, GizmoBounds)> {
    if !brush::is_box(core.active_world(), id) {
        ui.status("Shift+drag extrudes boxes (cubes); this object resizes instead");
        return None;
    }
    let name = core.active_world().name(id);
    core.begin_edit(&format!("Extrude {name}"));
    match brush::extrude_in_world(core.active_world_mut(), id, CUBE_BOUNDS, f, MIN_BRUSH_SIZE) {
        Ok(copy) => {
            let world = core.active_world_mut();
            world.update_global_transforms();
            let scale = world.global_transform(copy).to_transform().scale;
            core.selection.set(Some(copy));
            ui.view_tools.extruding = Some((copy, id));
            ui.status("Extruding — drag out the new box; release to keep it");
            Some((
                copy,
                GizmoBounds {
                    min: CUBE_BOUNDS.0,
                    max: CUBE_BOUNDS.1,
                    scale,
                },
            ))
        }
        Err(e) => {
            core.end_edit();
            ui.error(e.to_string());
            None
        }
    }
}

/// Ends an extrusion drag (before the long edit closes): a box that was
/// not pulled out is removed again, so a Shift+click changes nothing.
pub fn finish_extrude(core: &mut EditorCore, ui: &mut UiState) {
    let Some((copy, original)) = ui.view_tools.extruding.take() else {
        return;
    };
    let thin = core.own_mesh_bounds(copy).is_none_or(|b| {
        (0..6).any(|f| brush::face_size(core.active_world(), copy, b, f) < MIN_BRUSH_SIZE * 2.0)
    });
    if thin {
        let _ = core.active_world_mut().despawn(copy);
        core.selection.set(Some(original));
        ui.view_tools.last_resize = None;
        ui.status("Nothing extruded — Shift+drag a face further to grow a new box");
    } else {
        ui.status(format!(
            "Extruded {} — type an exact size at the bottom left of the view",
            core.active_world().name(copy)
        ));
    }
}

/// Draws the exact-size field for the side resized last, over the
/// bottom-left of the view `rect`, while that object is the selection.
pub fn show_panel(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    let Some(last) = ui.view_tools.last_resize.clone() else {
        return;
    };
    if core.is_playing()
        || core.selection.primary() != Some(last.id)
        || core.selection.len() != 1
        || !core.active_world().contains(last.id)
    {
        ui.view_tools.last_resize = None;
        return;
    }
    if ui.drag.is_some() {
        // Out of the way of a move's readouts and hints (it comes back
        // when the drag ends).
        return;
    }
    // Follows undo and other edits while the field is not being typed in.
    let id = egui::Id::unique("exact_size_field");
    let typing = ctx.memory(|m| m.has_focus(id));
    if !typing
        && let Some(v) = current_size(core, last.id, last.side)
        && parse_size(&last.text).is_none_or(|t| (t - v).abs() > 5e-4)
        && let Some(l) = ui.view_tools.last_resize.as_mut()
    {
        l.text = format!("{v:.3}");
    }
    let mut close = false;
    let mut apply = false;
    egui::Area::new(egui::Id::unique("exact_size_panel"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.left_bottom() + egui::vec2(8.0, -44.0))
        .show(ctx, |a| {
            super::viewport::overlay_frame().show(a, |a| {
                a.horizontal(|a| {
                    a.label(RichText::new(side_label(last.side)).color(PALETTE.text_dim));
                    if let Some(l) = ui.view_tools.last_resize.as_mut() {
                        let r = a.add(
                            egui::TextEdit::singleline(&mut l.text)
                                .id(id)
                                .desired_width(64.0),
                        );
                        if r.lost_focus() && a.input(|i| i.key_pressed(egui::Key::Enter)) {
                            apply = true;
                        }
                        r.on_hover_text(
                            "Type an exact size in metres and press Enter: the other side stays where it is",
                        );
                    }
                    a.label("m");
                    if a
                        .small_button(super::icons::X)
                        .on_hover_text("Close")
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
        });
    if apply {
        apply_typed(core, ui);
    }
    if close {
        ui.view_tools.last_resize = None;
    }
}

/// The world point at the centre of face `f` of `id`'s box (for tests and
/// labels).
pub fn face_centre_world(core: &mut EditorCore, id: EntityId, f: u8) -> Option<Vec3> {
    let (lo, hi) = core.own_mesh_bounds(id)?;
    let mut c = (lo + hi) * 0.5;
    let ax = (f / 2) as usize;
    c[ax] = if f.is_multiple_of(2) { hi[ax] } else { lo[ax] };
    Some(
        core.active_world()
            .compute_global_transform(id)
            .0
            .transform_point3(c),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{MeshRenderer, Primitive, Transform};

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    fn platform(core: &mut EditorCore) -> EntityId {
        let mut t = Transform::from_translation(Vec3::new(0.0, 0.25, 0.0));
        t.scale = Vec3::new(4.0, 0.5, 4.0);
        let id = core.create_entity("Platform", None, Some(t)).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                id,
                MeshRenderer::primitive(Primitive::Cube, Default::default()),
            )
            .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        id
    }

    #[test]
    fn typed_sizes_resize_the_side_dragged_last() {
        let (_d, mut core) = project();
        let id = platform(&mut core);
        let mut ui = UiState::default();
        remember(&mut core, &mut ui, id, ResizeSide::Face(5));
        assert_eq!(ui.view_tools.last_resize.as_ref().unwrap().text, "4.000");
        ui.view_tools.last_resize.as_mut().unwrap().text = "6.5 m".into();
        let undo = core.history.undo_len();
        assert!(apply_typed(&mut core, &mut ui));
        assert_eq!(core.history.undo_len(), undo + 1);
        // -Z grew; +Z stayed at 2.
        let far = face_centre_world(&mut core, id, 4).unwrap();
        let near = face_centre_world(&mut core, id, 5).unwrap();
        assert!((far.z - 2.0).abs() < 1e-4 && (near.z - -4.5).abs() < 1e-4);
        assert_eq!(ui.view_tools.last_resize.as_ref().unwrap().text, "6.500");
        ui.view_tools.last_resize.as_mut().unwrap().text = "long".into();
        assert!(!apply_typed(&mut core, &mut ui));
        assert_eq!(parse_size(" 2 "), Some(2.0));
        assert_eq!(parse_size("-1"), None);
        assert_eq!(side_label(ResizeSide::Face(5)), "Size Z (from -Z)");
        assert_eq!(
            side_label(ResizeSide::Blockout(Handle::LengthStart)),
            "Length (from the near end)"
        );
    }

    #[test]
    fn a_shift_drag_extrusion_is_one_step_and_a_shift_click_leaves_nothing() {
        let (_d, mut core) = project();
        let id = platform(&mut core);
        let mut ui = UiState::default();
        let undo = core.history.undo_len();
        let (copy, bounds) = begin_extrude(&mut core, &mut ui, id, 0).unwrap();
        assert_eq!(core.selection.primary(), Some(copy));
        assert!((bounds.scale.x - 0.01).abs() < 1e-5, "{:?}", bounds.scale);
        // The drag pulls it out to 2 m.
        core.world
            .insert(copy, {
                let mut t = *core.world.get::<Transform>(copy).unwrap();
                t.scale.x = 2.0;
                t.translation.x = 3.0;
                t
            })
            .unwrap();
        finish_extrude(&mut core, &mut ui);
        core.end_edit();
        assert!(core.world.contains(copy));
        assert_eq!(core.history.undo_len(), undo + 1, "one undo step");
        // A Shift+click: nothing stays, nothing to undo.
        let undo = core.history.undo_len();
        let (copy, _) = begin_extrude(&mut core, &mut ui, id, 2).unwrap();
        finish_extrude(&mut core, &mut ui);
        core.end_edit();
        assert!(!core.world.contains(copy));
        assert_eq!(core.history.undo_len(), undo);
        assert_eq!(core.selection.primary(), Some(id));
        // Not a box: no extrusion.
        let empty = core.create_entity("E", None, None).unwrap();
        assert!(begin_extrude(&mut core, &mut ui, empty, 0).is_none());
        assert!(!core.is_editing());
    }
}
