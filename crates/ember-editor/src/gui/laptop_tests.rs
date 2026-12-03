//! Whole-editor tests of level design on a small laptop screen (1366×768):
//! the compact layout, quick flicks on the gizmo, dock tabs and the
//! scene view's hints, driven through [`super::harness::Harness`].

use egui::{Event, Modifiers, PointerButton, Pos2, Vec2};
use ember_runtime::core::glam::{Vec2 as GVec2, Vec3};
use ember_runtime::render::world_to_screen;

use super::harness::Harness;
use super::state::Tab;

/// A laptop's screen.
const LAPTOP: Vec2 = Vec2::new(1366.0, 768.0);

/// Where the X arrow of the move gizmo on the selection at `at` is on
/// screen: `px` pixels from its centre along the arrow.
fn x_arrow(h: &Harness, at: Vec3, px: f32) -> (Pos2, Vec2) {
    let rect = h.ui.viewport_rect;
    let size = GVec2::new(rect.width(), rect.height());
    let cam = h.core.editor_camera.desc();
    let c = world_to_screen(&cam, at, size).unwrap();
    let e = world_to_screen(&cam, at + Vec3::X * 0.05, size).unwrap();
    let dir = (e - c).normalize();
    let p = c + dir * px;
    (
        Pos2::new(rect.min.x + p.x, rect.min.y + p.y),
        egui::vec2(dir.x, dir.y),
    )
}

#[test]
fn a_quick_flick_on_a_gizmo_handle_still_moves() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Wall", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let (p, dir) = x_arrow(&h, Vec3::ZERO, 70.0);
    h.hover(p);
    assert_eq!(
        h.ui.hovered_axis,
        Some(crate::gizmo::Axis::X),
        "on the arrow"
    );
    h.press_at(p, PointerButton::Primary);
    // The move and the release arrive in the same frame.
    let to = p + dir * 80.0;
    h.burst(vec![
        Event::PointerMoved(to),
        Event::PointerButton {
            pos: to,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        },
    ]);
    h.idle();
    let x = h.core.world.global_transform(id).translation().x;
    assert!(x > 0.1, "the flick moved the object: {x}");
    assert!(!h.core.is_editing());
}

#[test]
fn a_bigger_handle_size_grabs_from_further_away() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Wall", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let (p, dir) = x_arrow(&h, Vec3::ZERO, 70.0);
    let off = p + egui::vec2(-dir.y, dir.x) * 16.0;
    h.hover(off);
    assert_eq!(h.ui.hovered_axis, None, "16 px beside the arrow");
    h.ui.prefs.handle_scale = 2.0;
    h.hover(off);
    h.hover(off);
    assert!(h.ui.hovered_axis.is_some(), "the bigger gizmo reaches it");
    let _ = Tab::Scene;
}
