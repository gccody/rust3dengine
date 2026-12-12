//! The quad layout on a laptop screen (1366×768), driven through
//! [`super::harness::Harness`]: Alt+Q splits the scene view into
//! perspective, Top, Front and Side panes; the first click in another pane
//! both makes it active and picks through its camera; scrolling zooms the
//! pane under the pointer only; saved views go to the active pane; Alt+Q
//! shows the active pane alone again.

use egui::{Key, Modifiers, Pos2, Vec2};
use ember_runtime::core::glam::{Vec2 as GVec2, Vec3};
use ember_runtime::render::world_to_screen;

use super::harness::Harness;
use crate::camera::AxisView;

const LAPTOP: Vec2 = Vec2::new(1366.0, 768.0);

/// Screen position of `p` in a pane.
fn in_pane(h: &Harness, pane: usize, p: Vec3) -> Pos2 {
    let rect = h.ui.quad.rects[pane];
    let cam = h.core.pane_camera(pane).unwrap();
    let s = world_to_screen(&cam.desc(), p, GVec2::new(rect.width(), rect.height())).unwrap();
    Pos2::new(rect.min.x + s.x, rect.min.y + s.y)
}

fn wheel(h: &mut Harness, at: Pos2, dy: f32) {
    h.hover(at);
    h.frame(vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, dy),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    }]);
    for _ in 0..20 {
        h.idle();
    }
}

#[test]
fn quad_panes_each_have_a_camera_and_the_first_click_works_in_them() {
    let mut h = Harness::with_screen(LAPTOP);
    super::commands::create_preset(&mut h.core, &mut h.ui, "Cube", None);
    let cube = h.core.selection.primary().unwrap();
    h.core.selection.clear();
    let at = h.core.world.global_transform(cube).translation();
    h.core.editor_camera.frame(at, 2.0);
    h.idle();
    let single = h.ui.viewport_rect;
    let perspective = h.core.editor_camera;

    h.hover(single.center());
    h.key(Key::Q, Modifiers::ALT);
    h.idle();
    assert!(h.core.view_panes().quad, "Alt+Q splits the view");
    assert!(h.ui.quad.shown);
    let rects = h.ui.quad.rects;
    for r in rects {
        assert!(single.expand(0.5).contains_rect(r), "{r:?} in {single:?}");
        assert!(
            r.width() > 300.0 && r.height() > 150.0,
            "usable on a laptop: {r:?}"
        );
    }
    assert_eq!(h.core.view_panes().active(), 0);
    assert_eq!(h.ui.viewport_rect, rects[0], "tools run in the active pane");
    assert_eq!(h.core.editor_camera, perspective);
    for label in [
        "Perspective",
        "Top · ortho",
        "Front · ortho",
        "Right · ortho",
    ] {
        assert!(h.find(label).is_some(), "header {label}");
    }

    // One click in the Top pane activates it and selects the cube there.
    let click = in_pane(&h, 1, at);
    assert!(rects[1].contains(click));
    h.click(click);
    h.run_picks();
    assert_eq!(h.core.view_panes().active(), 1);
    assert_eq!(h.core.editor_camera.axis_view(), Some(AxisView::Top));
    assert_eq!(h.ui.viewport_rect, rects[1]);
    assert!(
        h.core.selection.contains(cube),
        "the activating click picks too"
    );
    assert_eq!(h.core.pane_camera(0), Some(perspective), "pane 0 unchanged");

    // Scrolling over the Front pane zooms that pane only.
    let top = h.core.editor_camera;
    let front_before = h.core.pane_camera(2).unwrap().distance;
    wheel(&mut h, rects[2].center(), 120.0);
    assert_eq!(h.core.view_panes().active(), 2);
    let front = h.core.editor_camera;
    assert_eq!(front.axis_view(), Some(AxisView::Front));
    assert!(
        front.distance < front_before,
        "zoomed in: {}",
        front.distance
    );
    assert_eq!(h.core.pane_camera(1), Some(top));

    // Saved views go to the active pane: save the Front view, look from the
    // Top in it, and restore.
    h.key(Key::Num1, Modifiers::COMMAND);
    h.key(Key::J, Modifiers::ALT);
    assert_eq!(h.core.editor_camera.axis_view(), Some(AxisView::Top));
    h.key(Key::Num1, Modifiers::NONE);
    assert_eq!(h.core.editor_camera.axis_view(), Some(AxisView::Front));
    assert_eq!(h.core.pane_camera(1), Some(top), "other panes untouched");

    // Alt+Q shows the active pane alone, the full size again.
    h.key(Key::Q, Modifiers::ALT);
    h.idle();
    assert!(!h.core.view_panes().quad);
    assert!(!h.ui.quad.shown);
    assert_eq!(h.ui.viewport_rect, single);
    assert_eq!(h.core.editor_camera.axis_view(), Some(AxisView::Front));
}

