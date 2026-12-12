//! The scene view split into four panes (perspective, Top, Front, Side),
//! each with a camera of its own (see [`crate::core::view_panes`]).
//!
//! The active pane is the scene view as always: every tool, the gizmo,
//! picking and navigation run in it, through the editor camera. The other
//! three show their last image (rendered each frame by a second scene
//! renderer, so their exposure and screen-space history never mix with
//! the active view's) under a header naming their view. A press or a
//! scroll in another pane makes it the active one, and the same press
//! already selects, drags or navigates there: each pane keeps one widget
//! id whether it is active or not, so egui sees one continuous widget.

use egui::{Color32, CornerRadius, Id, Pos2, Rect, Response, Sense, Stroke, Ui};

use super::state::UiState;
use super::theme::PALETTE;
use crate::camera::EditorCamera;
use crate::core::EditorCore;
use crate::core::view_panes::PANES;

/// Space between the panes, in points.
const GAP: f32 = 2.0;

/// What the renderer needs for the panes shown this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuadPanes {
    /// The quad layout is on screen (the renderer draws the inactive panes).
    pub shown: bool,
    /// Each pane's rectangle.
    pub rects: [Rect; PANES],
    /// Each pane's size in physical pixels.
    pub pixels: [(u32, u32); PANES],
    /// The inactive panes' images (registered by the renderer).
    pub textures: [Option<egui::TextureId>; PANES],
}

impl Default for QuadPanes {
    fn default() -> Self {
        Self {
            shown: false,
            rects: [Rect::NOTHING; PANES],
            pixels: [(1, 1); PANES],
            textures: [None; PANES],
        }
    }
}

/// The four panes of `area`: perspective top left, Top top right, Front
/// bottom left, Side bottom right (pane order).
pub fn pane_rects(area: Rect) -> [Rect; PANES] {
    let w = ((area.width() - GAP) / 2.0).max(8.0);
    let h = ((area.height() - GAP) / 2.0).max(8.0);
    let at = |col: f32, row: f32| {
        Rect::from_min_size(
            Pos2::new(area.min.x + col * (w + GAP), area.min.y + row * (h + GAP)),
            egui::vec2(w, h),
        )
    };
    [at(0.0, 0.0), at(1.0, 0.0), at(0.0, 1.0), at(1.0, 1.0)]
}

/// Where floating tool panels (the mesh toolbar, the draw panel) go: the
/// view itself, or in the quad layout the pane beside the active one, so
/// they never cover the pane being worked in.
pub fn tool_rect(ui: &UiState, active: usize, view: Rect) -> Rect {
    if ui.quad.shown {
        ui.quad.rects.get(active ^ 1).copied().unwrap_or(view)
    } else {
        view
    }
}

/// The widget id of a pane (the same whether it is active or not).
pub fn pane_id(pane: usize) -> Id {
    Id::unique(("scene_view_pane", pane))
}

/// The header text of a pane.
pub fn pane_label(cam: &EditorCamera) -> String {
    let name = cam.view_name();
    if cam.ortho && cam.axis_view().is_some() {
        format!("{name} · ortho")
    } else {
        name.to_string()
    }
}

/// Lays the panes out in `area`, makes the pane pressed or scrolled in the
/// active one, draws the inactive panes' images and headers, and returns
/// the active pane's response (its image drawn too). Tools then run in
/// that pane like in the single view.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, area: Rect) -> Response {
    let rects = pane_rects(area);
    let ppp = u.ctx().pixels_per_point();
    // The images as they were rendered last frame: the active pane's in
    // the viewport texture, the others in their own.
    let before = core.view_panes().active();
    let images: [Option<egui::TextureId>; PANES] = std::array::from_fn(|i| {
        if i == before {
            ui.viewport_texture
        } else {
            ui.quad.textures[i]
        }
    });
    let busy = ui.drag.is_some()
        || ui.marquee.is_some()
        || ui.view_tools.modal.is_some()
        || ui.view_tools.handle_drag.is_some()
        || ui.mesh.session.as_ref().is_some_and(|s| s.dragging());
    let scroll = u.ctx().input(|i| i.smooth_scroll_delta.y != 0.0);
    let mut responses: [Option<Response>; PANES] = Default::default();
    for (i, slot) in responses.iter_mut().enumerate() {
        let r = u.interact(rects[i], pane_id(i), Sense::click_and_drag());
        if i != core.view_panes().active()
            && !busy
            && (r.is_pointer_button_down_on() || (scroll && r.hovered()))
            && core.activate_pane(i).is_ok()
        {
            // Navigation that started in the old pane ends with it.
            ui.view_tools.orbit_pivot = None;
        }
        *slot = Some(r);
    }
    let active = core.view_panes().active();
    let painter = u.painter();
    for (i, rect) in rects.iter().enumerate() {
        match images[i] {
            Some(tex) => {
                painter.image(
                    tex,
                    *rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => {
                painter.rect_filled(*rect, CornerRadius::ZERO, PALETTE.bg_deep);
            }
        }
        let cam = core.pane_camera(i).unwrap_or(core.editor_camera);
        header(painter, *rect, &pane_label(&cam), i == active);
        if i == active {
            painter.rect_stroke(
                rect.shrink(0.5),
                CornerRadius::ZERO,
                Stroke::new(1.0, PALETTE.accent),
                egui::StrokeKind::Inside,
            );
        }
    }
    ui.quad = QuadPanes {
        shown: true,
        rects,
        pixels: rects.map(|r| {
            (
                (r.width() * ppp).round().max(1.0) as u32,
                (r.height() * ppp).round().max(1.0) as u32,
            )
        }),
        textures: ui.quad.textures,
    };
    let [a, b, c, d] = responses;
    let mut all = [a, b, c, d];
    all[active]
        .take()
        .unwrap_or_else(|| u.interact(rects[active], pane_id(active), Sense::click_and_drag()))
}

/// The view name in a pane's top-left corner (accent on the active pane).
fn header(painter: &egui::Painter, rect: Rect, text: &str, active: bool) {
    let font = egui::FontId::proportional(11.0);
    let color = if active {
        PALETTE.accent
    } else {
        PALETTE.text_dim
    };
    let galley = painter.layout_no_wrap(text.to_string(), font, color);
    let at = rect.left_top() + egui::vec2(6.0, 5.0);
    let bg = Rect::from_min_size(
        at - egui::vec2(4.0, 2.0),
        galley.size() + egui::vec2(8.0, 4.0),
    );
    painter.rect_filled(
        bg,
        CornerRadius::same(3),
        PALETTE.bg_panel.gamma_multiply(0.85),
    );
    painter.galley(at, galley, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_tile_the_area_without_overlapping() {
        let area = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(802.0, 402.0));
        let r = pane_rects(area);
        assert_eq!(r[0].min, area.min);
        assert_eq!(r[3].max, area.max);
        for (i, a) in r.iter().enumerate() {
            assert_eq!(a.size(), egui::vec2(400.0, 200.0));
            for b in &r[i + 1..] {
                assert!(!a.intersects(b.shrink(0.1)), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn labels_name_the_view_and_its_projection() {
        let mut c = EditorCamera::default();
        assert_eq!(pane_label(&c), "Perspective");
        c.set_axis_view(crate::camera::AxisView::Top, true);
        assert_eq!(pane_label(&c), "Top · ortho");
    }
}
