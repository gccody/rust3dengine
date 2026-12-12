//! Whole-editor tests of paths: Create > Navigation > Path, dragging a
//! point in the scene view, Ctrl+click to add one, the inspector's buttons,
//! and a follower without a path getting one from its inspector, driven
//! through [`super::harness::Harness`] on a laptop screen.

use egui::{Event, Modifiers, PointerButton, Pos2, Vec2};
use ember_runtime::core::glam::{Vec2 as GVec2, Vec3};
use ember_runtime::core::{PathFollower, Spline};
use ember_runtime::render::world_to_screen;

use super::harness::Harness;
use crate::core::splines::world_points;

const LAPTOP: Vec2 = Vec2::new(1366.0, 768.0);

/// Screen position of the world point `p`.
fn screen(h: &Harness, p: Vec3) -> Pos2 {
    let rect = h.ui.viewport_rect;
    let size = GVec2::new(rect.width(), rect.height());
    let s = world_to_screen(&h.core.editor_camera.desc(), p, size).unwrap();
    Pos2::new(rect.min.x + s.x, rect.min.y + s.y)
}

/// A new path from the Create menu, away from the default cube, in view.
fn path_in_view() -> (Harness, ember_runtime::core::EntityId) {
    let mut h = Harness::with_screen(LAPTOP);
    let at = super::place_palette::Placement::upright(Vec3::new(-30.0, 0.0, -30.0), 0.0);
    let id = super::commands::create_preset_at(&mut h.core, &mut h.ui, "Path", None, Some(at))
        .expect("the Path preset");
    assert!(h.core.world.has::<Spline>(id));
    assert_eq!(h.core.selection.primary(), Some(id));
    h.core
        .editor_camera
        .frame(Vec3::new(-30.0, 0.0, -31.0), 7.0);
    h.idle();
    h.idle();
    (h, id)
}

#[test]
fn dragging_a_path_point_moves_it_over_the_ground_in_one_step() {
    let (mut h, id) = path_in_view();
    let before = world_points(&h.core.world, id);
    let steps = h.core.history.undo_len();
    let a = screen(&h, before[1]);
    let target = before[1] + Vec3::new(1.5, 0.0, 1.0);
    let b = screen(&h, target);
    h.drag(a, b, 8);
    h.idle();
    let after = world_points(&h.core.world, id);
    assert!(
        (after[1] - target).length() < 0.15,
        "dragged to {} (wanted {target})",
        after[1]
    );
    assert!(
        (after[1].y - before[1].y).abs() < 1e-4,
        "stays at its height"
    );
    assert_eq!(after[0], before[0], "the other points stay");
    assert_eq!(h.core.history.undo_len(), steps + 1, "one undo step");
    // The point is selected: the inspector names its shape.
    assert!(h.find_containing("Point 2 shape").is_some());
    h.core.undo().unwrap();
    assert_eq!(world_points(&h.core.world, id), before);
}

#[test]
fn ctrl_click_adds_a_point_where_you_click() {
    let (mut h, id) = path_in_view();
    let n = world_points(&h.core.world, id).len();
    let spot = Vec3::new(-25.0, 0.0, -29.0);
    let p = screen(&h, spot);
    h.hover(p);
    h.frame(vec![Event::ModifiersChanged(Modifiers::COMMAND)]);
    for pressed in [true, false] {
        h.frame(vec![Event::PointerButton {
            pos: p,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::COMMAND,
        }]);
    }
    h.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    h.idle();
    let pts = world_points(&h.core.world, id);
    assert_eq!(pts.len(), n + 1);
    assert!(
        pts.iter().any(|q| (*q - spot).length() < 0.2),
        "a point at the click: {pts:?}"
    );
    // The selection stays on the path (the click did not pick anything).
    assert_eq!(h.core.selection.primary(), Some(id));
}

#[test]
fn the_inspector_adds_points_and_gives_followers_a_path() {
    let (mut h, id) = path_in_view();
    let n = world_points(&h.core.world, id).len();
    let add = h.find_containing("Add point").expect("Add point button");
    h.click(add.center());
    h.idle();
    assert_eq!(world_points(&h.core.world, id).len(), n + 1);
    // A follower without a path says so and makes one.
    let cart = h.core.create_entity("Cart", None, None).unwrap();
    h.core.world.insert(cart, PathFollower::default()).unwrap();
    h.core.selection.set(Some(cart));
    h.idle();
    h.idle();
    assert!(h.find_containing("No path yet").is_some());
    let new_path = h.find_containing("New path").expect("New path button");
    h.click(new_path.center());
    h.idle();
    let path = h.core.world.get::<PathFollower>(cart).unwrap().path;
    assert!(
        h.core.world.has::<Spline>(path),
        "the cart follows a new path"
    );
    assert_eq!(
        h.core.selection.primary(),
        Some(path),
        "the new path is selected to edit"
    );
}