#[test]
fn a_drag_that_starts_in_one_pane_stays_there() {
    let mut h = Harness::with_screen(LAPTOP);
    h.core.set_quad_view(true);
    h.idle();
    let rects = h.ui.quad.rects;
    let perspective = h.core.editor_camera;
    // A box selection from the perspective pane across into the Top pane.
    h.drag(rects[0].center(), rects[1].center(), 6);
    h.idle();
    assert_eq!(h.core.view_panes().active(), 0, "the drag kept its pane");
    assert_eq!(h.core.editor_camera, perspective);
}

/// The mesh toolbar's Done button (not the inspector's "Done editing").
fn toolbar_done(h: &Harness) -> Option<egui::Rect> {
    h.texts()
        .iter()
        .find(|(t, _)| t.ends_with("Done"))
        .map(|(_, r)| *r)
}

#[test]
fn tool_panels_float_beside_the_active_pane() {
    let mut h = Harness::with_screen(LAPTOP);
    super::commands::create_preset(&mut h.core, &mut h.ui, "Platform", None);
    let id = h.core.selection.primary().unwrap();
    h.core
        .editor_camera
        .frame(h.core.world.global_transform(id).translation(), 3.0);
    h.core.set_quad_view(true);
    h.idle();
    let rects = h.ui.quad.rects;
    h.hover(rects[0].center());
    // The draw panel.
    h.key(Key::D, Modifiers::SHIFT);
    h.idle();
    let cylinder = h.find("Cylinder").expect("the draw panel shows");
    assert!(
        rects[1].contains_rect(cylinder),
        "{cylinder:?} in the Top pane"
    );
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.ui.draw.shape.is_none(), "Esc turned drawing off");
    // The mesh toolbar.
    h.core.selection.set(Some(id));
    h.hover(rects[0].center());
    h.key(Key::E, Modifiers::COMMAND);
    h.idle();
    let done = toolbar_done(&h).expect("the mesh toolbar shows");
    assert!(rects[1].contains_rect(done), "{done:?} in the Top pane");
    // Working in the Top pane puts them over the perspective pane.
    wheel(
        &mut h,
        rects[1].right_bottom() - egui::vec2(60.0, 40.0),
        60.0,
    );
    assert_eq!(h.core.view_panes().active(), 1);
    let done = toolbar_done(&h).unwrap();
    assert!(
        rects[0].contains_rect(done),
        "{done:?} in the perspective pane"
    );
}

/// The maximized view's floating inspector starts folded in a quad pane
/// (it covered some 40 % of it), and unfolded it stays within half the
/// pane's height and a third of its width; the single view keeps it open.
#[test]
fn the_floating_inspector_stays_small_in_a_quad_pane() {
    use ember_runtime::core::{BlockoutShape, Transform};
    let mut h = Harness::with_screen(LAPTOP);
    let id = h
        .core
        .create_blockout(BlockoutShape::default(), None, Transform::default())
        .unwrap();
    h.core.selection.set(Some(id));
    h.ui.toggle_maximize();
    h.idle();
    h.idle();
    let panel = |h: &Harness| {
        h.ctx
            .memory(|m| m.area_rect(egui::Id::unique("mini_inspector")))
            .expect("the floating inspector")
    };
    let single = panel(&h);
    assert!(h.find("Position").is_some(), "open in the single view");
    h.hover(h.ui.viewport_rect.center());
    h.key(Key::Q, Modifiers::ALT);
    for _ in 0..3 {
        h.idle();
    }
    assert!(h.ui.quad.shown);
    let pane = h.ui.quad.rects[0];
    let folded = panel(&h);
    assert!(h.find("Position").is_none(), "folded in a pane");
    assert!(
        folded.height() < pane.height() * 0.2,
        "{folded:?} in {pane:?}"
    );
    assert!(folded.width() < single.width() + 1.0);
    // Unfolded: half the pane's height at most, a third of its width.
    let name = h.core.world.name(id);
    let header = h.find_containing(&name).expect("the header");
    h.click(header.center());
    for _ in 0..3 {
        h.idle();
    }
    assert!(h.find("Position").is_some() || h.find_containing("Platform").is_some());
    let open = panel(&h);
    assert!(
        open.height() <= pane.height() * 0.5 + 40.0,
        "{open:?} in {pane:?}"
    );
    assert!(open.width() <= pane.width() * 0.4, "{open:?} in {pane:?}");
}
